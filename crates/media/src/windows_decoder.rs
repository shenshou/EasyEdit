//! FFmpeg demux/decode boundary for the Windows media worker.
//!
//! This module intentionally keeps AVFormatContext/AVCodecContext/AVFrame
//! pointers inside easyedit-media. Hardware frames remain referenced until
//! their consumer has finished using the underlying D3D11 texture.

use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    marker::PhantomData,
    os::windows::ffi::OsStrExt,
    path::Path,
    ptr,
    rc::Rc,
};

use anyhow::{Context as _, Result, anyhow, ensure};
use ffmpeg_sys_next::{
    AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX, AVCodec, AVCodecContext, AVCodecHWConfig,
    AVCodecParameters, AVDictionary, AVERROR_EOF, AVFormatContext, AVFrame, AVHWDeviceType,
    AVMediaType, AVPacket, AVPixelFormat, AVRational, av_buffer_ref, av_dict_free, av_dict_set,
    av_find_best_stream, av_frame_alloc, av_frame_clone, av_frame_free, av_frame_unref,
    av_packet_alloc, av_packet_free, av_packet_unref, av_read_frame, av_strerror,
    avcodec_alloc_context3, avcodec_free_context, avcodec_get_hw_config, avcodec_open2,
    avcodec_parameters_to_context, avcodec_receive_frame, avcodec_send_packet,
    avformat_close_input, avformat_find_stream_info, avformat_open_input,
};

use crate::windows_ffmpeg::FfmpegD3d11Device;

// EAGAIN is 11 in the Windows CRT used by the pinned MSVC FFmpeg build.
// FFmpeg returns AVERROR(EAGAIN), i.e. -11, from send/receive APIs.
const AVERROR_EAGAIN: c_int = -11;

struct FormatContext(*mut AVFormatContext);

impl Drop for FormatContext {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { avformat_close_input(&mut self.0) };
        }
    }
}

struct CodecContext(*mut AVCodecContext);

impl Drop for CodecContext {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { avcodec_free_context(&mut self.0) };
        }
    }
}

struct Packet(*mut AVPacket);

impl Drop for Packet {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { av_packet_free(&mut self.0) };
        }
    }
}

struct FrameRef(*mut AVFrame);

impl Drop for FrameRef {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { av_frame_free(&mut self.0) };
        }
    }
}

/// A decoded frame whose AVFrame reference owns its backing buffers. For
/// D3D11VA, keep this object alive until all GPU commands reading its texture
/// have completed.
pub(crate) struct DecodedVideoFrame<'a> {
    frame: FrameRef,
    _device: Option<&'a FfmpegD3d11Device>,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pts: i64,
    pub(crate) time_base: AVRational,
    surface: DecodedSurface,
    _thread_affinity: PhantomData<Rc<()>>,
}

#[derive(Clone, Copy)]
enum DecodedSurface {
    Software,
    D3d11 {
        texture: *mut c_void,
        array_slice: usize,
    },
}

impl<'a> DecodedVideoFrame<'a> {
    pub(crate) fn d3d11_texture(&self) -> Option<(*mut c_void, usize)> {
        match self.surface {
            DecodedSurface::D3d11 {
                texture,
                array_slice,
            } => Some((texture, array_slice)),
            DecodedSurface::Software => None,
        }
    }

    pub(crate) fn is_hardware(&self) -> bool {
        matches!(self.surface, DecodedSurface::D3d11 { .. })
    }

    #[allow(dead_code)]
    pub(crate) fn frame_ref(&self) -> *mut AVFrame {
        self.frame.0
    }
}

/// Owns one demuxer, decoder, packet and scratch frame. The optional device
/// borrow guarantees that FFmpeg's lock callback context outlives the codec
/// and every frame returned from it.
pub(crate) struct FfmpegVideoDecoder<'a> {
    packet: Packet,
    scratch_frame: FrameRef,
    codec: CodecContext,
    format: FormatContext,
    video_stream_index: c_int,
    time_base: AVRational,
    packet_pending: bool,
    demux_eof: bool,
    flush_sent: bool,
    hardware_device: Option<&'a FfmpegD3d11Device>,
    _thread_affinity: PhantomData<Rc<()>>,
}

impl<'a> FfmpegVideoDecoder<'a> {
    /// Opens a local file. Supplying a D3D11VA device requests hardware decode;
    /// None selects the decoder's normal software format path.
    pub(crate) fn open(
        path: &Path,
        hardware_device: Option<&'a FfmpegD3d11Device>,
    ) -> Result<Self> {
        ensure!(
            path.is_file(),
            "media path is not a local file: {}",
            path.display()
        );
        let path = path_to_cstring(path)?;
        let mut format = FormatContext(ptr::null_mut());

        let mut options: *mut AVDictionary = ptr::null_mut();
        let option_result = unsafe {
            av_dict_set(
                &mut options,
                c"protocol_whitelist".as_ptr(),
                c"file,pipe".as_ptr(),
                0,
            )
        };
        if option_result < 0 {
            unsafe { av_dict_free(&mut options) };
            return Err(ffmpeg_error(
                "setting local protocol whitelist",
                option_result,
            ));
        }

        let open_result =
            unsafe { avformat_open_input(&mut format.0, path.as_ptr(), ptr::null(), &mut options) };
        unsafe { av_dict_free(&mut options) };
        if open_result < 0 {
            return Err(ffmpeg_error("opening media input", open_result));
        }

        let info_result = unsafe { avformat_find_stream_info(format.0, ptr::null_mut()) };
        if info_result < 0 {
            return Err(ffmpeg_error(
                "reading media stream information",
                info_result,
            ));
        }

        let mut decoder: *const AVCodec = ptr::null();
        let stream_index = unsafe {
            av_find_best_stream(
                format.0,
                AVMediaType::AVMEDIA_TYPE_VIDEO,
                -1,
                -1,
                &mut decoder,
                0,
            )
        };
        if stream_index < 0 {
            return Err(ffmpeg_error(
                "finding a decodable video stream",
                stream_index,
            ));
        }
        ensure!(!decoder.is_null(), "FFmpeg did not return a video decoder");

        let stream = unsafe { *(*format.0).streams.add(stream_index as usize) };
        ensure!(!stream.is_null(), "FFmpeg returned a null video stream");
        let codec_parameters: *mut AVCodecParameters = unsafe { (*stream).codecpar };
        ensure!(
            !codec_parameters.is_null(),
            "FFmpeg returned null video codec parameters"
        );

        let codec = CodecContext(unsafe { avcodec_alloc_context3(decoder) });
        ensure!(
            !codec.0.is_null(),
            "allocating FFmpeg decoder context failed"
        );

        let parameters_result = unsafe { avcodec_parameters_to_context(codec.0, codec_parameters) };
        if parameters_result < 0 {
            return Err(ffmpeg_error(
                "copying video stream parameters",
                parameters_result,
            ));
        }
        unsafe {
            (*codec.0).pkt_timebase = (*stream).time_base;
        }

        if let Some(device) = hardware_device {
            ensure!(
                codec_supports_d3d11(decoder),
                "the selected video decoder does not advertise FFmpeg D3D11VA device-context support"
            );
            let device_reference = unsafe { av_buffer_ref(device.as_ptr()) };
            ensure!(
                !device_reference.is_null(),
                "referencing the FFmpeg D3D11VA device context failed"
            );
            unsafe {
                (*codec.0).hw_device_ctx = device_reference;
                (*codec.0).get_format = Some(select_d3d11_format);
            }
        }

        let codec_open_result = unsafe { avcodec_open2(codec.0, decoder, ptr::null_mut()) };
        if codec_open_result < 0 {
            return Err(ffmpeg_error("opening video decoder", codec_open_result));
        }

        let packet = Packet(unsafe { av_packet_alloc() });
        ensure!(!packet.0.is_null(), "allocating FFmpeg packet failed");
        let scratch_frame = FrameRef(unsafe { av_frame_alloc() });
        ensure!(!scratch_frame.0.is_null(), "allocating FFmpeg frame failed");

        let time_base = unsafe { (*stream).time_base };
        Ok(Self {
            packet,
            scratch_frame,
            codec,
            format,
            video_stream_index: stream_index,
            time_base,
            packet_pending: false,
            demux_eof: false,
            flush_sent: false,
            hardware_device,
            _thread_affinity: PhantomData,
        })
    }

    /// Returns the next decoded frame, draining the codec at end-of-stream.
    /// The returned AVFrame clone keeps its buffers alive independently of the
    /// decoder's scratch frame.
    pub(crate) fn next_frame(&mut self) -> Result<Option<DecodedVideoFrame<'a>>> {
        loop {
            let receive_result =
                unsafe { avcodec_receive_frame(self.codec.0, self.scratch_frame.0) };
            if receive_result == 0 {
                let cloned = unsafe { av_frame_clone(self.scratch_frame.0) };
                unsafe { av_frame_unref(self.scratch_frame.0) };
                ensure!(!cloned.is_null(), "cloning decoded FFmpeg frame failed");
                let frame = unsafe { &*cloned };
                let pixel_format = frame.format;
                let surface = if pixel_format == AVPixelFormat::AV_PIX_FMT_D3D11 as c_int {
                    let texture = frame.data[0].cast::<c_void>();
                    ensure!(!texture.is_null(), "D3D11VA frame has a null texture");
                    DecodedSurface::D3d11 {
                        texture,
                        array_slice: frame.data[1] as usize,
                    }
                } else {
                    ensure!(
                        self.hardware_device.is_none(),
                        "D3D11VA decoder returned a non-D3D11 frame format"
                    );
                    DecodedSurface::Software
                };
                return Ok(Some(DecodedVideoFrame {
                    frame: FrameRef(cloned),
                    _device: self.hardware_device,
                    width: frame.width.max(0) as u32,
                    height: frame.height.max(0) as u32,
                    pts: frame.best_effort_timestamp,
                    time_base: self.time_base,
                    surface,
                    _thread_affinity: PhantomData,
                }));
            }

            if receive_result == AVERROR_EOF {
                return Ok(None);
            }
            if receive_result != AVERROR_EAGAIN {
                return Err(ffmpeg_error(
                    "receiving decoded video frame",
                    receive_result,
                ));
            }

            if self.packet_pending {
                let send_result = unsafe { avcodec_send_packet(self.codec.0, self.packet.0) };
                if send_result == 0 {
                    unsafe { av_packet_unref(self.packet.0) };
                    self.packet_pending = false;
                    continue;
                }
                if send_result == AVERROR_EAGAIN {
                    // FFmpeg requires the opposite end of the send/receive
                    // pair to make progress when one side reports EAGAIN.
                    continue;
                }
                unsafe { av_packet_unref(self.packet.0) };
                self.packet_pending = false;
                return Err(ffmpeg_error("sending compressed video packet", send_result));
            }

            if self.demux_eof {
                if !self.flush_sent {
                    let flush_result = unsafe { avcodec_send_packet(self.codec.0, ptr::null()) };
                    if flush_result < 0 {
                        return Err(ffmpeg_error("flushing video decoder", flush_result));
                    }
                    self.flush_sent = true;
                    continue;
                }
                return Ok(None);
            }

            loop {
                let read_result = unsafe { av_read_frame(self.format.0, self.packet.0) };
                if read_result == AVERROR_EOF {
                    self.demux_eof = true;
                    break;
                }
                if read_result < 0 {
                    unsafe { av_packet_unref(self.packet.0) };
                    return Err(ffmpeg_error("reading compressed media packet", read_result));
                }

                let stream_index = unsafe { (*self.packet.0).stream_index };
                if stream_index == self.video_stream_index {
                    self.packet_pending = true;
                    break;
                }
                unsafe { av_packet_unref(self.packet.0) };
            }
        }
    }
}

fn codec_supports_d3d11(codec: *const AVCodec) -> bool {
    let mut index = 0;
    loop {
        let config: *const AVCodecHWConfig = unsafe { avcodec_get_hw_config(codec, index) };
        if config.is_null() {
            return false;
        }
        let config = unsafe { &*config };
        if config.device_type == AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA
            && (config.methods & (AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as i32)) != 0
            && config.pix_fmt == AVPixelFormat::AV_PIX_FMT_D3D11
        {
            return true;
        }
        index += 1;
    }
}

unsafe extern "C" fn select_d3d11_format(
    _codec_context: *mut AVCodecContext,
    formats: *const AVPixelFormat,
) -> AVPixelFormat {
    if formats.is_null() {
        return AVPixelFormat::AV_PIX_FMT_NONE;
    }
    let mut current = formats;
    loop {
        let format = unsafe { *current };
        if format == AVPixelFormat::AV_PIX_FMT_NONE {
            break;
        }
        if format == AVPixelFormat::AV_PIX_FMT_D3D11 {
            return format;
        }
        current = unsafe { current.add(1) };
    }
    AVPixelFormat::AV_PIX_FMT_NONE
}

fn path_to_cstring(path: &Path) -> Result<CString> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    let path = String::from_utf16(&wide).context("converting Windows media path to UTF-8")?;
    CString::new(path).context("media path contains an embedded NUL byte")
}

fn ffmpeg_error(operation: &str, code: c_int) -> anyhow::Error {
    let mut buffer = [0 as c_char; 256];
    let result = unsafe { av_strerror(code, buffer.as_mut_ptr(), buffer.len()) };
    let detail = if result >= 0 {
        unsafe { CStr::from_ptr(buffer.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    } else {
        format!("FFmpeg error code {code}")
    };
    anyhow!("{operation} failed: {detail} ({code})")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn software_decoder_reads_frames_from_ci_sample() {
        let Some(path) = std::env::var_os("EASYEDIT_TEST_VIDEO") else {
            return;
        };
        let path = Path::new(&path);
        let mut decoder = FfmpegVideoDecoder::open(path, None)
            .expect("opening the generated FFmpeg software-decode sample");
        let mut decoded_frames = 0;
        while let Some(frame) = decoder
            .next_frame()
            .expect("decoding the generated FFmpeg software-decode sample")
        {
            assert!(frame.width > 0);
            assert!(frame.height > 0);
            assert!(!frame.is_hardware());
            decoded_frames += 1;
        }
        assert!(decoded_frames > 0, "the generated sample decoded no frames");
    }
}
