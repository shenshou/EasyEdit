# 开发路线与验收门槛

## Phase 0 — 工程底座

- [x] Rust Workspace 与基础 crate 边界
- [x] GPUI Kit 最小窗口入口
- [x] 项目领域模型初稿
- [x] 严格便携路径模块初稿
- [x] FFprobe 子进程接口初稿
- [x] Windows CI 首次构建成功
- [ ] 在目标 Windows 机器上实际启动窗口

## Phase 1 — 媒体导入与探测

- [x] 媒体资产扩展元数据模型（文件大小、容器、码率、流信息）
- [x] FFprobe 探测视频、音频、字幕等流
- [x] 视频/音频/静态图片类型识别
- [x] 时长和帧率安全解析
- [x] 规范化绝对路径与项目内重复素材检测
- [x] 媒体导入 UI、原生多文件选择与素材库呈现（首版列表限制显示前 20 项）
- [x] 探测超时、取消与异步任务状态（30 秒默认超时，可通过取消令牌提前终止）
- [ ] 常见媒体样本的 Windows 集成测试与真实 FFprobe 二进制验证
- 验收：导入常见 MP4/MKV/MOV/WebM，并正确显示编码、分辨率、帧率、时长和音轨信息。代码路径已实现；仍需在 Windows CI 和带真实 FFprobe/媒体样本的环境完成验证。

## Phase 2 — 播放与预览技术验证

- [ ] Prototype A：验证 GPUI Fast ExternalGpu + Windows DirectComposition 外部 GPU 表面（Windows CI 的 GPUI Pre/Fast 编译与测试已通过；仍待目标 Windows 设备运行、跨设备 Visual/COM 生命周期与窗口关闭验收）
- [x] 锁定 FFmpeg 9.1 / `ffmpeg-sys-next` 9.1.1 为首选组合；`ffmpeg-native` 可选 feature、固定 FFMPEG_DIR SDK、bindgen/Clang 构建检查已加入 Windows CI 并通过。CI 使用 GPL full shared SDK 仅作编译验证，不代表最终发行许可证选择
- [x] Prototype B 基础设施：增加 FFmpeg 9.1 D3D11VA 私有 `#[repr(C)]` ABI、x64 布局断言、`FfmpegD3d11Device`，将现有 D3D11 Device/Immediate Context 的独立 COM 引用交给 FFmpeg，并用共享 `ID3D11Multithread` lock/unlock 回调；Windows CI 编译检查通过（真实硬件运行未验证）
- [x] Prototype B demux/decode 第一版：本地文件输入、视频流/decoder 选择、软件/硬件配置、Packet/Frame send-receive 与 EOF drain；app 的 `ffmpeg-native` feature 可显式传递给 media；Windows CI 生成 MPEG-4 样本并通过软件解码测试
- [ ] Prototype B 硬件验证：在真实 Windows GPU 上验证 D3D11VA NV12 解码、AVFrame texture/array-slice 引用及 GPU 完成同步
- [ ] FFmpeg 解码线程与有界帧队列
- [ ] 时间戳驱动播放、Seek 和音视频同步
- [ ] 暂停、逐帧、快速拖动播放头和资源释放
- [ ] CPU/GPU 资源往返、Present 节奏和长时间稳定性测试
- 验收：长视频连续播放、反复 Seek、切换素材不发生无界内存增长；连续拖动 Seek 达到接近 LosslessCut 的响应。若 GPUI Fast DirectComposition 路线实测无法满足目标，再评估 Chromium 混合后备架构。详细设计见 VIDEO-PLAYBACK-ARCHITECTURE.md。

## Phase 3 — Playlist 快速剪辑

- 多素材排序与区间选择
- Copy / Smart Cut / Encode 导出规划
- 兼容性检测、任务取消、进度和日志
- 验收：兼容素材快速拼接；不兼容素材统一转码；单源多个区间输出为单个文件

## Phase 4 — 多轨时间线

- 多视频轨和音频轨
- 片段拖动、裁剪、分割、复制、删除、吸附
- 多选、撤销/重做、帧级定位和缩放
- 视频合成、音频混音和同步
- 验收：长时间线操作稳定，编辑结果与导出一致

## Phase 5 — 便携、缓存和发布

- 三级缓存设置与容量管理
- 项目保存/恢复与 schema migration
- 便携目录权限检查、日志和崩溃诊断
- FFmpeg 运行文件打包与许可证清单
- Windows 发布包、覆盖更新与回归测试
