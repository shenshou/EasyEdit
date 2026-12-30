//! Narrow FFmpeg 9.1 D3D11VA interop boundary.
//!
//! ffmpeg-sys-next exposes the generic AVHWDeviceContext API but does not
//! generate bindings for hwcontext_d3d11va.h. Keep the small version-pinned
//! ABI declaration here rather than leaking FFmpeg pointers into app/UI code.

use std::{
    ffi::c_void,
    marker::PhantomData,
    mem::{offset_of, size_of},
    rc::Rc,
};

use anyhow::{Result, bail, ensure};
use ffmpeg_sys_next::{
    AVBufferRef, AVHWDeviceContext, AVHWDeviceType, av_buffer_unref,
    av_hwdevice_ctx_alloc, av_hwdevice_ctx_init,
};
use windows::{
    Win32::Graphics::Direct3D11::ID3D11Multithread,
    core::Interface,
};

use crate::MediaGpuDevice;

/// FFmpeg 9.1 libavutil/hwcontext_d3d11va.h ABI.
///
/// The COM pointers written into this structure transfer one AddRef'd
/// reference to FFmpeg. FFmpeg releases those references with the device
/// context. Do not copy this layout to another FFmpeg major/minor without
/// re-auditing the corresponding upstream header.
#[repr(C)]
struct AVD3D11VADeviceContext {
    device: *mut c_void,
    device_context: *mut c_void,
    video_device: *mut c_void,
    video_context: *mut c_void,
    lock: Option<unsafe extern "C" fn(lock_ctx: *mut c_void)>,
    unlock: Option<unsafe extern "C" fn(lock_ctx: *mut c_void)>,
    lock_ctx: *mut c_void,
    bind_flags: u32,
    misc_flags: u32,
}

/// FFmpeg 9.1 descriptor shape. Ordinary decoded AVFrames expose the texture
/// and array slice through data[0]/data[1]; this descriptor is not assumed to
/// back AVFrame.buf[0].
#[repr(C)]
#[allow(dead_code)]
struct AVD3D11FrameDescriptor {
    texture: *mut c_void,
    index: isize,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<AVD3D11VADeviceContext>() == 64);
    assert!(offset_of!(AVD3D11VADeviceContext, bind_flags) == 56);
    assert!(offset_of!(AVD3D11VADeviceContext, misc_flags) == 60);
    assert!(size_of::<AVD3D11FrameDescriptor>() == 16);
};

/// Owns the FFmpeg AVHWDeviceContext and the callback context it references.
/// !Send/!Sync is intentional: create, use, and destroy it on the media worker.
pub(crate) struct FfmpegD3d11Device {
    reference: *mut AVBufferRef,
    // Store the COM interface address as an integer so the C callbacks can
    // safely reach the free-threaded D3D11 interface without sharing a
    // windows-rs !Send wrapper across FFmpeg decoder threads.
    lock_context: Box<usize>,
    _thread_affinity: PhantomData<Rc<()>>,
}

impl FfmpegD3d11Device {
    /// Wraps the media worker's existing D3D11 device; FFmpeg does not create
    /// a second adapter/device. The worker must outlive this owner.
    pub(crate) fn new(gpu: &MediaGpuDevice) -> Result<Self> {
        let reference = unsafe {
            av_hwdevice_ctx_alloc(AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA)
        };
        if reference.is_null() {
            bail!("FFmpeg could not allocate a D3D11VA hardware-device context");
        }

        let mut owner = Self {
            reference,
            lock_context: Box::new(gpu.multithread().clone().into_raw() as usize),
            _thread_affinity: PhantomData,
        };

        let device_context = unsafe {
            (*owner.reference).data.cast::<AVHWDeviceContext>()
        };
        ensure!(
            !device_context.is_null(),
            "FFmpeg allocated an empty hardware-device reference"
        );
        let d3d11_context = unsafe {
            (*device_context).hwctx.cast::<AVD3D11VADeviceContext>()
        };
        ensure!(
            !d3d11_context.is_null(),
            "FFmpeg did not allocate its D3D11VA device context"
        );

        let lock_context = (&mut *owner.lock_context as *mut usize).cast::<c_void>();
        unsafe {
            // Clone() AddRefs each COM object. into_raw() transfers those
            // independent references to FFmpeg's device-context destructor.
            (*d3d11_context).device = gpu.device().clone().into_raw();
            (*d3d11_context).device_context = gpu.immediate_context().clone().into_raw();
            (*d3d11_context).lock = Some(d3d11_lock);
            (*d3d11_context).unlock = Some(d3d11_unlock);
            (*d3d11_context).lock_ctx = lock_context;
        }

        let result = unsafe { av_hwdevice_ctx_init(owner.reference) };
        ensure!(
            result >= 0,
            "FFmpeg D3D11VA hardware-device initialization failed ({result})"
        );
        Ok(owner)
    }

    pub(crate) fn as_ptr(&self) -> *mut AVBufferRef {
        self.reference
    }
}

unsafe extern "C" fn d3d11_lock(lock_context: *mut c_void) {
    if !lock_context.is_null() {
        // SAFETY: lock_context points to a stable Box<usize> owned by
        // FfmpegD3d11Device. It contains an independently AddRef'd COM
        // interface pointer. ID3D11Multithread is designed to serialize
        // D3D11 context access across threads.
        let interface = unsafe { *lock_context.cast::<usize>() as *mut c_void };
        let vtable = unsafe { *interface.cast::<*const D3D11MultithreadVTable>() };
        unsafe { ((*vtable).enter)(interface) };
    }
}

unsafe extern "C" fn d3d11_unlock(lock_context: *mut c_void) {
    if !lock_context.is_null() {
        // SAFETY: same lifetime and COM interface invariant as d3d11_lock.
        let interface = unsafe { *lock_context.cast::<usize>() as *mut c_void };
        let vtable = unsafe { *interface.cast::<*const D3D11MultithreadVTable>() };
        unsafe { ((*vtable).leave)(interface) };
    }
}

#[repr(C)]
struct D3D11MultithreadVTable {
    _query_interface: *const c_void,
    _add_ref: *const c_void,
    _release: *const c_void,
    _get_multithread_protected: *const c_void,
    _set_multithread_protected: *const c_void,
    enter: unsafe extern "system" fn(this: *mut c_void),
    leave: unsafe extern "system" fn(this: *mut c_void),
}

impl Drop for FfmpegD3d11Device {
    fn drop(&mut self) {
        if !self.reference.is_null() {
            // FFmpeg may still call the lock callbacks while destroying the
            // device context, so keep lock_context and its COM reference alive
            // until after av_buffer_unref has completed.
            unsafe { av_buffer_unref(&mut self.reference) };
        }
        let raw_lock_context = *self.lock_context as *mut c_void;
        if !raw_lock_context.is_null() {
            // SAFETY: this is the independent AddRef transferred into the
            // Box<usize> at construction. The COM reference is released once,
            // after FFmpeg can no longer invoke its callbacks.
            drop(unsafe { ID3D11Multithread::from_raw(raw_lock_context) });
        }
    }
}
