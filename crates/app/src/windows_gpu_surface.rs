use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use anyhow::{Context as _, Result};
use easyedit_media::MediaWorkerHandle;
use gpui_kit::{
    Bounds, DevicePixels, IntoElement, PlatformSurfaceAttachment, Point, Styled,
    WindowCompositionSurface, canvas,
};
use windows::{
    Win32::{
        Foundation::HMODULE,
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0},
            Direct3D11::{
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice,
                ID3D11Device,
            },
            DirectComposition::{
                DCompositionCreateDevice, IDCompositionDevice, IDCompositionEffectGroup,
                IDCompositionRectangleClip, IDCompositionVisual,
            },
            Dxgi::{
                DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
                DXGI_ERROR_DRIVER_INTERNAL_ERROR, IDXGIDevice,
            },
        },
    },
    core::{IUnknown, Interface},
};

/// GPUI owns this UI-side wrapper visual; the media worker owns the child visual,
/// D3D11 device and composition swap chain. Only the marshaled child Visual proxy
/// and a typed command sender cross the UI/media boundary.
pub struct WindowsExternalGpuSurface {
    _ui_device: ID3D11Device,
    composition_device: IDCompositionDevice,
    visual: IDCompositionVisual,
    _media_visual: IDCompositionVisual,
    worker: MediaWorkerHandle,
    clip: IDCompositionRectangleClip,
    hidden_effect: IDCompositionEffectGroup,
    surface_size: Cell<(u32, u32)>,
    bounds: Cell<Bounds<DevicePixels>>,
    parent_origin: Cell<Point<DevicePixels>>,
    applied_parent_origin: Cell<Point<DevicePixels>>,
    visible: Cell<bool>,
    device_loss: RefCell<Option<String>>,
}

impl WindowsExternalGpuSurface {
    pub fn new(
        media_visual: IDCompositionVisual,
        worker: MediaWorkerHandle,
        width: u32,
        height: u32,
    ) -> Result<Self> {
        anyhow::ensure!(
            width > 0 && height > 0,
            "surface dimensions must be non-zero"
        );

        // This device exists only to own the GPUI-facing wrapper Visual. The
        // media child Visual and its swap chain belong to the worker's device.
        let mut ui_device = None;
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1]),
                D3D11_SDK_VERSION,
                Some(&mut ui_device),
                None,
                None,
            )?;
        }
        let ui_device: ID3D11Device = ui_device.context("UI D3D11 device was not created")?;
        let dxgi_device: IDXGIDevice = ui_device.cast()?;
        let composition_device: IDCompositionDevice =
            unsafe { DCompositionCreateDevice(&dxgi_device)? };

        let visual: IDCompositionVisual = unsafe { composition_device.CreateVisual()? };
        let clip: IDCompositionRectangleClip = unsafe { composition_device.CreateRectangleClip()? };
        let hidden_effect: IDCompositionEffectGroup =
            unsafe { composition_device.CreateEffectGroup()? };
        unsafe {
            // DirectComposition supports a child Visual created by another
            // DirectComposition device; each device commits its own Visuals.
            visual.AddVisual(&media_visual, true, None)?;
            visual.SetClip(&clip)?;
            hidden_effect.SetOpacity2(0.0)?;
            composition_device.Commit()?;
        }

        Ok(Self {
            _ui_device: ui_device,
            composition_device,
            visual,
            _media_visual: media_visual,
            worker,
            clip,
            hidden_effect,
            surface_size: Cell::new((width, height)),
            bounds: Cell::new(Bounds::default()),
            parent_origin: Cell::new(Point::default()),
            applied_parent_origin: Cell::new(Point::default()),
            visible: Cell::new(true),
            device_loss: RefCell::new(None),
        })
    }

    fn ensure_ui_healthy(&self) -> Result<()> {
        if let Some(reason) = self.device_loss.borrow().as_ref() {
            anyhow::bail!("UI wrapper GPU surface is unavailable: {reason}");
        }
        Ok(())
    }

    fn ensure_healthy(&self) -> Result<()> {
        if let Some(reason) = self.fault_reason() {
            anyhow::bail!("external GPU surface is unavailable: {reason}");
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
        let removed_reason = unsafe { self._ui_device.GetDeviceRemovedReason().err() };

        if known_device_loss || removed_reason.is_some() {
            let detail = removed_reason
                .map(|reason| format!("GetDeviceRemovedReason returned {reason}"))
                .or_else(|| error_code.map(|code| format!("DXGI HRESULT {code:?}")))
                .unwrap_or_else(|| error.to_string());
            *self.device_loss.borrow_mut() = Some(detail);
        }
    }

    pub fn fault_reason(&self) -> Option<String> {
        self.device_loss
            .borrow()
            .clone()
            .or_else(|| self.worker.failure_reason())
    }

    fn is_faulted(&self) -> bool {
        self.fault_reason().is_some()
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

        // ResizeBuffers and Present remain on the media worker. The UI only
        // sends a size command when the device-pixel dimensions actually change.
        if width > 0 && height > 0 && self.surface_size.get() != (width, height) {
            if let Err(error) = self.worker.resize(width, height) {
                *self.device_loss.borrow_mut() =
                    Some(format!("media worker resize command failed: {error:#}"));
                return Err(error);
            }
            self.surface_size.set((width, height));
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

    fn compositor_recreated(&self, _platform_context: &dyn std::any::Any) -> Result<()> {
        // A failed media worker must not prevent GPUI from rebuilding its
        // independent UI wrapper composition tree.
        self.ensure_ui_healthy()?;
        let result = unsafe { self.composition_device.Commit() }.map_err(anyhow::Error::from);
        if let Err(error) = &result {
            self.record_device_loss(error);
        }
        result?;
        Ok(())
    }

    fn set_visible(&self, visible: bool) -> Result<()> {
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
pub fn host(
    surface: Rc<std::cell::RefCell<Option<WindowCompositionSurface>>>,
    attachment: Option<Rc<WindowsExternalGpuSurface>>,
) -> impl IntoElement {
    canvas(
        move |bounds, window, _| {
            if let (Some(surface), Some(attachment)) =
                (surface.borrow().as_ref(), attachment.as_ref())
            {
                if !attachment.is_faulted() {
                    if let Err(error) = surface.platform_surface().and_then(|platform_surface| {
                        platform_surface.set_bounds(bounds.to_device_pixels(window.scale_factor()))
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
