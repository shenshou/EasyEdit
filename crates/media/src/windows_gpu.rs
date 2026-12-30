//! Windows D3D11 device ownership for the media subsystem.
//!
//! The dedicated Windows MediaWorker constructs this owner on its own thread.
//! The owner remains deliberately !Send/!Sync; callers must not move its COM
//! interfaces or immediate context to the GPUI window thread.

use std::{marker::PhantomData, rc::Rc};

use anyhow::{Context as _, Result};
use windows::{
    Win32::{
        Foundation::HMODULE,
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0},
            Direct3D11::{
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
                ID3D11Multithread,
            },
        },
    },
    core::Interface,
};

/// Owns the D3D11 device shared by media decoding and GPU presentation on the media worker thread.
///
/// The Rc phantom state intentionally prevents moving this owner across threads.
/// D3D11 immediate-context and DXGI presentation calls remain on the media worker;
/// the multithread guard serializes any future FFmpeg D3D11VA context callbacks.
/// A dedicated media/render worker will own this object in a later playback stage.
pub struct MediaGpuDevice {
    device: ID3D11Device,
    immediate_context: ID3D11DeviceContext,
    multithread: ID3D11Multithread,
    _thread_affinity: PhantomData<Rc<()>>,
}

/// RAII scope for an ordered group of immediate-context commands.
pub struct D3D11ContextGuard<'a> {
    multithread: &'a ID3D11Multithread,
}

impl<'a> D3D11ContextGuard<'a> {
    pub fn enter(multithread: &'a ID3D11Multithread) -> Self {
        unsafe { multithread.Enter() };
        Self { multithread }
    }
}

impl Drop for D3D11ContextGuard<'_> {
    fn drop(&mut self) {
        unsafe { self.multithread.Leave() };
    }
}

impl MediaGpuDevice {
    /// Creates a hardware D3D11 device with BGRA and video support enabled.
    pub fn new_hardware() -> Result<Self> {
        let mut device = None;
        let mut immediate_context = None;
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut immediate_context),
            )?;
        }
        let device: ID3D11Device = device.context("D3D11 device was not created")?;
        let immediate_context: ID3D11DeviceContext =
            immediate_context.context("D3D11 immediate context was not created")?;
        // ID3D11Multithread is queried from the immediate context, not the device.
        let multithread: ID3D11Multithread = immediate_context
            .cast()
            .context("D3D11 multithread interface is unavailable")?;
        unsafe {
            let _previous_protection = multithread.SetMultithreadProtected(true);
            anyhow::ensure!(
                multithread.GetMultithreadProtected().as_bool(),
                "D3D11 multithread protection could not be enabled"
            );
        }
        Ok(Self {
            device,
            immediate_context,
            multithread,
            _thread_affinity: PhantomData,
        })
    }

    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    pub fn multithread(&self) -> &ID3D11Multithread {
        &self.multithread
    }

    #[cfg(feature = "ffmpeg-native")]
    pub(crate) fn immediate_context(&self) -> &ID3D11DeviceContext {
        &self.immediate_context
    }

    /// Runs a command group under the device's recursive D3D11 critical section.
    pub fn with_immediate_context<T>(
        &self,
        operation: impl FnOnce(&ID3D11DeviceContext) -> T,
    ) -> T {
        let _guard = D3D11ContextGuard::enter(&self.multithread);
        operation(&self.immediate_context)
    }
}
