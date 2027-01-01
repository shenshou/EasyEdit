# 视频播放与预览呈现架构研究

> 状态：Prototype A 的 Windows 媒体 worker、D3D11 静态测试帧、COM-marshaled DirectComposition child Visual、独立 UI wrapper Surface、尺寸命令通道和显式重建路径已通过 Windows CI 的 GPUI Pre/Fast 构建与测试。可选 `ffmpeg-native` 的 FFmpeg 9.1 D3D11VA FFI 编译检查及 CI 软件 demux/decode 样本测试也已通过；目标 Windows 设备上的真实 D3D11VA 解码和呈现仍未验证。本文件记录决策边界，不代表视频播放功能已经完成。

## 结论

EasyEdit 继续采用 Rust + FFmpeg 作为媒体处理主线，GPUI Kit 负责应用 UI。Windows 视频预览优先验证 **FFmpeg D3D11VA + DirectComposition 外部 GPU Surface + GPUI Fast 窗口合成**。

这条路线不要求把 FFmpeg 解码纹理导入 GPUI 的内部精灵纹理系统。FFmpeg/视频输出端负责产生并同步视频表面；GPUI Fast 负责将该表面作为窗口中的一个合成层，控制位置、裁剪和与 UI 覆盖层的顺序。

Chromium 混合架构 C 仍然保留，但只有在这条原生路径经过合理实现和实测后，仍无法达到播放流畅度、Seek 响应、同步或格式兼容目标时才启用。

## 为什么优先验证 DirectComposition 外部表面

GPUI Kit 1.1.0 提供可选的 GPUI Fast 后端。EasyEdit 已在应用 crate 中增加互斥的 `gpui-pre` 与 `gpui-fast` 构建 feature：默认仍使用 `gpui-pre`；实验构建可通过 `cargo check -p easyedit-app --no-default-features --features gpui-fast` 选择 Fast。两种构建仍通过 `gpui_kit::*` facade 使用对应后端，无需应用自行维护 GPUI fork。代码会在两个 feature 同时启用或均未启用时明确报错。当前默认构建不切换后端。

GPUI Fast 0.1.24 的公开 API 包含：

- WindowComposition::create_external_gpu_surface
- PlatformSurfaceAttachment
- PlatformCompositionSurfaceContent::ExternalGpu

其契约是：外部生产者拥有平台表面和同步；GPUI 拥有它在窗口合成树中的位置。Windows Fast 后端默认使用 D3D11，并通过 DirectComposition 管理 GPUI 和外部视觉对象。

Windows 实现会从 PlatformSurfaceAttachment 取得 IDCompositionVisual，并把该视觉对象加入 GPUI 的 DirectComposition 视觉树。因此这不是把外部帧上传到 GPUI 图集，也不是把 GPU 帧读回 CPU。

参考：
- GPUI Kit 1.1.0：https://docs.rs/crate/gpui-kit/1.1.0
- GPUI Fast WindowComposition：https://docs.rs/gpui-fast/0.1.24/gpui/struct.WindowComposition.html
- PlatformSurfaceAttachment：https://docs.rs/gpui-fast/0.1.24/gpui/trait.PlatformSurfaceAttachment.html
- GPUI Fast Windows D3D11 后端：https://docs.rs/crate/gpui-fast-windows/0.1.24/features
- Windows Fast composition 源码：https://github.com/longbridge/gpui-fast/blob/main/crates/gpui_renderer_d3d11/src/fast/composition.rs

## Windows 候选数据路径

1. FFmpeg 使用 D3D11VA 解码，输出保留在 GPU 上的 D3D11 视频纹理。AVD3D11FrameDescriptor 可描述纹理对象及其数组切片索引。
2. 视频输出端使用自己的 D3D11 device，并基于同一设备创建 DirectComposition device、视觉对象和 composition swap chain。FFmpeg 解码与输出尽量共用这个设备，避免额外的跨设备解码纹理共享。
3. 将解码帧送入 D3D11 Video Processor 或 GPU shader，转换/缩放到 composition swap chain 的输出缓冲区。首个原型先以 SDR NV12 输入、BGRA 输出为目标；P010/HDR 和更复杂的色彩管理后续验证。
4. 将 swap chain 设置为外部 DirectComposition visual 的内容。
5. 实现 PlatformSurfaceAttachment，将外部 IDCompositionVisual 作为 Windows 平台句柄提供给 GPUI Fast；通过 create_external_gpu_surface 注册到 GPUI 窗口。
6. GPUI 管理视频表面的 bounds、clip 和 z-order；GPUI 基础画面在下方，视频画面在中间，GPUI 控件/覆盖层在上方。
7. 音频仍由独立音频输出链路负责。以音频时钟为播放主时钟，视频按 PTS 调度，丢弃过期帧并限制队列长度。

DirectComposition 文档允许把来自不同 DirectComposition device 的 visual 放入同一视觉树。因而视频生产者可以使用自己的 D3D11/DComp 设备创建视频 visual，再由 GPUI Fast 将该 visual 纳入窗口合成树；这避免了必须取得 GPUI 内部 D3D11 device 的前提。原型仍需在目标 Windows 环境确认设备/适配器组合、Present 行为和设备恢复。

参考：
- FFmpeg D3D11VA context：https://ffmpeg.org/doxygen/trunk/hwcontext__d3d11va_8h_source.html
- FFmpeg D3D11VA frame descriptor：https://ffmpeg.org/doxygen/trunk/structAVD3D11FrameDescriptor.html
- DirectComposition cross-device visual trees：https://learn.microsoft.com/en-us/windows/win32/directcomp/basic-concepts
- DirectComposition visual SetContent：https://learn.microsoft.com/en-us/windows/win32/api/dcomp/nf-dcomp-idcompositionvisual-setcontent
- DXGI composition swap chain：https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_2/nf-dxgi1_2-idxgifactory2-createswapchainforcomposition


## Prototype A 当前实现边界

开发分支现已加入一个仅在 `target_os = "windows"` 且 `gpui-fast` Feature 下编译的最小验证实现：

- 创建独立 D3D11 Hardware Device 与 Immediate Context。
- 在媒体 worker 内从媒体 D3D11 Device 创建 DXGI Factory、DirectComposition Device、Composition SwapChain 和 child Visual；GPUI 窗口线程使用独立 UI D3D11/DirectComposition device 创建 wrapper Visual。
- 使用 D3D11 RenderTargetView 清除静态测试颜色，再以非等待式 `Present(0)` 提交到 Composition SwapChain；该测试帧由 GPU 生成，不经过 CPU 像素缓冲区。
- Composition SwapChain 根据预览区域实际设备像素尺寸按需 ResizeBuffers，仅在宽高变化时重新分配缓冲区；不通过 CPU 读回/上传实现缩放。
- 实现 `PlatformSurfaceAttachment`，向 GPUI Fast 提供外部 `IDCompositionVisual`，并实现 bounds、parent-origin、visibility 更新。
- 通过 GPUI `canvas` 的实际布局 bounds 设置外部 Visual 的位置和尺寸；几何更新经过 `WindowCompositionSurface::platform_surface()` 返回的 managed attachment，避免只更新底层对象而导致 GPUI 合成树仍持有旧 bounds。
- 缓存最近一次应用的 bounds 与 parent-origin；当合成器重复同步相同几何信息时直接返回，避免每帧重复执行 DirectComposition `Commit()`。
- 默认 `gpui-pre` 构建不启用这段 Windows 代码，也不改变默认后端。

这一阶段只验证“外部 D3D11 Composition SwapChain → 外部 DirectComposition Visual → GPUI Fast 合成树”的接入。它尚未接入 FFmpeg，也没有证明播放时钟、解码帧同步、Seek、HDR 或长时间播放稳定性。当前测试色块在预览区域尺寸变化时重新创建匹配尺寸的交换链缓冲区，尚未实现视频比例适配、缩放策略或 HDR 色彩管理。

### DirectComposition 设备归属

DirectComposition 允许来自不同 DirectComposition Device 的 Visual 出现在同一 Visual Tree 中；这是跨设备组合的关键依据。媒体生产者应在自己的 D3D11 Device 上创建 SwapChain，并从该设备对应的 DXGI Device 创建自己的 DirectComposition Device 和 Visual。不要把“跨设备 Visual 可组合”误解为可以任意混用不同设备创建的 SwapChain、Surface 或其他设备绑定对象。每个生产者应保持自己的 D3D11 / DXGI / DirectComposition 资源归属一致。

GPUI Fast 的外部 attachment 提供 UI wrapper Visual 句柄；GPUI Fast 在窗口合成器重建时调用 attachment 的 `compositor_recreated`。当前实现只提交 wrapper 所属的 UI DirectComposition device，再由 GPUI 重新取得同一个 wrapper Visual 并插入新合成树。媒体 child Visual、SwapChain 和媒体 D3D11 device 独立于 GPUI compositor。这个处理只覆盖 GPUI compositor 重建，不覆盖媒体 worker 的 D3D11 device removal；媒体 worker 设备丢失时仍须停止旧 worker、移除旧 attachment，再重建媒体设备域与 Visual。

参考：
- Microsoft DirectComposition cross-device visual trees：https://learn.microsoft.com/en-us/windows/win32/directcomp/basic-concepts
- IDCompositionVisual::AddVisual：https://learn.microsoft.com/en-us/windows/win32/api/dcomp/nf-dcomp-idcompositionvisual-addvisual
- IDXGIFactory2::CreateSwapChainForComposition：https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_2/nf-dxgi1_2-idxgifactory2-createswapchainforcomposition

### D3D11 设备丢失与预览表面重建

UI attachment 会检查自身 D3D11/UI DirectComposition 设备的错误；媒体 worker 另通过共享的失败状态与事件通道报告媒体 D3D11/DXGI/Resize/Present 故障。任一侧故障后，host 停止重复提交布局/尺寸命令，并保留显式重建入口。worker 设备丢失状态尚未在真实驱动环境验证。

当前原型采用**显式重建**而不是在原 attachment 内替换资源：
1. 用户可通过预览区域的“重建预览表面”操作请求重新初始化。
2. 应用启动新的媒体 worker，由 worker 在自己的线程内创建 D3D11 Device、DirectComposition Device、child Visual 和 Composition SwapChain；UI 线程创建新的 wrapper Visual 并接入新的 child Visual proxy。
3. 新 surface 成功注册后，再通过 `WindowComposition::remove_surface` 移除旧 surface；若移除旧 surface 失败，则尝试移除新 surface，保留旧状态供诊断。
4. GPUI 的 composition order 同步负责将新 Visual 放入合成树。旧 attachment 随旧 surface 移除而释放。旧 attachment 即使已故障，也会在 `set_visible(false)` 时跳过失效 COM 设备操作，以便 GPUI 的 `remove_surface` 完成摘除。

这条路径避免在设备丢失后复用旧 Visual，也避免假定 GPUI 会自动检测独立外部生产者的设备移除。设备故障不会自动触发 GPUI renderer 的设备恢复；当前由用户显式请求重建。初始初始化失败也可以通过同一操作重试。

**GPUI compositor 自身重建是另一条路径。** 在锁定的 GPUI Fast 0.1.24 Windows D3D11 renderer 中，恢复流程会先调用外部 attachment 的 `compositor_recreated`，然后重新执行 composition surface ordering；ordering 会再次调用 `platform_handle()` 取得当前 Visual。EasyEdit 的 UI wrapper D3D11/DComp 设备独立于 GPUI renderer，因此该回调只提交仍然有效的 wrapper DirectComposition Device，不应触碰媒体 worker 的 device/Visual。trait 的 `set_compositor_recreated_callback` 默认不支持；它由 GPUI Windows 原生 Portal adapter 用于 native surface Visual 替换，不是 EasyEdit ExternalGpu attachment 的必需恢复接口。

当前尚未完成 Windows 真实设备移除注入、驱动重置和长时间稳定性测试；显式重建的代码路径也仍需 Windows 编译及交互验收。

参考：
- GPUI Fast 0.1.24 D3D11 composition recovery：https://github.com/longbridge/gpui-fast/blob/v0.1.24/crates/gpui_renderer_d3d11/src/fast/composition.rs
- GPUI Fast 0.1.24 composition API：https://github.com/longbridge/gpui-fast/blob/v0.1.24/crates/gpui/src/fast/composition.rs
- Microsoft D3D11 device-removed recovery：https://learn.microsoft.com/en-us/windows/uwp/gaming/handling-device-lost-scenarios
- DXGI error definitions：https://learn.microsoft.com/en-us/windows/win32/direct3ddxgi/dxgi-error

### D3D11 设备所有权与线程同步契约

当前媒体 `MediaGpuDevice`、Immediate Context 与 `ID3D11Multithread` 全部由专用 worker 创建并在该 worker 线程使用；GPUI 窗口线程另有一个只用于 wrapper Visual 的 D3D11 device，不与媒体 Immediate Context 共享。媒体 owner 使用 `PhantomData<Rc<()>>` 保持 `!Send/!Sync`，避免把设备接口误传回 UI 线程。

Microsoft 明确指出，同一个 Immediate Context 不应由多个线程并发使用；DXGI 操作（尤其 SwapChain Present/ResizeBuffers）也应与 Immediate Context 使用保持在同一线程。windows-rs 对 COM 接口的 `Send/Sync` 标记不改变这项 Direct3D 运行时约束。
参考：https://learn.microsoft.com/en-us/windows/desktop/direct3d11/overviews-direct3d-11-render-multi-thread-intro

DirectComposition 的线程规则不同：其 API 可从多个线程调用，但同一个 `IDCompositionDevice` 上并发修改与 `Commit` 不保证事务边界；一次 Commit 可能提交来自多个线程的混合批次。官方同时支持跨设备 Visual Tree，允许不同 DirectComposition device 创建的 Visual 出现在同一棵视觉树中，并由各自 device 独立 Commit。
参考：https://learn.microsoft.com/en-us/windows/win32/directcomp/architecture-and-components

Rust windows 0.62.2 对应的 `IDCompositionVisual::AddVisual` 投影使用 Rust `bool` 参数（而非 Win32 `BOOL`），调用点按该生成签名传递。

DirectComposition 双提交域现已与媒体 worker 分离：GPUI-facing attachment 在窗口线程创建独立 D3D11/UI DirectComposition device 和 wrapper Visual；媒体 worker 在线程内创建自己的 D3D11 device、media DirectComposition device、child Visual 与 Composition SwapChain。UI 通过 COM marshaling 取得 child Visual proxy 并执行跨设备 AddVisual。GPUI 的 bounds、clip、visibility 与 compositor-recreated 提交只操作 UI wrapper；SwapChain resize、测试帧绘制与 Present 只在 media worker 执行。该代码路径尚未在 Windows 目标机验证 COM marshaling、跨设备视觉树与并发呈现行为。

专用 worker 的资源归属已经在代码中落实：D3D11 device、swap chain、媒体侧 DirectComposition device 与 media Visual 由 worker 持有；GPUI/UI 侧持有独立 device 和 wrapper Visual，媒体 Visual 作为跨设备子树接入 wrapper。双方只提交各自创建的 Visual，避免 UI 布局提交与视频生产者提交争用同一 DComp batch，同时保留 GPUI 管理最终 UI 层级的能力。此实现仍待 Windows 实机验证。

仍需在 Windows 实机验证跨设备父子 Visual 组合、层级顺序、裁剪、隐藏/显示、窗口重建、设备丢失恢复及 worker 线程间 COM 接口传递/生命周期；尤其不能把 DirectComposition 的跨设备树支持误解为 D3D11 immediate context 或 DXGI SwapChain 可无条件跨线程并发调用。

媒体 worker 与 GPUI 线程处于不同 COM apartment，不能把 windows-rs 的 COM wrapper 或裸接口指针直接塞进普通 channel。当前代码通过 `CoMarshalInterThreadInterfaceInStream` 在生产者侧封送 `IDCompositionVisual`，由 GPUI STA 调用 `CoGetInterfaceAndReleaseStream` 取得本 apartment 的 Visual proxy；worker 线程以 MTA 初始化，GPUI Fast 0.1.24 窗口线程由 `OleInitialize` 初始化为 STA。windows-rs 将 `IStream` 标记为 `!Send`，因此仅对私有 `MarshaledVisual` 包装做局部 `unsafe impl Send`，并限制其构造只能来自 COM 封送 API；不对普通 `IStream` 或其他 COM wrapper 泛化标记 `Send`。

微软文档：
- https://learn.microsoft.com/en-us/windows/win32/api/combaseapi/nf-combaseapi-comarshalinterthreadinterfaceinstream
- https://learn.microsoft.com/en-us/windows/win32/api/combaseapi/nf-combaseapi-cogetinterfaceandreleasestream
- https://learn.microsoft.com/en-us/windows/desktop/com/single-threaded-apartments

当前代码已创建 worker 并执行 COM Visual 封送/解封送。Worker 的完整停止顺序在后续 FFmpeg 接入时必须扩展为：停止命令接收与解码，释放 FFmpeg decoder/hwdevice，再释放媒体 Visual/Composition device 和 D3D11 device，发送停止完成信号并 join；UI 侧在 worker 确认退出后才释放 wrapper/子 Visual 的最后引用。当前尚未验证窗口关闭时 GPUI composition 的 attachment 析构顺序。

同步边界如下：

- `MediaGpuDevice` 使用线程亲和标记，禁止将 owner 移动或共享到其他线程；它由 worker 在本线程创建并持有。worker 内通过 RAII guard 调用 `ID3D11Multithread.Enter/Leave`，包围需要保持顺序的 Immediate Context 命令组。
- 创建设备时启用 `D3D11_CREATE_DEVICE_VIDEO_SUPPORT`、`D3D11_CREATE_DEVICE_BGRA_SUPPORT` 与 `SetMultithreadProtected(TRUE)`。Runtime protection 会增加每次 Immediate Context 调用的同步开销；`Enter/Leave` 用于包围更大的有序临界区。
参考：https://learn.microsoft.com/en-us/windows/win32/api/d3d11_4/nn-d3d11_4-id3d11multithread
- FFmpeg 的 `AVD3D11VADeviceContext.lock/unlock` 默认使用 FFmpeg 自己的递归 mutex（若调用方未提供回调）。该内部 mutex 不会自动与 EasyEdit 的 D3D11 临界区合并，也不保护应用发出的命令。
- Prototype B 接入时，FFmpeg 的自定义 `lock/unlock` 回调必须进入/退出同一个 `ID3D11Multithread` 临界区；`lock_ctx` 与 COM 接口引用必须覆盖整个 FFmpeg hardware device 生命周期。FFmpeg 要求底层锁可递归；回调只保护其对 `device_context`、`video_context` 与内部 staging texture 的访问，不保护 decoder state。
参考：https://ffmpeg.org/doxygen/trunk/structAVD3D11VADeviceContext.html
- packet/frame 队列、seek generation、取消状态仍需独立同步；D3D11 临界区不替代解码器状态管理。FFmpeg 接管 COM 接口时必须交付独立引用。
- **启用 FFmpeg 异步解码前必须完成共享设备锁接入**：媒体/呈现 worker 已统一拥有 `MediaGpuDevice`、Immediate Context 与 Composition SwapChain，并在该线程执行 DXGI Present/ResizeBuffers。后续 FFmpeg D3D11VA 的自定义 lock/unlock 回调必须进入同一个 `ID3D11Multithread` 递归临界区；GPUI 线程只更新 wrapper 的布局、可见性和 DirectComposition 元数据。
- 销毁顺序为停止并 join 媒体 worker、释放 decoder 与 FFmpeg hardware device，再释放设备 owner；设备丢失后整体重建设备域。

### 外部 D3D11 Device 的创建与线程保护

FFmpeg 9.1 的 D3D11VA 实现区分“由 FFmpeg 自己创建设备”和“调用方提供设备”两条路径：

- FFmpeg 自己创建设备时，使用 `D3D11_CREATE_DEVICE_VIDEO_SUPPORT`，随后查询 `ID3D10Multithread` 并调用 `SetMultithreadProtected(TRUE)`。
- 调用方通过 `av_hwdevice_ctx_alloc(AV_HWDEVICE_TYPE_D3D11VA)` 提供已有设备时，`d3d11va_device_init` 会设置递归锁回调（如果调用方没有提供），获取 immediate context、video device 和 video context；但这条初始化路径不会替调用方打开 D3D11 runtime multithread-protection layer。

因此，EasyEdit 若把自有设备交给 FFmpeg，必须在创建设备时包含 `D3D11_CREATE_DEVICE_VIDEO_SUPPORT`，并在设备交接前查询 `ID3D11Multithread`、启用 `SetMultithreadProtected(TRUE)`。媒体层的 `MediaGpuDevice` 已接管设备创建：保留 BGRA 支持，同时启用 Video Support 与 D3D11 multithread protection。真实设备兼容性仍须在 Windows 目标机验证；若硬件驱动不支持视频设备创建，播放器后续必须提供软件解码回退，而不是把硬件解码失败当成整个应用无法启动。

开启 multithread protection 会为 immediate-context 调用增加同步开销，因此需要在解码与呈现并发压力测试中测量。当前首选方案不是再创建另一把应用级 Win32 mutex，而是在 FFmpeg 提供自定义 `lock/unlock` 回调时，让回调与应用侧 RAII guard 共同使用同一个 `ID3D11Multithread.Enter/Leave` 临界区；FFmpeg 默认内部 mutex 不会自动与应用侧临界区共享。

FFmpeg 对自定义 D3D11 Device 的引用计数也必须显式处理：D3D11VA 设备上下文销毁时会 Release 其持有的 `device`、`device_context`、`video_device` 与 `video_context`。EasyEdit 传入自己的 COM 对象前必须交付独立引用（例如对 windows-rs COM wrapper 执行 clone/AddRef，再把该引用的所有权转移给 FFmpeg），不可把仍由应用独占管理的裸指针直接交给 FFmpeg 后再让双方各自释放。

参考：
- FFmpeg 9.1 D3D11VA device initialization：https://github.com/FFmpeg/FFmpeg/blob/n9.1/libavutil/hwcontext_d3d11va.c
- FFmpeg 9.1 D3D11VA device context：https://github.com/FFmpeg/FFmpeg/blob/n9.1/libavutil/hwcontext_d3d11va.h
- Microsoft D3D11_CREATE_DEVICE_VIDEO_SUPPORT：https://learn.microsoft.com/en-us/windows/win32/api/d3d11/ne-d3d11-d3d11_create_device_flag
- Microsoft ID3D11Multithread：https://learn.microsoft.com/en-us/windows/win32/api/d3d10/nn-d3d10-id3d10multithread

### FFmpeg 9.1 自定义 D3D11VA Device 初始化流程

Prototype B 不应让 FFmpeg 再创建第二个独立 D3D11 Device；第一条集成路径应把媒体子系统已经创建并启用视频能力/多线程保护的 D3D11 Device 交给 FFmpeg。FFmpeg 9.1 的调用顺序如下：

1. 使用 `avcodec_get_hw_config(codec, index)` 遍历解码器硬件配置，选择同时声明 `AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX` 与 `AV_HWDEVICE_TYPE_D3D11VA` 的配置，并记录其硬件像素格式（通常为 `AV_PIX_FMT_D3D11`）。
2. 调用 `av_hwdevice_ctx_alloc(AV_HWDEVICE_TYPE_D3D11VA)`，从返回的 `AVBufferRef.data` 取得 `AVHWDeviceContext`，再取得其 `hwctx` 并转换为 `AVD3D11VADeviceContext`。
3. 将应用持有的 `ID3D11Device`（可同时显式提供 immediate context）以独立 COM 引用写入 D3D11VA context。FFmpeg 的销毁路径会 Release 这些接口，因此每个写入字段都必须交付独立引用；不能只复制裸指针。
4. 在填充完所有必需字段后调用 `av_hwdevice_ctx_init`。初始化完成后不再修改 `AVD3D11VADeviceContext`。
5. 将硬件设备引用通过 `av_buffer_ref` 赋给 `AVCodecContext.hw_device_ctx`，并设置 `get_format` 回调，从解码器提供的候选格式中选择 D3D11 硬件格式。
6. 打开解码器并正常执行 send/receive。若硬件配置不存在、设备初始化失败或驱动不支持所需 profile，选择软件像素格式回退；不要把硬件解码不可用视为媒体文件不可导入。

SDL 的 FFmpeg 集成测试也采用 `av_hwdevice_ctx_alloc` + 赋值 D3D11 device/context + 显式 `AddRef` + `av_hwdevice_ctx_init` 的方式，验证了“将既有 D3D11 Device 交给 FFmpeg”的公开 API 路径，不需要额外的 C++ bridge。

**帧读取规则：**普通 D3D11VA 解码帧的纹理位于 `AVFrame.data[0]`，array slice index 位于 `AVFrame.data[1]`。不要把 `AVFrame.buf[0]->data` 强制转换为 `AVD3D11FrameDescriptor`：该 descriptor 主要服务于自定义 frame pool，FFmpeg 文档明确说明普通 AVFrame 的 AVBufferRef 不保证指向此结构。必须保留 AVFrame 引用以维持纹理引用计数。

FFmpeg 默认 D3D11VA frames pool 在有固定初始池大小时使用 array texture；硬件解码需要单个 array texture。初期应使用 FFmpeg 管理的默认 frames pool，避免自行分配 decoder output texture pool。后续若需要 shader 直接读取 NV12/P010，再显式评估 `AVD3D11VADeviceContext.BindFlags` 中的 shader-resource 标志；第一版优先走 D3D11 Video Processor，减少对特殊纹理绑定组合的依赖。

参考：
- FFmpeg 9.1 官方硬件解码示例：https://ffmpeg.org/doxygen/9.1/hw_decode_8c-example.html
- FFmpeg D3D11VA context：https://github.com/FFmpeg/FFmpeg/blob/n9.1/libavutil/hwcontext_d3d11va.h
- SDL FFmpeg 硬件解码测试（传递既有 D3D11 Device）：https://github.com/libsdl-org/SDL/blob/main/test/testffmpeg.c
- AVHWDeviceContext 初始化契约：https://ffmpeg.org/doxygen/trunk/structAVHWDeviceContext.html

### FFmpeg D3D11VA 帧引用与 GPU 完成同步

`AVD3D11FrameDescriptor` 描述的是 `ID3D11Texture2D*` 与纹理数组切片索引；不能只保存裸纹理指针并立即释放原始 `AVFrame`。帧引用必须持续有效，直到视频处理器/shader 已经不再读取该解码表面。

Prototype B 应使用有界 in-flight frame slots：每个 slot 持有对应的 AVFrame 引用、纹理/array slice 元数据和 GPU 完成标记。只有在 D3D11 query/fence 确认消费命令完成后，才归还该帧引用。Seek 或切换素材时增加 generation，旧 generation 的待呈现帧必须被丢弃；但已提交到 GPU 的帧仍须等完成同步后才能释放。

这套生命周期约束同时避免解码池被过早复用和帧队列无界增长。单纯限制 Rust channel 长度并不足够，因为已经从队列取出、但仍在 GPU 执行的帧也占用解码资源。

参考：
- FFmpeg D3D11VA frame descriptor：https://ffmpeg.org/doxygen/trunk/hwcontext__d3d11va_8h_source.html


**线程保护的边界：**`ID3D11Multithread` 的 QueryInterface 目标是 Immediate Device Context，而不是 Device。`SetMultithreadProtected(true)` 让 D3D11 runtime 对单次 immediate-context 调用实施线程保护，并增加每次调用的开销；它并不会自动让 FFmpeg 的内部互斥锁与应用自己的多调用 GPU 操作序列成为同一把锁。因此，在真正启用 FFmpeg 解码前，Prototype B 仍须实现并验证共同的递归同步边界：FFmpeg 的 `AVD3D11VADeviceContext.lock/unlock` 回调与应用提交依赖共享 context 状态的命令序列必须协调。仅依赖 FFmpeg 默认内部 mutex 或仅开启 D3D11 runtime multithread layer，都不足以证明跨组件操作序列安全。

**首选共享锁实现：**从同一个 Immediate Context 查询并持有 `ID3D11Multithread` COM 引用。应用在提交一组需要保持顺序的 immediate-context 命令前调用 `Enter()`，完成后调用 `Leave()`（Rust 侧用 RAII guard 保证异常/提前返回时释放）；FFmpeg 的 `AVD3D11VADeviceContext.lock/unlock` 回调也对该接口调用 `Enter()/Leave()`。这样两侧使用 D3D11 runtime 同一个递归临界区，而不是分别创建两把互不知情的 mutex。FFmpeg 初始化完成前必须确保回调上下文和 `ID3D11Multithread` 引用的生命周期覆盖整个 `AVHWDeviceContext` 生命周期；销毁顺序必须先释放 FFmpeg 硬件设备/解码器，再释放应用持有的同步接口与 D3D11 Device。`SetMultithreadProtected(true)` 仍保留为 runtime 对单次 context API 调用的保护，但它不能代替上述跨多调用序列的显式 `Enter()/Leave()`。

参考：
- Microsoft ID3D11Multithread：通过 Immediate Device Context 查询，且多线程保护会增加每次 context 调用开销：https://learn.microsoft.com/en-us/windows/win32/api/d3d11_4/nn-d3d11_4-id3d11multithread
- FFmpeg AVD3D11VADeviceContext：lock/unlock 回调保护 FFmpeg 对 device_context/video_context 的访问，但不保护解码器状态：https://ffmpeg.org/doxygen/trunk/structAVD3D11VADeviceContext.html


**当前 D3D11 同步边界：**MediaGpuDevice 在媒体 worker 内创建 D3D11 Device/Immediate Context/ID3D11Multithread，并以线程亲和标记禁止将 owner 移出 worker。worker 内的静态帧绘制通过 RAII guard 包围 Immediate Context 命令组。`ffmpeg-native` feature 已加入 `FfmpegD3d11Device`：它为 FFmpeg 建立 AVHWDeviceContext、转移 D3D11 Device/Immediate Context 的独立 COM 引用，并把 lock/unlock callbacks 接到同一个 `ID3D11Multithread.Enter/Leave` 临界区。该模块已通过 Windows CI 编译检查，但真实硬件设备初始化、并发锁行为和解码期间的资源生命周期尚未在目标设备上运行验证。

## Rust FFmpeg 绑定策略

Prototype B 需要直接访问 FFmpeg D3D11VA 硬件帧、设备上下文和 AVFrame 引用。普通高层解码封装不能替代对这些底层结构及生命周期的明确控制。

FFmpeg 9.1 于 2026-11-20 发布；`ffmpeg-sys-next 9.1.1` 与该 FFmpeg 9.1 系列对齐。该 crate 的构建脚本支持通过 `FFMPEG_DIR` 指向预编译 SDK（要求包含 `include/` 和架构对应的 `lib/`），也支持 MSVC 下通过 vcpkg 查找 FFmpeg；未设置预编译 SDK 时，才走 pkg-config 或启用 `build` feature 从源码构建。Windows CI 应优先采用固定版本的共享 SDK + import libraries，避免在每次 Rust 构建时重新编译 FFmpeg。

绑定 crate 默认启用较多 FFmpeg 组件；EasyEdit 初期只需要 demux/decode 时，应关闭默认 features 并明确选择 `avcodec`、`avformat`，后续音频输出确实需要时再增加 `swresample`。D3D11VA 是 FFmpeg 构建配置能力，不是 `ffmpeg-sys-next` 的一个运行时 Rust feature；若使用预编译 FFmpeg SDK，必须核对该 SDK 自身确实启用了 D3D11VA。

`ffmpeg-sys-next` crate 元数据声明的许可证为 WTFPL；FFmpeg 本身另有 LGPL/GPL 及外部编解码器依赖的许可证义务。项目应把 binding crate 与 FFmpeg 二进制/动态库分别列入第三方许可证清单，不应把 crate 的许可证误认为 FFmpeg 的许可证。

目前评估结果：

| 候选 | 优点 | 限制 | 当前判断 |
|---|---|---|---|
| `ffmpeg-sys-next` | 9.1.1 对齐 FFmpeg 9.1；低层 FFI；可直接访问 libav* 与 D3D11VA 结构 | 需要匹配 FFmpeg 开发头文件/库；构建依赖 bindgen/Clang；crate 元数据许可证为 WTFPL；需在 EasyEdit 内封装 unsafe 边界 | **当前首选候选** |
| `ffmpeg-next` | 高层 Rust API，适合常规 demux/decode 操作 | 上游明确标注 maintenance mode；文档当前仍描述主要兼容到 FFmpeg 8.0，不能仅凭 crate 9.1.0 版本号推断其高层 API 已完整适配 FFmpeg 9.1 | 不作为硬件帧互操作的唯一接口 |
| `ffmpeg-the-third` | 继续维护高层 wrapper，README 声明支持 FFmpeg 5.1–9.0 | 当前兼容范围未覆盖 FFmpeg 9.1；底层 D3D11VA 仍需 sys 接口 | 可作为后续高层 API 对照，不作为首选 |
| `nxtmpeg` | MIT；低层 FFI；声明支持 D3D11VA、FFmpeg 6/7/8 | 0.1.1；文档覆盖率约 1.76%；目前没有 FFmpeg 9.x 支持证据，成熟度仍需验证 | 暂不采用 |

**暂定工程方向：**优先以 `ffmpeg-sys-next` 作为底层 FFI 候选，在 `easyedit-media` 内建立窄而明确的安全封装；不把 FFmpeg 原始指针传播到 app/UI crate。先锁定一个可复现的 FFmpeg SDK 版本，完成 Windows MSVC 构建、D3D11VA 解码和 AVFrame 生命周期验证，再决定是否需要高层 wrapper 辅助 demux/decoder 状态管理。

该决定已转化为可选 Cargo feature：`easyedit-media` 增加 `ffmpeg-native`，依赖固定为 `ffmpeg-sys-next = 9.1.1`，默认不启用；app crate 通过同名 feature 显式向 media crate 传递该能力；Windows 私有模块 `windows_ffmpeg.rs` 实现最小化 D3D11VA ABI 定义、x64 结构大小/偏移断言和 `FfmpegD3d11Device` 生命周期封装。`windows_decoder.rs` 已实现本地文件 demux、视频流选择、软件/硬件解码配置、Packet/Frame send-receive 与 EOF drain；硬件路径从 AVFrame 提取 D3D11 texture/array slice，并以克隆 AVFrame 保持底层纹理引用。Windows CI 分别检查 GPUI Fast app 后端与 media 的 `ffmpeg-native` feature，再单独运行软件解码样本测试。尝试将 GPUI Fast 与 FFmpeg feature 合并为单次 app 检查时，Windows Rust 编译进程出现 stack overflow，因此保留隔离检查；这不改变 app 层 feature 的显式传递设计。`MediaWorker` 仅在启用该 feature 时尝试初始化 FFmpeg D3D11VA 设备；初始化不可用时记录诊断并保留预览 worker 的软件回退路径。

Windows CI 使用固定 SHA-256 的 Gyan FFmpeg 9.1 full shared SDK，仅用于编译检查，并先验证其 `-hwaccels` 输出包含 D3D11VA。该 CI SDK 属于 GPL full shared 构建，**不代表最终产品选择 GPL，也不会作为当前应用发行包的一部分**。最终便携发行必须另行确定兼容的 FFmpeg 构建与许可证方案，并将对应运行时 DLL、许可证和第三方声明放入应用 `bin/` / docs。

接入前仍必须确认：
- FFmpeg 头文件、导入库和运行时 DLL 的版本完全匹配；不能只把某个 ffmpeg.exe 与另一版本的开发库混用。
- Windows CI 能稳定获得 FFmpeg SDK 和 bindgen 所需 Clang/libclang；构建环境变量只影响构建期，运行时 DLL 仍随 EasyEdit 的 `bin/` 目录分发。
- FFmpeg 构建配置、LGPL/GPL 选项、外部 codec 依赖及许可证文本进入发布清单。
- FFmpeg 升级按明确版本锁定与回归进行，不使用不受控的“系统中任意 FFmpeg”。

参考：
- ffmpeg-sys-next 9.1.1：https://docs.rs/crate/ffmpeg-sys-next/latest
- ffmpeg-next 9.1.0 的维护状态与兼容说明：https://docs.rs/crate/ffmpeg-next/latest
- ffmpeg-the-third 支持范围：https://github.com/shssoichiro/ffmpeg-the-third
- nxtmpeg 0.1.1 的 FFI/硬件加速范围：https://docs.rs/crate/nxtmpeg/latest

## 不采用动态纹理作为 Windows 硬件解码主路径的原因

GPUI Fast 的 DynamicTexture 能避免每帧重建图集纹理，但 Windows D3D11 动态纹理实现当前接收 BGRA8 CPU 像素并上传到 D3D11 texture。GPUI Fast 的 WGPU GPU-written texture 路径不能直接等同于 Windows 默认 D3D11 renderer 的能力。

因此：
- 动态纹理可保留为 CPU 解码/软件解码兼容路径或诊断回退。
- 不把它当作 D3D11VA 硬件帧零 CPU 读回的主路径。
- 不因为 gpui_interop 的实验性 bite-gpui 依赖而提前切换 GPUI Kit 运行时。

注意：DirectComposition 方案目标是避免 GPU→CPU→GPU 往返，不应未经测量称为严格零拷贝。NV12/P010 到显示格式的 GPU 转换、缓冲区复制和合成仍可能发生。

## 关键风险与生命周期要求

- **解码帧生命周期**：AVFrame 持有的 D3D11 纹理/数组切片不能在 GPU 视频处理命令尚未消费时提前归还解码池。需要有界帧环、D3D11 query/fence 或等价完成同步。
- **Present 与 GPUI 合成节奏**：外部 swap chain 和 GPUI UI 可能独立提交。必须测试画面更新与 UI overlay 的帧同步、撕裂、延迟和掉帧。
- **Seek**：Seek 时取消旧解码任务、清空过期帧、快速解码到目标时间戳附近，并只呈现最新有效帧。
- **设备丢失**：视频设备和 GPUI compositor 可能分别重建；外部 surface 必须能重新绑定视觉对象、swap chain 和回调。
- **尺寸与裁剪**：窗口缩放、DPI 变化、预览区滚动、圆角/裁剪和隐藏/显示都必须正确。
- **色彩**：先验证 SDR NV12；P010、HDR、BT.2020、色彩范围和色彩空间元数据需要单独设计。
- **多轨预览**：DirectComposition 外部 surface 只是最终视频画面入口。多轨混合、转场、滤镜和字幕仍由媒体/GPU 合成管线负责，不能把这些工作误认为 GPUI 会自动完成。

## 原型验收顺序

### Prototype A：GPUI Fast 外部表面基础验证
- 仅在实验构建中启用 gpui-fast feature，不立即改变默认依赖选择。
- 建立外部 DirectComposition visual 和 composition swap chain。
- 显示测试色条/测试图，验证 GPUI 基础层、视频层、UI overlay 的顺序。
- 验证移动、缩放、裁剪、隐藏/显示和窗口 resize。

### Prototype B：FFmpeg D3D11VA 接入
- 固定 FFmpeg 9.1 SDK 与 `ffmpeg-sys-next = 9.1.1`；Windows MSVC 构建通过固定的 `FFMPEG_DIR` SDK 路径完成，不在普通开发构建中隐式下载或编译 FFmpeg。
- 将应用的媒体 D3D11 Device 以独立 COM 引用交给 FFmpeg；自建设备必须启用 Video Support 与 D3D11 multithread protection。
- [x] 创建 `AVHWDeviceContext` 的 Rust 互操作封装；实现视频流/decoder 选择、D3D11VA hardware config 检查、`hw_device_ctx` 引用和 `get_format` 选择；Windows CI 编译通过。
- [x] 实现软件 demux/decode 与 Packet/Frame send-receive/EOF drain；CI 生成 MPEG-4 样本并通过软件解码测试。
- [ ] 在真实 Windows GPU 上验证 D3D11VA NV12 解码、AVFrame texture/array-slice 引用和硬件设备回退。
- 只从普通解码帧的 `AVFrame.data[0]` / `data[1]` 读取 texture 与 array slice；不能假定 `AVFrame.buf[0]->data` 一定是 `AVD3D11FrameDescriptor`，该 descriptor 主要用于自定义 frame pool。
- 将 D3D11VA 帧交给 D3D11 Video Processor 或 shader；输出到 composition swap chain。
- 记录是否发生 CPU readback、GPU copy、Present 等待和帧队列积压。


### Prototype C：播放器行为
- 连续播放、暂停、逐帧、反复 Seek、快速拖动播放头。
- 音频时钟同步、过期帧丢弃、长时间运行和设备重建。
- 对比 LosslessCut 的连续 Seek 手感和播放稳定性。

只有 Prototype A/B/C 在合理优化后仍无法达到产品目标，才评估 Chromium 原生播放 + FFmpeg 兼容播放的混合架构 C。

## 当前尚未完成

当前仓库已将 D3D11 Device/Immediate Context/Multithread 接口的所有权移入 `easyedit-media::MediaGpuDevice`，并新增专用 `MediaWorker`：worker 在线程内创建媒体 D3D11 Device、DXGI Composition SwapChain 和 media-side DirectComposition Visual；GPUI 线程通过 COM 封送流接收 Visual proxy，另用独立 D3D11 Device 创建 UI wrapper Visual。GPUI 布局变化通过有类型的 Resize 命令交给 worker，DXGI ResizeBuffers/Present 不再由 UI Surface 执行。GPUI Pre/Fast、workspace 和 `ffmpeg-native` 编译检查及自动化测试均已通过 Windows CI；仍未完成目标机器上的桌面运行、COM marshaling、跨设备 Visual parenting、窗口关闭/重建顺序验收。当前画面仍是 GPU 静态测试帧；媒体私有模块已有 demux/decoder API 和软件解码 CI 测试，硬件解码配置与 D3D11 帧元数据提取代码也已编译，但它们尚未接入 MediaWorker 的播放命令、帧队列和视频处理器。仍无真实 D3D11VA 设备运行验证、视频画面输出、音频和完整播放器。下一道门槛是目标设备运行验证，然后实现 FFmpeg 解码器与有界帧生命周期。


## Windows 媒体 Worker：第一阶段实现

开发分支新增 easyedit-media::MediaWorker，把 Windows D3D11/DirectComposition 资源创建、使用和释放放进专用线程。此阶段仍只绘制 GPU 静态测试帧，不接入 FFmpeg 解码器。

### 线程与接口边界

- Worker 使用 CoInitializeEx(COINIT_MULTITHREADED) 初始化 MTA；线程退出时通过 RAII 调用 CoUninitialize。
- Worker 在本线程创建 MediaGpuDevice、DXGI composition swap chain、media-side IDCompositionDevice 与 child IDCompositionVisual。
- Worker 通过 CoMarshalInterThreadInterfaceInStream(IDCompositionVisual::IID, ...) 封送 child Visual。
- MarshaledVisual 是唯一允许跨线程传递的 COM 相关包装。windows-rs 0.62.2 将 IStream 标记为 !Send；Rust 侧只对这一种由 COM inter-thread marshaling API 创建的 stream 使用局部 unsafe impl Send。接收端必须在 GPUI 已初始化的 STA 中调用 MarshaledVisual::unmarshal()，由 CoGetInterfaceAndReleaseStream 消费 stream 并取得 Visual proxy。不得将此做法推广到 ID3D11Device、IDXGISwapChain、IDCompositionVisual 或其他普通 COM wrapper。
- GPUI Fast 0.1.24 的 WindowsPlatform::new 通过 OleInitialize 初始化窗口 STA；媒体 worker 独立使用 MTA。不要在 GPUI UI 线程再次强制切换 COM apartment。
- Worker 命令目前限定为合并后的 ResizePending 与 Shutdown；UI 侧将最新尺寸写入单槽 pending state，同一时刻最多排队一个 resize 通知，避免窗口连续缩放时形成无界命令积压。事件为 Ready(marshaled visual)、Failed、Stopped。worker 失败原因通过共享只读状态暴露给 Surface host，避免设备失效后重复提交 resize。没有把 decoder、seek、frame queue 等尚未实现的状态提前塞进协议。
- MediaWorker 的 Drop 会发送 Shutdown 并 join；worker 先释放 child Visual、SwapChain、DirectComposition device、D3D11 owner，再退出 COM apartment 并报告停止。UI 侧必须在 worker 停止后释放其持有的 child Visual proxy / wrapper visual 最后引用。

### 当前集成边界

该 worker 已接入 GPUI Fast 预览 Surface：窗口线程创建独立 UI wrapper Visual，接收并解封送 media child Visual；布局尺寸变化通过 Resize 命令发送到 worker。worker 的启动、失败事件、显式重建和 join-on-drop 已接入应用状态。当前 worker 只负责静态测试帧与 surface 生命周期，不包含 FFmpeg、视频处理器、音频、播放时钟或解码队列。Windows 编译与真实设备运行仍待验证；窗口关闭时 GPUI composition 与 view 的最终析构顺序仍需实机确认，不能仅凭 Rust 字段顺序推断平台 attachment 已先从窗口树摘除。


### FFmpeg Rust 绑定的 D3D11VA 头文件覆盖审计（2026-12-30）

已对比三个 Rust 绑定候选的实际源码，而不只依据 crate 描述中的“支持 D3D11VA”：

| 候选 | 当前 FFmpeg 范围 | D3D11VA 情况 | 结论 |
|---|---|---|---|
| `ffmpeg-sys-next 9.1.1` | 对齐 FFmpeg 9.1 | 具有底层 `AVHWDeviceContext`、`AVBufferRef`、`AVFrame` 等通用绑定；其 bindgen 输入列表没有直接包含 `libavutil/hwcontext_d3d11va.h` 或 `libavcodec/d3d11va.h` | **保留为首选底层绑定**；D3D11VA 专用结构需在 EasyEdit 内增加窄范围 Rust FFI 定义/绑定 |
| `nxtmpeg 0.1.1` | FFmpeg 6、7、8 | 声明有 `d3d11va` feature，但未提供 FFmpeg 9.x 支持证据 | 不采用，版本范围不匹配 |
| `ffmpeg-the-third 6.0.0+ffmpeg-9.0` | README 声明 FFmpeg 5.1–9.0 | 其配套 sys crate 的 bindgen 输入同样未包含 D3D11VA 专用头文件；不能仅凭“FFmpeg 9.0 compatible”推断已经暴露 D3D11VA Rust 类型 | 不作为 FFmpeg 9.1 主绑定 |

源码审计发现：

- `ffmpeg-sys-next 9.1.1` 的 `build.rs` 有 `build-lib-d3d11va`，但它是**从源码构建 FFmpeg 时启用 FFmpeg D3D11VA 编译能力**的构建选项，不等于生成了 D3D11VA 结构体的 Rust 绑定。
- 该 crate 的 bindgen 输入包含通用 `libavutil/hwcontext.h`、`libavcodec/avcodec.h` 等头文件，但没有把 `hwcontext_d3d11va.h` / `d3d11va.h` 加入绑定输入。
- FFmpeg 9.1 的 `AVD3D11VADeviceContext` 布局包含四个 D3D11 COM 接口指针、递归锁回调与 lock context、`BindFlags` 和 `MiscFlags`。结构布局必须以锁定的 FFmpeg 9.1 SDK 头文件为准。
- 普通 D3D11VA 解码帧从 `AVFrame.data[0]` 和 `AVFrame.data[1]` 取得 texture 与 array slice；不能把普通帧的 `AVBufferRef.data` 当成 `AVD3D11FrameDescriptor`。
- FFmpeg 设备上下文销毁时会释放其持有的 COM 接口。EasyEdit 必须为交接给 FFmpeg 的每个 COM 接口提供独立 AddRef 引用，并明确转移该引用的所有权。
- FFmpeg 的 D3D11VA `lock/unlock` 回调需要递归锁。EasyEdit 应让它们与应用侧 Immediate Context 操作共用同一个 `ID3D11Multithread.Enter/Leave` 临界区；该锁只解决 D3D11 context 访问，不替代解码状态、帧队列或 GPU 完成同步。

**实现选择：**继续使用 `ffmpeg-sys-next = 9.1.1` 访问通用 FFmpeg API；在 `easyedit-media` 的 Windows 私有模块中，对 FFmpeg 9.1 头文件未被该 crate 暴露的 D3D11VA 结构做最小化、版本锁定的 `#[repr(C)]` Rust FFI 定义。该模块只允许在固定 FFmpeg 9.1 SDK 下构建，并加入结构大小/字段偏移验证；不引入 C++ bridge，也不把原始 FFmpeg 指针暴露到 app/UI crate。若后续升级 FFmpeg 主/次版本，必须重新审计结构布局与绑定生成范围。

这项审计已落实为可选 Cargo 依赖、固定 SDK 的 Windows CI 配置、`FfmpegD3d11Device` 设备上下文封装和 `FfmpegVideoDecoder` demux/decode 模块；CI 已通过该 feature 编译检查和软件解码样本测试。真实 D3D11VA device init、硬件解码输出帧、AVFrame texture/slice 的 GPU 消费与完成同步、视频处理器输出仍待目标设备验证和实现。

审计来源：
- FFmpeg 9.1 D3D11VA header： https://github.com/FFmpeg/FFmpeg/blob/release/9.1/libavutil/hwcontext_d3d11va.h
- FFmpeg 9.1 generic hardware context API： https://github.com/FFmpeg/FFmpeg/blob/release/9.1/libavutil/hwcontext.h
- `ffmpeg-sys-next 9.1.1` crate metadata/source： https://docs.rs/crate/ffmpeg-sys-next/9.1.1
- `ffmpeg-sys-next` binding generator source： https://github.com/zmwangx/rust-ffmpeg-sys/blob/master/build.rs
- `nxtmpeg 0.1.1` supported FFmpeg versions/features： https://docs.rs/crate/nxtmpeg/0.1.1
- `ffmpeg-the-third` supported versions/source： https://github.com/shssoichiro/ffmpeg-the-third


## D3D11 Video Processor 与解码帧生命周期

Prototype B 的硬件帧不能只把 `AVFrame.data[0]` 转成 `ID3D11Texture2D` 后立即释放 AVFrame。FFmpeg 的 D3D11VA frame pool 通过 AVFrame/AVBufferRef 管理解码纹理引用；释放最后一个引用后，该解码 surface 可能重新进入解码器的 surface pool。GPU 上尚未完成的 Video Processor 命令若仍在读取该 surface，就会形成复用竞争。

首个硬件呈现路径采用以下资源链：

1. 从 `AVFrame.data[0]` 取得 D3D11 texture，从 `AVFrame.data[1]` 取得 texture array slice。每个输入帧保留独立的克隆 AVFrame。
2. 使用媒体设备的 `ID3D11VideoDevice::CreateVideoProcessorInputView` 创建输入视图；输入描述指定 `D3D11_VPIV_DIMENSION_TEXTURE2D` 与对应 ArraySlice。
3. 使用输入/输出尺寸、帧率和 progressive/interlaced 属性创建 `D3D11_VIDEO_PROCESSOR_CONTENT_DESC`、Video Processor Enumerator 与 Processor。首版先支持 progressive SDR NV12，随后扩展 P010/HDR 与隔行素材。
4. 从 Composition SwapChain back buffer 创建并缓存 `ID3D11VideoProcessorOutputView`。每帧设置 source/destination rect，调用 `ID3D11VideoContext::VideoProcessorBlt` 将输入帧转换/缩放到 BGRA 输出缓冲区，再 Present。
5. 在每次 VideoProcessorBlt 后，于同一 Immediate Context 上 End 一个 `D3D11_QUERY_EVENT`。将 `(AVFrame clone, event query)` 放入有界 in-flight 队列；只有 `GetData` 返回 `S_OK` 且事件结果为 TRUE，才释放该 AVFrame。返回 `S_FALSE` 时继续保留引用，不能提前归还解码 surface。
6. 以小容量上限约束 in-flight 队列。队列满时应优先等待/回收最早已完成的 GPU 工作，并按播放代次丢弃过期的待呈现帧；不能通过无限保留 AVFrame 来掩盖 GPU 消费速度不足。
7. ResizeBuffers 前先停止向旧 back buffer 提交 VP 工作，并释放引用旧 back buffer 的 output view；完成 ResizeBuffers 后重新获取 back buffer 并创建新的 output view。输入 AVFrame 的生命周期与 swapchain output view 生命周期分别管理。

`D3D11_QUERY_EVENT` 用于确认 GPU 是否已完成此前提交的命令；`GetData` 返回 `S_FALSE` 表示数据尚未就绪。轮询必须非阻塞并与 worker 命令处理协作，不能在 UI 线程忙等 GPU。正常关闭时停止解码/提交，等待有限数量的 in-flight 工作完成后释放帧引用和查询对象；设备丢失时进入设备域整体销毁与重建流程。

这条路径不会把 FFmpeg 解码帧读回 CPU。Video Processor 完成 NV12/P010 到输出格式的 GPU 处理；Present 使用同一媒体 D3D11/DXGI 设备域。它仍需在目标 Windows GPU 上验证驱动格式支持、视频处理器能力、设备移除行为和实际吞吐，不能仅凭 API 可用就宣称零拷贝或硬件播放已完成。

参考：
- Microsoft `CreateVideoProcessorInputView`：https://learn.microsoft.com/en-us/windows/win32/api/d3d11/nf-d3d11-id3d11videodevice-createvideoprocessorinputview
- Microsoft `VideoProcessorBlt`：https://learn.microsoft.com/en-us/windows/desktop/api/d3d11/nf-d3d11-id3d11videocontext-videoprocessorblt
- Microsoft `D3D11_VIDEO_PROCESSOR_CONTENT_DESC`：https://learn.microsoft.com/en-us/windows/win32/api/d3d11/ns-d3d11-d3d11_video_processor_content_desc
- Microsoft `D3D11_QUERY_EVENT`：https://learn.microsoft.com/en-us/windows/win32/api/d3d11/ne-d3d11-d3d11_query
- Microsoft `ID3D11DeviceContext::GetData`：https://learn.microsoft.com/en-us/windows/desktop/api/D3D11/nf-d3d11-id3d11devicecontext-getdata
- FFmpeg `AVD3D11FrameDescriptor` ownership/texture fields：https://ffmpeg.org/doxygen/trunk/structAVD3D11FrameDescriptor.html
