#[cfg(all(feature = "gpui-pre", feature = "gpui-fast"))]
compile_error!("Select exactly one GPUI backend: gpui-pre or gpui-fast.");

#[cfg(not(any(feature = "gpui-pre", feature = "gpui-fast")))]
compile_error!("Select a GPUI backend: gpui-pre or gpui-fast.");

use std::path::PathBuf;

#[cfg(all(target_os = "windows", feature = "gpui-fast"))]
use anyhow::Context as _;

#[cfg(all(target_os = "windows", feature = "gpui-fast"))]
mod windows_gpu_surface;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::{
    button::{Button, ButtonVariants},
    label::Label,
};
use gpui_kit::*;

use easyedit_core::Project;
use easyedit_media::{ProbeCancellation, ProbeError, ProbeOptions, import_media_with_options};
use easyedit_portable::PortablePaths;

#[cfg(all(target_os = "windows", feature = "gpui-fast"))]
use easyedit_media::{MediaWorker, MediaWorkerEvent};
#[cfg(all(target_os = "windows", feature = "gpui-fast"))]
use windows::Win32::Graphics::DirectComposition::IDCompositionVisual;

struct EasyEditApp {
    project: Project,
    ffprobe_path: PathBuf,
    import_status: String,
    _import_task: Option<Task<()>>,
    import_cancellation: Option<ProbeCancellation>,
    preview_status: String,
    #[cfg(all(target_os = "windows", feature = "gpui-fast"))]
    preview_attempted: bool,
    #[cfg(all(target_os = "windows", feature = "gpui-fast"))]
    preview_retry_requested: bool,
    #[cfg(all(target_os = "windows", feature = "gpui-fast"))]
    preview_worker_starting: bool,
    #[cfg(all(target_os = "windows", feature = "gpui-fast"))]
    preview_generation: u64,
    // Drop the GPUI surface first, stop/join its producer next, then release
    // the UI-held COM proxies after the producer has relinquished its resources.
    #[cfg(all(target_os = "windows", feature = "gpui-fast"))]
    preview_surface: std::rc::Rc<std::cell::RefCell<Option<WindowCompositionSurface>>>,
    #[cfg(all(target_os = "windows", feature = "gpui-fast"))]
    preview_worker: Option<MediaWorker>,
    #[cfg(all(target_os = "windows", feature = "gpui-fast"))]
    preview_attachment: Option<std::rc::Rc<windows_gpu_surface::WindowsExternalGpuSurface>>,
    #[cfg(all(target_os = "windows", feature = "gpui-fast"))]
    preview_media_visual: Option<IDCompositionVisual>,
}

impl EasyEditApp {
    #[cfg(all(target_os = "windows", feature = "gpui-fast"))]
    fn ensure_preview_surface(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.preview_retry_requested {
            self.preview_retry_requested = false;
            self.preview_generation = self.preview_generation.wrapping_add(1);
            let previous_id = self
                .preview_surface
                .borrow()
                .as_ref()
                .map(|surface| surface.id());
            if let Some(previous_id) = previous_id {
                let removal = window
                    .enable_window_composition()
                    .and_then(|composition| composition.remove_surface(previous_id));
                if let Err(error) = removal {
                    self.preview_status = format!("无法移除旧预览 Surface：{error:#}");
                    eprintln!("{}", self.preview_status);
                    return;
                }
            }

            *self.preview_surface.borrow_mut() = None;
            self.preview_worker.take();
            self.preview_attachment = None;
            self.preview_media_visual = None;
            self.preview_attempted = false;
            self.preview_worker_starting = false;
        }

        if let Some(media_visual) = self.preview_media_visual.take() {
            let result = (|| -> anyhow::Result<_> {
                let worker = self
                    .preview_worker
                    .as_ref()
                    .context("media worker disappeared before surface attachment")?;
                let attachment =
                    std::rc::Rc::new(windows_gpu_surface::WindowsExternalGpuSurface::new(
                        media_visual,
                        worker.handle(),
                        640,
                        360,
                    )?);
                let composition = window.enable_window_composition()?;
                let surface = composition.create_external_gpu_surface(attachment.clone())?;
                Ok((surface, attachment))
            })();

            match result {
                Ok((surface, attachment)) => {
                    *self.preview_surface.borrow_mut() = Some(surface);
                    self.preview_attachment = Some(attachment);
                    self.preview_status =
                        "媒体 GPU Worker 已连接到 GPUI DirectComposition Surface".to_owned();
                }
                Err(error) => {
                    self.preview_status = format!("DirectComposition Surface 接入失败：{error:#}");
                    eprintln!("{}", self.preview_status);
                }
            }
            cx.notify();
            return;
        }

        if self.preview_attempted || self.preview_worker_starting {
            if let Some(worker) = &self.preview_worker {
                match worker.try_recv_event() {
                    Ok(Some(MediaWorkerEvent::Failed(error))) => {
                        self.preview_status = format!("媒体 GPU Worker 失败：{error}");
                    }
                    Ok(Some(MediaWorkerEvent::Stopped)) => {
                        self.preview_status = worker
                            .handle()
                            .failure_reason()
                            .map(|reason| format!("媒体 GPU Worker 已停止：{reason}"))
                            .unwrap_or_else(|| "媒体 GPU Worker 已停止".to_owned());
                    }
                    Ok(Some(MediaWorkerEvent::Ready(_))) | Ok(None) => {}
                    Err(error) => {
                        self.preview_status = format!("媒体 GPU Worker 事件通道断开：{error:#}");
                    }
                }
            }
            return;
        }

        self.preview_attempted = true;
        self.preview_worker_starting = true;
        let generation = self.preview_generation;
        match MediaWorker::start(640, 360) {
            Ok(worker) => {
                self.preview_status = "正在启动独立媒体 GPU Worker…".to_owned();
                cx.spawn(async move |this, cx| {
                    let (worker, event) = cx
                        .background_spawn(async move {
                            let event = worker.recv_event();
                            (worker, event)
                        })
                        .await;

                    let _ = this.update(cx, |view, cx| {
                        if view.preview_generation != generation {
                            // A later explicit rebuild superseded this startup.
                            // Drop the old worker on the UI task after this closure.
                            return;
                        }
                        view.preview_worker_starting = false;
                        match event {
                            Ok(MediaWorkerEvent::Ready(marshaled_visual)) => {
                                match marshaled_visual.unmarshal() {
                                    Ok(visual) => {
                                        view.preview_media_visual = Some(visual);
                                        view.preview_worker = Some(worker);
                                        view.preview_status =
                                            "媒体 GPU Worker 已就绪，正在连接预览层".to_owned();
                                    }
                                    Err(error) => {
                                        view.preview_worker = Some(worker);
                                        view.preview_status =
                                            format!("COM Visual 解封送失败：{error:#}");
                                    }
                                }
                            }
                            Ok(MediaWorkerEvent::Failed(error)) => {
                                view.preview_worker = Some(worker);
                                view.preview_status = format!("媒体 GPU Worker 启动失败：{error}");
                            }
                            Ok(MediaWorkerEvent::Stopped) => {
                                view.preview_worker = Some(worker);
                                view.preview_status = "媒体 GPU Worker 在初始化期间停止".to_owned();
                            }
                            Err(error) => {
                                view.preview_worker = Some(worker);
                                view.preview_status =
                                    format!("无法接收媒体 GPU Worker 事件：{error:#}");
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            Err(error) => {
                self.preview_worker_starting = false;
                self.preview_status = format!("无法启动媒体 GPU Worker：{error:#}");
            }
        }
    }

    #[cfg(all(target_os = "windows", feature = "gpui-fast"))]
    fn preview_surface_element(&self) -> impl IntoElement {
        windows_gpu_surface::host(
            self.preview_surface.clone(),
            self.preview_attachment.clone(),
        )
    }

    #[cfg(not(all(target_os = "windows", feature = "gpui-fast")))]
    fn preview_surface_element(&self) -> impl IntoElement {
        Label::new("使用 Windows + gpui-fast 实验构建启用外部 GPU Surface 原型。")
    }

    #[cfg(all(target_os = "windows", feature = "gpui-fast"))]
    fn preview_rebuild_control(&self, cx: &mut Context<Self>) -> impl IntoElement {
        Button::new("rebuild-preview")
            .label("重建预览表面")
            .on_click(cx.listener(|this, _, _, cx| {
                this.preview_retry_requested = true;
                cx.notify();
            }))
    }

    #[cfg(not(all(target_os = "windows", feature = "gpui-fast")))]
    fn preview_rebuild_control(&self, _cx: &mut Context<Self>) -> impl IntoElement {
        Label::new("当前构建未启用可重建的 Windows GPUI Fast 预览表面。")
    }

    fn choose_media(&mut self, cx: &mut Context<Self>) {
        if let Some(previous) = &self.import_cancellation {
            previous.cancel();
        }
        self._import_task = None;

        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("选择要导入的媒体文件".into()),
        });
        let ffprobe_path = self.ffprobe_path.clone();
        let cancellation = ProbeCancellation::default();
        let task_cancellation = cancellation.clone();
        self.import_cancellation = Some(cancellation);

        self.import_status = "等待选择媒体文件…".to_owned();
        cx.notify();

        self._import_task = Some(cx.spawn(async move |this, cx| {
            let paths = match picker.await {
                Ok(Ok(Some(paths))) => paths,
                Ok(Ok(None)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.import_cancellation = None;
                        view.import_status = "已取消导入".to_owned();
                        cx.notify();
                    });
                    return;
                }
                Ok(Err(error)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.import_cancellation = None;
                        view.import_status = format!("无法打开文件选择器：{error}");
                        cx.notify();
                    });
                    return;
                }
                Err(_) => return,
            };

            if paths.is_empty() {
                let _ = this.update(cx, |view, cx| {
                    view.import_cancellation = None;
                    view.import_status = "没有选择文件".to_owned();
                    cx.notify();
                });
                return;
            }

            let worker_cancellation = task_cancellation.clone();
            let results = cx
                .background_spawn(async move {
                    paths
                        .into_iter()
                        .map(|path| {
                            let result = import_media_with_options(
                                &ffprobe_path,
                                &path,
                                &ProbeOptions::default(),
                                &worker_cancellation,
                            )
                            .map_err(|error: ProbeError| error.to_string());
                            (path, result)
                        })
                        .collect::<Vec<_>>()
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                let mut added = 0usize;
                let mut duplicates = 0usize;
                let mut failures = Vec::new();

                for (path, result) in results {
                    match result {
                        Ok(asset) => {
                            let previous_count = view.project.media.len();
                            view.project.add_media(asset);
                            if view.project.media.len() > previous_count {
                                added += 1;
                            } else {
                                duplicates += 1;
                            }
                        }
                        Err(error) => failures.push(format!(
                            "{}：{}",
                            path.file_name()
                                .map(|name| name.to_string_lossy())
                                .unwrap_or_else(|| path.as_os_str().to_string_lossy()),
                            error
                        )),
                    }
                }

                let cancelled = task_cancellation.is_cancelled();
                view.import_cancellation = None;
                view.import_status = format!(
                    "{}：新增 {added} 个，重复 {duplicates} 个，失败 {} 个。{}",
                    if cancelled {
                        "导入已取消"
                    } else {
                        "导入完成"
                    },
                    failures.len(),
                    failures
                        .first()
                        .map(|error| format!(" 首个错误：{error}"))
                        .unwrap_or_default()
                );
                cx.notify();
            });
        }));
    }

    fn cancel_import(&mut self, cx: &mut Context<Self>) {
        if let Some(cancellation) = &self.import_cancellation {
            cancellation.cancel();
            self.import_status = "正在取消媒体探测…".to_owned();
            cx.notify();
        }
    }
}

impl Drop for EasyEditApp {
    fn drop(&mut self) {
        if let Some(cancellation) = &self.import_cancellation {
            cancellation.cancel();
        }
    }
}

impl Render for EasyEditApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(all(target_os = "windows", feature = "gpui-fast"))]
        self.ensure_preview_surface(window, cx);
        div()
            .flex()
            .flex_col()
            .size_full()
            .gap_3()
            .p_6()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(Label::new("EasyEdit"))
                    .child(Label::new(self.project.name.clone())),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .w_64()
                            .gap_2()
                            .p_3()
                            .rounded_md()
                            .bg(cx.theme().secondary)
                            .child(Label::new("素材库"))
                            .child(
                                Button::new("import-media")
                                    .primary()
                                    .label("导入媒体")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.choose_media(cx);
                                    })),
                            )
                            .child(Button::new("cancel-import").label("取消导入").on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.cancel_import(cx);
                                }),
                            ))
                            .child(Label::new(format!(
                                "已导入 {} 个素材",
                                self.project.media.len()
                            )))
                            .child(Label::new(self.import_status.clone()))
                            .child(Label::new("媒体探测在后台执行，不会阻塞界面。"))
                            .child(div().flex().flex_col().gap_1().children(
                                self.project.media.iter().take(20).map(|asset| {
                                    Label::new(format!("{} · {:?}", asset.display_name, asset.kind))
                                }),
                            ))
                            .child(Label::new(if self.project.media.len() > 20 {
                                format!("还有 {} 个素材未显示", self.project.media.len() - 20)
                            } else {
                                String::new()
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .gap_2()
                            .p_3()
                            .rounded_md()
                            .bg(cx.theme().secondary)
                            .items_center()
                            .justify_center()
                            .child(Label::new("预览区域"))
                            .child(Label::new(
                                "Prototype A · DirectComposition 外部 GPU Surface",
                            ))
                            .child(Label::new(self.preview_status.clone()))
                            .child(self.preview_surface_element())
                            .child(self.preview_rebuild_control(cx)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .w_72()
                            .gap_2()
                            .p_3()
                            .rounded_md()
                            .bg(cx.theme().secondary)
                            .child(Label::new("属性"))
                            .child(Label::new("选择素材或片段以查看属性。")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .h_48()
                    .gap_2()
                    .p_3()
                    .rounded_md()
                    .bg(cx.theme().secondary)
                    .child(Label::new("时间线"))
                    .child(Label::new("视频轨道 1     ─────────────────────────"))
                    .child(Label::new("音频轨道 1     ─────────────────────────")),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .child(Button::new("export").primary().label("导出")),
            )
    }
}

fn main() {
    let portable_paths = PortablePaths::beside_current_executable().unwrap_or_else(|error| {
        eprintln!("EasyEdit could not determine its portable directory: {error}");
        std::process::exit(1);
    });
    portable_paths.initialize().unwrap_or_else(|error| {
        eprintln!("EasyEdit portable directory initialization failed: {error}");
        std::process::exit(1);
    });

    let ffprobe_name = if cfg!(windows) {
        "ffprobe.exe"
    } else {
        "ffprobe"
    };
    let ffprobe_path = portable_paths.bin().join(ffprobe_name);

    application().with_assets(assets::Assets).run(|cx| {
        init(cx);
        open_window(WindowOptions::default(), cx, |_, cx| {
            cx.new(|_| EasyEditApp {
                project: Project::new("未命名项目"),
                ffprobe_path,
                import_status: "尚未导入媒体".to_owned(),
                _import_task: None,
                import_cancellation: None,
                preview_status: "等待初始化外部 GPU 表面".to_owned(),
                #[cfg(all(target_os = "windows", feature = "gpui-fast"))]
                preview_attempted: false,
                #[cfg(all(target_os = "windows", feature = "gpui-fast"))]
                preview_retry_requested: false,
                #[cfg(all(target_os = "windows", feature = "gpui-fast"))]
                preview_worker_starting: false,
                #[cfg(all(target_os = "windows", feature = "gpui-fast"))]
                preview_generation: 0,
                #[cfg(all(target_os = "windows", feature = "gpui-fast"))]
                preview_worker: None,
                #[cfg(all(target_os = "windows", feature = "gpui-fast"))]
                preview_media_visual: None,
                #[cfg(all(target_os = "windows", feature = "gpui-fast"))]
                preview_attachment: None,
                #[cfg(all(target_os = "windows", feature = "gpui-fast"))]
                preview_surface: std::rc::Rc::new(std::cell::RefCell::new(None)),
            })
        })
        .detach_and_log_err(cx);
    });
}
