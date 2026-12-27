use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::{
    button::{Button, ButtonVariants},
    label::Label,
};
use gpui_kit::*;

use easyedit_core::Project;
use easyedit_portable::PortablePaths;

struct EasyEditApp {
    project: Project,
}

impl Render for EasyEditApp {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
                            .child(Label::new("导入媒体后，素材将在这里显示。")),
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
                            .child(Label::new("媒体预览将在此处显示。")),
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

    application().with_assets(assets::Assets).run(|cx| {
        init(cx);
        open_window(WindowOptions::default(), cx, |_, cx| {
            cx.new(|_| EasyEditApp {
                project: Project::new("未命名项目"),
            })
        })
        .detach_and_log_err(cx);
    });
}
