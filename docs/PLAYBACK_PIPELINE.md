# Windows GPU Playback Pipeline

Status: architecture investigation; no playback implementation is committed yet.

## Decision

Keep the primary architecture native: Rust + GPUI for the application UI, FFmpeg for media demux/decode/encode, and a Windows GPU presentation path. Do not introduce Chromium unless a validated native path cannot meet compatibility, seek responsiveness, stability, or maintenance requirements.

The first Windows presentation candidate is a DirectComposition external visual owned by the media presentation subsystem and embedded into GPUI Fast's composition tree. This is a candidate, not yet an implementation commitment.

## Verified API facts

1. GPUI Fast's Windows D3D11 composition renderer recognizes `PlatformCompositionSurfaceContent::ExternalGpu`. It obtains an `IDCompositionVisual` from the attachment's platform handle and inserts that visual into the composition visual tree.
2. The attachment contract exposes bounds, parent origin, visibility, a platform handle, and a compositor-recreation callback. On Windows the platform handle is an `IDCompositionVisual`.
3. Microsoft documents that `IDCompositionVisual::SetContent` accepts either an `IDCompositionSurface` or an `IDXGISwapChain1`.
4. Microsoft documents that visuals created by different DirectComposition device objects can be combined in the same visual tree. This is important: the media subsystem may own a D3D11 device and its DirectComposition device rather than requiring access to GPUI's private D3D11 device.
5. FFmpeg D3D11VA frames expose an `ID3D11Texture2D` plus an array-slice index. The texture remains reference-counted through the frame buffer.
6. FFmpeg's D3D11VA context permits configuring device/context and texture bind/misc flags. Some formats, notably `DXGI_FORMAT_420_OPAQUE`, cannot use shader-resource binding.

## Candidate Windows pipeline

```text
FFmpeg demux + D3D11VA decode
        |
        | AVFrame: ID3D11Texture2D + array slice
        v
D3D11 video processor (or a GPU shader conversion path)
        |
        | GPU-side format conversion / scale into composition swap-chain buffer
        v
IDXGISwapChain1 (composition swap chain)
        |
        v
Media-owned IDCompositionVisual
        |
        | GPUI Fast ExternalGpu attachment
        v
GPUI Fast DirectComposition visual tree
        |
        v
Windows compositor / display
```

The video-processor step is a GPU operation. It may involve a GPU-to-GPU write into the swap-chain back buffer, so this should be described as a GPU-resident presentation path, not automatically as literal zero-copy. It avoids the expensive GPU-to-CPU readback followed by CPU-to-GPU re-upload.

A shader-based NV12/P010 conversion may be evaluated later. The D3D11 video processor is the simpler first candidate because it can consume decoder surfaces through video-processor input views without requiring the decoder texture to be exposed as a normal shader resource in every supported format.

## Device ownership and recovery

- Prefer a media-owned D3D11 device created on the selected adapter. Initialize FFmpeg's D3D11VA device context with that device so decoded frames and the presentation swap chain share a device.
- Create a DirectComposition device from that D3D11 device's DXGI device, then create a visual and set its content to the composition swap chain.
- Expose that visual through GPUI Fast's Windows external-surface attachment.
- Keep media-device recovery separate from GPUI window-compositor recovery. On media-device loss, recreate the FFmpeg device/decoder, swap chain, and media visual; update the attachment's platform handle. On GPUI compositor recreation, verify that the external visual remains valid and is reinserted into the new root. The attachment callback is the lifecycle hook; its exact implementation still needs a Windows prototype.
- Retain FFmpeg frame references until the GPU has finished consuming the corresponding texture. Use bounded frame queues and explicit synchronization; never let decoder surfaces be recycled while the video processor still reads them.

## Important integration constraint

The external-surface API is present in GPUI Fast, not established as a capability of the currently pinned upstream GPUI Kit runtime by itself. The current EasyEdit dependency is `gpui-kit = 1.1.0`. Before adopting this route, verify whether the compatible GPUI Fast backend can be enabled without maintaining a long-lived GPUI fork and without breaking GPUI Kit.

GPUI Fast's D3D11 renderer currently keeps its own D3D11 device fields crate-private. The external-visual approach is promising partly because DirectComposition supports combining visuals from different device objects; it does not require exposing those private fields if the media subsystem can own its own D3D11/DirectComposition device and the cross-device visual path works reliably in the actual application.

## Prototype acceptance criteria

The first prototype should be deliberately small: one decoded video, one media-owned D3D11 device, one composition swap chain, one external visual, and a GPUI window. It must verify:

- Hardware decode to D3D11 frames, including texture-array slice handling.
- GPU-side conversion/presentation without CPU frame readback.
- Correct frame pacing and no unbounded frame queue.
- Responsive continuous seeking, with stale decoded frames discarded.
- Correct sizing, clipping, high-DPI scaling, resize, minimize/restore, and multiple displays.
- Stable device-loss recovery and correct COM/frame lifetime management.
- CPU/GPU utilization and memory remain bounded during long playback.

Test common NV12 output first, then P010/HDR and less common formats. Software decode and CPU upload remain compatibility fallbacks, not the preferred high-performance path.

## Architecture fallback

Use the Chromium hybrid option (C) only if the native GPUI/DirectComposition route is shown by prototype and measurement to be impractical or unable to meet the required playback compatibility and interaction quality. Do not add Chromium pre-emptively.

## References

- GPUI Fast Windows composition: https://github.com/longbridge/gpui-fast/blob/main/crates/gpui_renderer_d3d11/src/fast/composition.rs
- GPUI Fast composition API: https://github.com/longbridge/gpui-fast/blob/main/crates/gpui/src/fast/composition.rs
- Microsoft: IDCompositionVisual::SetContent: https://learn.microsoft.com/en-us/windows/desktop/api/dcomp/nf-dcomp-idcompositionvisual-setcontent
- Microsoft: DCompositionCreateDevice: https://learn.microsoft.com/en-us/windows/desktop/api/Dcomp/nf-dcomp-dcompositioncreatedevice
- Microsoft: DirectComposition basic concepts: https://learn.microsoft.com/en-us/windows/desktop/directcomp/basic-concepts
- Microsoft: CreateSwapChainForComposition: https://learn.microsoft.com/en-us/windows/desktop/api/dxgi1_2/nf-dxgi1_2-idxgifactory2-createswapchainforcomposition
- FFmpeg: D3D11VA frame descriptor: https://ffmpeg.org/doxygen/trunk/structAVD3D11FrameDescriptor.html
- FFmpeg: D3D11VA frames context: https://ffmpeg.org/doxygen/trunk/structAVD3D11VAFramesContext.html
