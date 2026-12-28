use std::{cell::{Cell, RefCell}, rc::Rc};

use anyhow::{Context as _, Result};
use gpui_kit::{
    canvas, Bounds, DevicePixels, IntoElement, PlatformSurfaceAttachment, Point,
    WindowCompositionSurface,
};
use easyedit_media::MediaGpuDevice;
use windows::{
    Win32::{
        Graphics::{
            Direct3D11::{ID3D11RenderTargetView, ID3D11Texture2D},
            DirectComposition::{
                DCompositionCreateDevice, IDCompositionDevice, IDCompositionEffectGroup,
                IDCompositionRectangleClip, IDCompositionVisual,
            },
            Dxgi::{
                Common::{
                    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN,
                    DXGI_SAMPLE_DESC,
                },
                CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_PRESENT, DXGI_SCALING_STRETCH,
                DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
                DXGI_ERROR_DRIVER_INTERNAL_ERROR, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
                DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
                IDXGIDevice, IDXGIFactory2, IDXGISwapChain1,
            },
        },
    },
    core::{IUnknown, Interface},
};

/// A Windows-only static GPU surface used to validate GPUI Fast composition.
///
/// The D3D11 device, DirectComposition device, visual and swap chain share one
/// producer-owned device domain. The test frame is cleared directly on the GPU;
/// no CPU pixel buffer or GPUI image-atlas upload is involved.
pub struct WindowsExternalGpuSurface {
    /// UI-side device: owns the wrapper visual whose bounds GPUI updates.
    composition_device: IDCompositionDevice,
    /// Media-side device: owns the child visual and its video content.
    _media_composition_device: IDCompositionDevice,
    visual: IDCompositionVisual,
    _media_visual: IDCompositionVisual,
    clip: IDCompositionRectangleClip,
    hidden_effect: IDCompositionEffectGroup,
    media_device: Rc<MediaGpuDevice>,
    swap_chain: IDXGISwapChain1,
    swap_chain_size: Cell<(u32, u32)>,
    bounds: Cell<Bounds<DevicePixels>>,
    parent_origin: Cell<Point<DevicePixels>>,
    applied_parent_origin: Cell<Point<DevicePixels>>,
    visible: Cell<bool>,
    device_loss: RefCell<Option<String>>,
}

impl WindowsExternalGpuSurface {
    pub fn new(media_device: Rc<MediaGpuDevice>, width: u32, height: u32) -> Result<Self> {
        anyhow::ensure!(
            width > 0 && height > 0,
            "surface dimensions must be non-zero"
        );

        let device = media_device.device();
        let dxgi_device: IDXGIDevice = device.cast()?;
        // Separate the UI and media DirectComposition commit domains.
        let composition_device: IDCompositionDevice =
            unsafe { DCompositionCreateDevice(&dxgi_device)? };
        let media_composition_device: IDCompositionDevice =
            unsafe { DCompositionCreateDevice(&dxgi_device)? };
        let dxgi_factory: IDXGIFactory2 =
            unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS::default())? };

        let swap_chain_desc = DXGI_SWAP_CHAIN_DESC1 {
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
        let swap_chain: IDXGISwapChain1 = unsafe {
            dxgi_factory.CreateSwapChainForComposition(device, &swap_chain_desc, None)?
        };

        let back_buffer: ID3D11Texture2D = unsafe { swap_chain.GetBuffer(0)? };
        let render_target: ID3D11RenderTargetView =
            unsafe { device.CreateRenderTargetView(&back_buffer, None)? };
        media_device.with_immediate_context(|context| unsafe {
            context.ClearRenderTargetView(&render_target, &[0.08, 0.28, 0.62, 1.0]);
            context.Flush();
        });
        unsafe { swap_chain.Present(0, DXGI_PRESENT(0))?; }

        let visual: IDCompositionVisual = unsafe { composition_device.CreateVisual()? };
        let media_visual: IDCompositionVisual = unsafe { media_composition_device.CreateVisual()? };
        let clip: IDCompositionRectangleClip = unsafe { composition_device.CreateRectangleClip()? };
        let hidden_effect: IDCompositionEffectGroup = unsafe { composition_device.CreateEffectGroup()? };
        unsafe {
            media_visual.SetContent(&swap_chain)?;
            // Cross-device visual parenting is supported by DirectComposition.
            // Each device commits only the properties of the visuals it created.
            visual.AddVisual(&media_visual, true, None)?;
            visual.SetClip(&clip)?;
            hidden_effect.SetOpacity2(0.0)?;
            media_composition_device.Commit()?;
            composition_device.Commit()?;
        }

        Ok(Self {
            composition_device,
            _media_composition_device: media_composition_device,
            visual,
            _media_visual: media_visual,
            clip,
            hidden_effect,
            media_device,
            swap_chain,
            swap_chain_size: Cell::new((width, height)),
            bounds: Cell::new(Bounds::default()),
            parent_origin: Cell::new(Point::default()),
            applied_parent_origin: Cell::new(Point::default()),
            visible: Cell::new(true),
            device_loss: RefCell::new(None),
        })
    }

    fn ensure_healthy(&self) -> Result<()> {
        if let Some(reason) = self.device_loss.borrow().as_ref() {
            anyhow::bail!("external GPU surface is unavailable after device loss: {reason}");
        }
        Ok(())
    }

    fn record_device_loss(&self, error: &anyhow::Error) {
        if self.device_loss.borrow().is_some() {
            return;
        }

        let error_code = error
            .downcast_ref::<windows::core::Error>()
            .map(|windows_error| windows_error.code());
        let known_device_loss = error_code.is_some_and(|code| {
            code == DXGI_ERROR_DEVICE_REMOVED
                || code == DXGI_ERROR_DEVICE_RESET
                || code == DXGI_ERROR_DEVICE_HUNG
                || code == DXGI_ERROR_DRIVER_INTERNAL_ERROR
        });
        let removed_reason = unsafe { self.media_device.device().GetDeviceRemovedReason().err() };

        if known_device_loss || removed_reason.is_some() {
            let detail = removed_reason
                .map(|reason| format!("GetDeviceRemovedReason returned {reason}"))
                .or_else(|| error_code.map(|code| format!("DXGI HRESULT {code:?}")))
                .unwrap_or_else(|| error.to_string());
            *self.device_loss.borrow_mut() = Some(detail);
        }
    }

    pub fn fault_reason(&self) -> Option<String> {
        self.device_loss.borrow().clone()
    }

    fn is_faulted(&self) -> bool {
        self.device_loss.borrow().is_some()
    }

    fn apply_bounds(&self, bounds: Bounds<DevicePixels>) -> Result<()> {
        self.ensure_healthy()?;
        let result = self.apply_bounds_inner(bounds);
        if let Err(error) = &result {
            self.record_device_loss(error);
        }
        result
    }

    fn apply_bounds_inner(&self, bounds: Bounds<DevicePixels>) -> Result<()> {
        let parent_origin = self.parent_origin.get();
        let previous_bounds = self.bounds.get();
        let applied_parent_origin = self.applied_parent_origin.get();
        if previous_bounds.origin.x == bounds.origin.x
            && previous_bounds.origin.y == bounds.origin.y
            && previous_bounds.size.width == bounds.size.width
            && previous_bounds.size.height == bounds.size.height
            && applied_parent_origin.x == parent_origin.x
            && applied_parent_origin.y == parent_origin.y
        {
            return Ok(());
        }

        let x = (bounds.origin.x - parent_origin.x).0 as f32;
        let y = (bounds.origin.y - parent_origin.y).0 as f32;
        let width = bounds.size.width.0.max(0) as u32;
        let height = bounds.size.height.0.max(0) as u32;

        // Match the composition swap chain to the host region in device pixels.
        // Resize only when its integer dimensions change, not on every redraw.
        if width > 0 && height > 0 && self.swap_chain_size.get() != (width, height) {
            unsafe {
                self.swap_chain.ResizeBuffers(
                    0,
                    width,
                    height,
                    DXGI_FORMAT_UNKNOWN,
                    DXGI_SWAP_CHAIN_FLAG(0),
                )?;
            }
            let back_buffer: ID3D11Texture2D = unsafe { self.swap_chain.GetBuffer(0)? };
            let render_target: ID3D11RenderTargetView =
                unsafe { self.media_device.device().CreateRenderTargetView(&back_buffer, None)? };
            self.media_device.with_immediate_context(|context| unsafe {
                context.ClearRenderTargetView(&render_target, &[0.08, 0.28, 0.62, 1.0]);
                context.Flush();
            });
            unsafe { self.swap_chain.Present(0, DXGI_PRESENT(0))?; }
            self.swap_chain_size.set((width, height));
        }

        unsafe {
            self.visual.SetOffsetX2(x)?;
            self.visual.SetOffsetY2(y)?;
            self.clip.SetLeft2(0.0)?;
            self.clip.SetTop2(0.0)?;
            self.clip.SetRight2(width as f32)?;
            self.clip.SetBottom2(height as f32)?;
            self.composition_device.Commit()?;
        }
        self.bounds.set(bounds);
        self.applied_parent_origin.set(parent_origin);
        Ok(())
    }
}

impl PlatformSurfaceAttachment for WindowsExternalGpuSurface {
    fn set_bounds(&self, bounds: Bounds<DevicePixels>) -> Result<()> {
        self.apply_bounds(bounds)
    }

    fn bounds(&self) -> Bounds<DevicePixels> {
        self.bounds.get()
    }

    fn set_parent_origin(&self, origin: Point<DevicePixels>) -> Result<()> {
        self.parent_origin.set(origin);
        self.apply_bounds(self.bounds.get())
    }

    // The GPUI-facing wrapper belongs to its own DirectComposition device.
    // The media child visual is owned by media_composition_device and commits
    // independently. Rebuilding GPUI's compositor does not invalidate either.
    fn compositor_recreated(&self, _platform_context: &dyn std::any::Any) -> Result<()> {
        self.ensure_healthy()?;
        let result = unsafe { self.composition_device.Commit() }.map_err(anyhow::Error::from);
        if let Err(error) = &result {
            self.record_device_loss(error);
        }
        result?;
        Ok(())
    }

    fn set_visible(&self, visible: bool) -> Result<()> {
        // GPUI removes a composition surface by hiding it before updating the
        // tree. Once the producer device is lost, avoid touching its COM
        // objects but still allow the surface to be detached from GPUI.
        if self.is_faulted() {
            self.visible.set(visible);
            return Ok(());
        }
        self.ensure_healthy()?;
        if self.visible.get() == visible {
            return Ok(());
        }
        let result = (|| -> Result<()> {
            unsafe {
                if visible {
                    self.visual.SetEffect(None)?;
                } else {
                    self.visual.SetEffect(&self.hidden_effect)?;
                }
                self.composition_device.Commit()?;
            }
            Ok(())
        })();
        if let Err(error) = &result {
            self.record_device_loss(error);
        }
        result?;
        self.visible.set(visible);
        Ok(())
    }

    fn platform_handle(&self) -> Result<Box<dyn std::any::Any>> {
        Ok(Box::new(self.visual.cast::<IUnknown>()?))
    }
}

/// Positions the external visual from the actual GPUI layout bounds.
pub fn host(surface: Rc<std::cell::RefCell<Option<WindowCompositionSurface>>>) -> impl IntoElement {
    canvas(
        move |bounds, window, _| {
            if let Some(surface) = surface.borrow().as_ref() {
                if !surface.is_faulted() {
                    if let Err(error) = surface.platform_surface().and_then(|attachment| {
                        attachment.set_bounds(bounds.to_device_pixels(window.scale_factor()))
                    }) {
                        eprintln!("EasyEdit preview surface bounds update failed: {error}");
                    }
                }
            }
        },
        |_, _, _, _| {},
    )
    .w_full()
    .h_64()
}
