#[cfg(all(feature = "gpui-pre", feature = "gpui-fast"))]
compile_error!("Select exactly one GPUI backend: gpui-pre or gpui-fast.");

#[cfg(not(any(feature = "gpui-pre", feature = "gpui-fast")))]
compile_error!("Select a GPUI backend: gpui-pre or gpui-fast.");

use std::path::PathBuf;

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

struct EasyEditApp {
    project: Project,
    ffprobe_path: PathBuf,
    import_status: String,
    _import_task: Option<Task<()>>,
    import_cancellation: Option<ProbeCancellation>,
    preview_status: String,
    preview_attempted: bool,
    preview_retry_requested: bool,
    #[cfg(all(target_os = "windows", feature = "gpui-fast"))]
    preview_attachment: Option<std::rc::Rc<windows_gpu_surface::WindowsExternalGpuSurface>>,
    #[cfg(all(target_os = "windows", feature = "gpui-fast"))]
    preview_gpu_device: Option<std::rc::Rc<easyedit_media::MediaGpuDevice>>,
    #[cfg(all(target_os = "windows", feature = "gpui-fast"))]
    preview_surface: std::rc::Rc<std::cell::RefCell<Option<WindowCompositionSurface>>>,
}

impl EasyEditApp {
    #[cfg(all(target_os = "windows", feature = "gpui-fast"))]
    fn ensure_preview_surface(&mut self, window: &mut Window) {
        if self.preview_attempted && !self.preview_retry_requested {
            return;
        }
        self.preview_attempted = true;
        self.preview_retry_requested = false;

        if let Some(attachment) = &self.preview_attachment {
            if let Some(reason) = attachment.fault_reason() {
                self.preview_status = format!("GPU 预览设备已失效：{reason}");
            }
        }

        let result = (|| -> anyhow::Result<(
            WindowCompositionSurface,
            std::rc::Rc<windows_gpu_surface::WindowsExternalGpuSurface>,
            std::rc::Rc<easyedit_media::MediaGpuDevice>,
        )> {
            let previous_device_lost = self
                .preview_attachment
                .as_ref()
                .is_some_and(|attachment| attachment.fault_reason().is_some());
            let media_device = if previous_device_lost {
                std::rc::Rc::new(easyedit_media::MediaGpuDevice::new_hardware()?)
            } else if let Some(existing) = &self.preview_gpu_device {
                existing.clone()
            } else {
                std::rc::Rc::new(easyedit_media::MediaGpuDevice::new_hardware()?)
            };
            let attachment = std::rc::Rc::new(windows_gpu_surface::WindowsExternalGpuSurface::new(
                media_device.clone(), 640, 360,
            )?);
            let composition = window.enable_window_composition()?;
            let replacement = composition.create_external_gpu_surface(attachment.clone())?;

            if let Some(previous) = self.preview_surface.borrow().as_ref() {
                if let Err(error) = composition.remove_surface(previous.id()) {
                    if let Err(cleanup_error) = composition.remove_surface(replacement.id()) {
                        eprintln!(
                            "EasyEdit could not roll back replacement preview surface: {cleanup_error:#}"
                        );
                    }
                    return Err(error).context("removing the previous preview surface");
                }
            }

            Ok((replacement, attachment, media_device))
        })();

        match result {
            Ok((surface, attachment, media_device)) => {
                *self.preview_surface.borrow_mut() = Some(surface);
                self.preview_attachment = Some(attachment);
                self.preview_gpu_device = Some(media_device);
                self.preview_status = "DirectComposition 外部 GPU Surface 已创建".to_owned();
            }
            Err(error) => {
                self.preview_status = format!("DirectComposition 预览重建失败：{error:#}");
                eprintln!("{}", self.preview_status);
            }
        }
    }

    #[cfg(all(target_os = "windows", feature = "gpui-fast"))]
    fn preview_surface_element(&self) -> impl IntoElement {
        windows_gpu_surface::host(self.preview_surface.clone())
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
        self.ensure_preview_surface(window);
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
                            .child(Label::new("Prototype A · DirectComposition 外部 GPU Surface"))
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
                preview_attempted: false,
                preview_retry_requested: false,
                #[cfg(all(target_os = "windows", feature = "gpui-fast"))]
                preview_attachment: None,
                #[cfg(all(target_os = "windows", feature = "gpui-fast"))]
                preview_gpu_device: None,
                #[cfg(all(target_os = "windows", feature = "gpui-fast"))]
                preview_surface: std::rc::Rc::new(std::cell::RefCell::new(None)),
            })
        })
        .detach_and_log_err(cx);
    });
}
