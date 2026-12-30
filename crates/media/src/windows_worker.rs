//! Dedicated Windows media/presentation worker.
//!
//! All D3D11, DXGI, and media-side DirectComposition objects are created,
//! used, and released on this thread. Only a COM-marshaled visual stream
//! crosses to the GPUI STA; raw COM interface wrappers never cross threads.

use std::{
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, Sender, TryRecvError},
    },
    thread::{self, JoinHandle},
};

use anyhow::{Context as _, Result};
use windows::{
    Win32::{
        Graphics::{
            Direct3D11::{ID3D11RenderTargetView, ID3D11Texture2D},
            DirectComposition::{
                DCompositionCreateDevice, IDCompositionDevice, IDCompositionVisual,
            },
            Dxgi::{
                Common::{
                    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN,
                    DXGI_SAMPLE_DESC,
                },
                CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_PRESENT, DXGI_SCALING_STRETCH,
                DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice, IDXGIFactory2, IDXGISwapChain1,
            },
        },
        System::Com::{
            COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize, IStream,
            Marshal::CoMarshalInterThreadInterfaceInStream,
            StructuredStorage::CoGetInterfaceAndReleaseStream,
        },
    },
    core::Interface,
};

use crate::MediaGpuDevice;

/// A stream produced only by CoMarshalInterThreadInterfaceInStream.
///
/// windows-rs intentionally marks all COM interface wrappers !Send. COM
/// specifically guarantees that this marshaled stream is valid on the
/// receiving thread. Keep the unsafe Send implementation scoped to this
/// wrapper; never apply it to arbitrary COM interfaces.
pub struct MarshaledVisual(IStream);

// SAFETY: construction is private and only wraps the stream returned by
// CoMarshalInterThreadInterfaceInStream. The stream is transferred exactly
// once to the receiving apartment and consumed there by
// CoGetInterfaceAndReleaseStream.
unsafe impl Send for MarshaledVisual {}

impl MarshaledVisual {
    /// Must be called on the receiving COM-initialized thread (the GPUI STA).
    pub fn unmarshal(self) -> Result<IDCompositionVisual> {
        // CoGetInterfaceAndReleaseStream consumes/releases the native stream.
        // Prevent the Rust IStream wrapper from releasing the same reference again.
        let stream = std::mem::ManuallyDrop::new(self);
        unsafe { CoGetInterfaceAndReleaseStream(&stream.0) }
            .context("unmarshalling the media DirectComposition visual")
    }
}

pub enum MediaWorkerEvent {
    Ready(MarshaledVisual),
    Failed(String),
    Stopped,
}

enum MediaWorkerCommand {
    ResizePending,
    Shutdown,
}

#[derive(Default)]
struct ResizeState {
    pending: Option<(u32, u32)>,
    command_queued: bool,
}

/// Owns the worker thread and its typed command/event channels.
///
/// Dropping the handle requests shutdown and joins the worker. The worker
/// releases all media COM/GPU objects before it reports Stopped.
#[derive(Clone)]
pub struct MediaWorkerHandle {
    commands: Sender<MediaWorkerCommand>,
    resize_state: Arc<Mutex<ResizeState>>,
    failure: Arc<Mutex<Option<String>>>,
}

impl MediaWorkerHandle {
    pub fn resize(&self, width: u32, height: u32) -> Result<()> {
        anyhow::ensure!(
            width > 0 && height > 0,
            "worker dimensions must be non-zero"
        );
        let mut state = self
            .resize_state
            .lock()
            .map_err(|_| anyhow::anyhow!("media worker resize state is poisoned"))?;
        state.pending = Some((width, height));
        if !state.command_queued {
            state.command_queued = true;
            if let Err(error) = self.commands.send(MediaWorkerCommand::ResizePending) {
                state.command_queued = false;
                return Err(error).context("sending a resize command to the media worker");
            }
        }
        Ok(())
    }

    pub fn failure_reason(&self) -> Option<String> {
        self.failure.lock().ok().and_then(|failure| failure.clone())
    }
}

pub struct MediaWorker {
    commands: Sender<MediaWorkerCommand>,
    events: Receiver<MediaWorkerEvent>,
    resize_state: Arc<Mutex<ResizeState>>,
    failure: Arc<Mutex<Option<String>>>,
    thread: Option<JoinHandle<()>>,
}

impl MediaWorker {
    pub fn start(width: u32, height: u32) -> Result<Self> {
        anyhow::ensure!(
            width > 0 && height > 0,
            "worker dimensions must be non-zero"
        );

        let (command_tx, command_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let resize_state = Arc::new(Mutex::new(ResizeState::default()));
        let worker_resize_state = resize_state.clone();
        let failure = Arc::new(Mutex::new(None));
        let worker_failure = failure.clone();
        let thread = thread::Builder::new()
            .name("easyedit-media-worker".to_owned())
            .spawn(move || {
                worker_thread(
                    width,
                    height,
                    command_rx,
                    event_tx,
                    worker_resize_state,
                    worker_failure,
                )
            })
            .context("starting the media worker thread")?;

        Ok(Self {
            commands: command_tx,
            events: event_rx,
            resize_state,
            failure,
            thread: Some(thread),
        })
    }

    pub fn handle(&self) -> MediaWorkerHandle {
        MediaWorkerHandle {
            commands: self.commands.clone(),
            resize_state: self.resize_state.clone(),
            failure: self.failure.clone(),
        }
    }

    pub fn resize(&self, width: u32, height: u32) -> Result<()> {
        self.handle().resize(width, height)
    }

    /// Waits for the next worker event. Call from a background executor.
    pub fn recv_event(&self) -> Result<MediaWorkerEvent> {
        self.events
            .recv()
            .context("waiting for a media worker event")
    }

    pub fn try_recv_event(&self) -> Result<Option<MediaWorkerEvent>> {
        match self.events.try_recv() {
            Ok(event) => Ok(Some(event)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => {
                anyhow::bail!("media worker event channel disconnected")
            }
        }
    }

    pub fn shutdown(mut self) -> Result<()> {
        self.stop_and_join()
    }

    fn stop_and_join(&mut self) -> Result<()> {
        let Some(worker) = self.thread.take() else {
            return Ok(());
        };
        let _ = self.commands.send(MediaWorkerCommand::Shutdown);
        worker
            .join()
            .map_err(|_| anyhow::anyhow!("media worker thread panicked"))
    }
}

impl Drop for MediaWorker {
    fn drop(&mut self) {
        let _ = self.stop_and_join();
    }
}

struct ComMta;

impl ComMta {
    fn initialize() -> Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .context("initializing the media worker COM MTA")?;
        Ok(Self)
    }
}

impl Drop for ComMta {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn worker_thread(
    width: u32,
    height: u32,
    commands: Receiver<MediaWorkerCommand>,
    events: Sender<MediaWorkerEvent>,
    resize_state: Arc<Mutex<ResizeState>>,
    failure: Arc<Mutex<Option<String>>>,
) {
    let apartment = match ComMta::initialize() {
        Ok(apartment) => apartment,
        Err(error) => {
            if let Ok(mut state) = failure.lock() {
                *state = Some(format!("{error:#}"));
            }
            let _ = events.send(MediaWorkerEvent::Failed(format!("{error:#}")));
            let _ = events.send(MediaWorkerEvent::Stopped);
            return;
        }
    };

    let result = run_worker(width, height, commands, &events, &resize_state);
    // run_worker has returned, so all of its COM and D3D resources are gone.
    drop(apartment);

    if let Err(error) = result {
        if let Ok(mut state) = failure.lock() {
            *state = Some(format!("{error:#}"));
        }
        let _ = events.send(MediaWorkerEvent::Failed(format!("{error:#}")));
    }
    let _ = events.send(MediaWorkerEvent::Stopped);
}

fn run_worker(
    width: u32,
    height: u32,
    commands: Receiver<MediaWorkerCommand>,
    events: &Sender<MediaWorkerEvent>,
    resize_state: &Arc<Mutex<ResizeState>>,
) -> Result<()> {
    let (gpu, composition, swap_chain, visual, marshaled_visual) =
        create_worker_surface(width, height)?;

    // The FFmpeg D3D11VA device is optional at runtime. A driver without a
    // compatible hardware decoder must not prevent the preview surface from
    // starting; playback will use its software-decoding fallback instead.
    #[cfg(feature = "ffmpeg-native")]
    let ffmpeg_device = match crate::windows_ffmpeg::FfmpegD3d11Device::new(&gpu) {
        Ok(device) => Some(device),
        Err(error) => {
            eprintln!("EasyEdit FFmpeg D3D11VA initialization unavailable: {error:#}");
            None
        }
    };

    if events
        .send(MediaWorkerEvent::Ready(marshaled_visual))
        .is_err()
    {
        return Ok(());
    }

    let mut current_size = (width, height);
    loop {
        match commands.recv() {
            Ok(MediaWorkerCommand::ResizePending) => {
                let pending_size = {
                    let mut state = resize_state
                        .lock()
                        .map_err(|_| anyhow::anyhow!("media worker resize state is poisoned"))?;
                    state.command_queued = false;
                    state.pending.take()
                };
                if let Some((next_width, next_height)) = pending_size {
                    if current_size != (next_width, next_height) {
                        resize_worker_surface(
                            &gpu,
                            &composition,
                            &swap_chain,
                            next_width,
                            next_height,
                        )?;
                        current_size = (next_width, next_height);
                    }
                }
            }
            Ok(MediaWorkerCommand::Shutdown) | Err(_) => break,
        }
    }

    // FFmpeg must release its hardware-device references before the D3D11
    // device owner is destroyed. This also releases the shared lock callback
    // context while its ID3D11Multithread interface is still valid.
    #[cfg(feature = "ffmpeg-native")]
    drop(ffmpeg_device);

    // Make destruction order explicit: detach visual content before releasing
    // the swap chain and its owning D3D11 device.
    drop(visual);
    drop(swap_chain);
    drop(composition);
    drop(gpu);
    Ok(())
}

fn create_worker_surface(
    width: u32,
    height: u32,
) -> Result<(
    MediaGpuDevice,
    IDCompositionDevice,
    IDXGISwapChain1,
    IDCompositionVisual,
    MarshaledVisual,
)> {
    let gpu = MediaGpuDevice::new_hardware()?;
    let dxgi_device: IDXGIDevice = gpu.device().cast()?;
    let composition: IDCompositionDevice = unsafe { DCompositionCreateDevice(&dxgi_device)? };
    let factory: IDXGIFactory2 =
        unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS::default())? };

    let description = DXGI_SWAP_CHAIN_DESC1 {
        Width: width,
        Height: height,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        Stereo: false.into(),
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: 2,
        Scaling: DXGI_SCALING_STRETCH,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
        AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
        Flags: 0,
    };
    let swap_chain: IDXGISwapChain1 =
        unsafe { factory.CreateSwapChainForComposition(gpu.device(), &description, None)? };
    let visual: IDCompositionVisual = unsafe { composition.CreateVisual()? };
    unsafe {
        visual.SetContent(&swap_chain)?;
    }

    render_test_frame(&gpu, &swap_chain)?;
    unsafe {
        composition.Commit()?;
    }

    let marshaled =
        unsafe { CoMarshalInterThreadInterfaceInStream(&IDCompositionVisual::IID, &visual)? };

    drop(factory);
    Ok((
        gpu,
        composition,
        swap_chain,
        visual,
        MarshaledVisual(marshaled),
    ))
}

fn resize_worker_surface(
    gpu: &MediaGpuDevice,
    composition: &IDCompositionDevice,
    swap_chain: &IDXGISwapChain1,
    width: u32,
    height: u32,
) -> Result<()> {
    unsafe {
        swap_chain.ResizeBuffers(
            0,
            width,
            height,
            DXGI_FORMAT_UNKNOWN,
            DXGI_SWAP_CHAIN_FLAG(0),
        )?;
    }
    render_test_frame(gpu, swap_chain)?;
    unsafe {
        composition.Commit()?;
    }
    Ok(())
}

fn render_test_frame(gpu: &MediaGpuDevice, swap_chain: &IDXGISwapChain1) -> Result<()> {
    let back_buffer: ID3D11Texture2D = unsafe { swap_chain.GetBuffer(0)? };
    let mut render_target = None;
    unsafe {
        gpu.device()
            .CreateRenderTargetView(&back_buffer, None, Some(&mut render_target))?;
    }
    let render_target: ID3D11RenderTargetView =
        render_target.context("D3D11 render target view was not created")?;
    gpu.with_immediate_context(|context| unsafe {
        context.ClearRenderTargetView(&render_target, &[0.08, 0.28, 0.62, 1.0]);
        context.Flush();
    });
    unsafe {
        swap_chain.Present(0, DXGI_PRESENT(0)).ok()?;
    }
    Ok(())
}
