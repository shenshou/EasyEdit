# EasyEdit

一款面向 Windows 优先、严格便携的桌面视频剪辑软件。

> 当前处于工程初始化阶段。功能路线与技术边界以 `docs/` 中的设计文档为准。

## 技术路线

- **Rust**：项目模型、Playlist、多轨时间线、编辑命令、任务调度与导出规划。
- **GPUI + GPUI Kit**：GPU 加速桌面 UI 与通用组件。
- **FFmpeg / FFprobe**：媒体探测、解码、编码、封装与剪辑执行。
- **严格便携**：应用自身配置、日志、临时文件和可选缓存保存在应用目录。

## 当前状态

第一阶段正在建立 Workspace、领域模型、便携路径策略和 FFprobe 命令行边界。尚未实现完整播放、时间线编辑或导出功能。

## 开发要求

- Rust stable（GPUI Kit 当前版本要求 Rust 1.100+）。
- Windows：Visual Studio 2022 Build Tools（Desktop development with C++）、Windows SDK、CMake。
- 使用 MSVC Rust 工具链。

## 构建

```powershell
cargo check --workspace --all-targets
cargo test --workspace
cargo run -p easyedit-app
```

GPUI Kit 官方安装说明：https://gpui-kit.com/docs/installation/
