//! D3D11 Video Processor presentation for FFmpeg D3D11VA frames.
//!
//! Only GPU-resident D3D11 frames are accepted here. Software frames require
//! a separate explicit upload path and are never silently read back here.

use std::mem::ManuallyDrop;

use anyhow::{Context as _, Result, ensure};
use windows::{
    Win32::{
        Foundation::BOOL,
        Graphics::{
            Direct3D11::{
                D3D11_QUERY_DESC, D3D11_QUERY_EVENT, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
                D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
                D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
                D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK,
                D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D, ID3D11Query,
                ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoDevice, ID3D11VideoProcessor,
                ID3D11VideoProcessorEnumerator,
            },
            Dxgi::{Common::DXGI_RATIONAL, DXGI_PRESENT, IDXGISwapChain1},
        },
    },
    core::Interface,
};

use crate::{MediaGpuDevice, windows_decoder::DecodedVideoFrame};

/// Video Processor resources are tied to a fixed input/output geometry.
pub(crate) struct VideoFramePresenter {
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    output_width: u32,
    output_height: u32,
}

impl VideoFramePresenter {
    pub(crate) fn new(
        gpu: &MediaGpuDevice,
        input_width: u32,
        input_height: u32,
        output_width: u32,
        output_height: u32,
    ) -> Result<Self> {
        ensure!(
            input_width > 0 && input_height > 0 && output_width > 0 && output_height > 0,
            "video processor dimensions must be non-zero"
        );
        let video_device: ID3D11VideoDevice = gpu
            .device()
            .cast()
            .context("D3D11 video device interface is unavailable")?;
        let video_context: ID3D11VideoContext = gpu
            .immediate_context()
            .cast()
            .context("D3D11 video context interface is unavailable")?;

        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: DXGI_RATIONAL {
                Numerator: 30,
                Denominator: 1,
            },
            InputWidth: input_width,
            InputHeight: input_height,
            OutputFrameRate: DXGI_RATIONAL {
                Numerator: 30,
                Denominator: 1,
            },
            OutputWidth: output_width,
            OutputHeight: output_height,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK,
        };
        let enumerator = unsafe { video_device.CreateVideoProcessorEnumerator(&content) }
            .context("creating D3D11 video processor enumerator")?;
        let processor = unsafe { video_device.CreateVideoProcessor(&enumerator, 0) }
            .context("creating D3D11 video processor")?;

        Ok(Self {
            video_device,
            video_context,
            enumerator,
            processor,
            output_width,
            output_height,
        })
    }

    /// Queue one hardware frame into the composition swap chain. The returned
    /// owner keeps the AVFrame clone alive until the GPU event query completes.
    pub(crate) fn present<'a>(
        &self,
        gpu: &MediaGpuDevice,
        swap_chain: &IDXGISwapChain1,
        frame: DecodedVideoFrame<'a>,
    ) -> Result<InFlightVideoFrame<'a>> {
        ensure!(
            frame.width > 0 && frame.height > 0,
            "decoded frame dimensions are invalid"
        );
        let (texture_pointer, array_slice) = frame
            .d3d11_texture()
            .context("Video Processor requires a D3D11 hardware-decoded frame")?;
        ensure!(
            array_slice <= u32::MAX as usize,
            "D3D11 array slice is out of range"
        );

        // Borrow AVFrame.data[0]; the AVFrame clone moved into InFlightVideoFrame
        // owns the texture reference and prevents the decoder surface being reused.
        let raw_texture = texture_pointer;
        let texture = unsafe { ID3D11Texture2D::from_raw_borrowed(&raw_texture) }
            .context("decoded D3D11 texture pointer is null")?;

        let input_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: array_slice as u32,
                },
            },
        };
        let mut input_view = None;
        unsafe {
            self.video_device.CreateVideoProcessorInputView(
                texture,
                &self.enumerator,
                &input_desc,
                Some(&mut input_view),
            )?;
        }
        let input_view = input_view.context("creating D3D11 video processor input view")?;

        let back_buffer: ID3D11Texture2D = unsafe { swap_chain.GetBuffer(0) }
            .context("acquiring composition swap-chain back buffer")?;
        let output_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
            },
        };
        let mut output_view = None;
        unsafe {
            self.video_device.CreateVideoProcessorOutputView(
                &back_buffer,
                &self.enumerator,
                &output_desc,
                Some(&mut output_view),
            )?;
        }
        let output_view = output_view.context("creating D3D11 video processor output view")?;

        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: BOOL(1),
            pInputSurface: ManuallyDrop::new(Some(input_view)),
            ..Default::default()
        };
        let blit_result = gpu.with_immediate_context(|_| unsafe {
            self.video_context
                .VideoProcessorBlt(&self.processor, &output_view, 0, &[stream])
        });
        // The generated projection wraps this COM field in ManuallyDrop.
        drop(ManuallyDrop::into_inner(std::mem::replace(
            &mut stream.pInputSurface,
            ManuallyDrop::new(None),
        )));
        blit_result.context("converting decoded frame with D3D11 VideoProcessorBlt")?;

        let query_desc = D3D11_QUERY_DESC {
            Query: D3D11_QUERY_EVENT,
            MiscFlags: 0,
        };
        let mut query = None;
        unsafe {
            gpu.device().CreateQuery(&query_desc, Some(&mut query))?;
        }
        let query: ID3D11Query = query.context("creating D3D11 frame completion query")?;
        gpu.with_immediate_context(|context| unsafe {
            context.End(&query);
            context.Flush();
        });
        unsafe {
            swap_chain.Present(0, DXGI_PRESENT(0)).ok()?;
        }

        Ok(InFlightVideoFrame {
            _frame: frame,
            query,
        })
    }

    pub(crate) fn output_size(&self) -> (u32, u32) {
        (self.output_width, self.output_height)
    }
}

/// Retains the decoded frame until the event query confirms GPU completion.
pub(crate) struct InFlightVideoFrame<'a> {
    _frame: DecodedVideoFrame<'a>,
    query: ID3D11Query,
}

impl InFlightVideoFrame<'_> {
    /// Poll without blocking and without flushing the D3D11 command queue.
    pub(crate) fn is_complete(&self, gpu: &MediaGpuDevice) -> Result<bool> {
        let mut completed = BOOL(0);
        gpu.with_immediate_context(|context| unsafe {
            context.GetData(
                &self.query,
                Some((&mut completed as *mut BOOL).cast()),
                std::mem::size_of::<BOOL>() as u32,
                1,
            )
        })
        .context("polling D3D11 frame completion query")?;
        Ok(completed.as_bool())
    }
}
