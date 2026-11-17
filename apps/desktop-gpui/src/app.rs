use gpui::{
    App, Application, Context, Div, FocusHandle, KeyBinding, Menu, MenuItem, TitlebarOptions,
    Window, WindowBounds, WindowOptions, actions, div, prelude::*, px, rgb, size,
};
use gpui_kit::component::accordion::Accordion;

actions!(desktop, [Quit, CloseWindow]);

const BACKGROUND: u32 = 0x111318;
const PANEL: u32 = 0x191c23;
const BORDER: u32 = 0x2a2e38;
const TEXT: u32 = 0xe4e7ef;
const MUTED: u32 = 0x9098aa;
const ACCENT: u32 = 0xa5b4fc;
const GREEN: u32 = 0x91d7b0;

pub fn run() {
    Application::new().run(|cx: &mut App| {
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-w", CloseWindow, None),
        ]);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.set_menus(vec![Menu {
            name: "ITerm".into(),
            items: vec![
                MenuItem::action("Close Window", CloseWindow),
                MenuItem::separator(),
                MenuItem::action("Quit ITerm", Quit),
            ],
        }]);
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::centered(size(px(1080.), px(720.)), cx)),
                window_min_size: Some(size(px(800.), px(560.))),
                titlebar: Some(TitlebarOptions {
                    title: Some("ITerm — GPUI Preview".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |window, cx| {
                cx.new(|cx| {
                    let focus = cx.focus_handle();
                    focus.focus(window);
                    Desktop { focus }
                })
            },
        )
        .expect("failed to open the ITerm window");

        cx.activate(true);
    });
}

struct Desktop {
    focus: FocusHandle,
}

impl Render for Desktop {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .track_focus(&self.focus)
            .on_action(|_: &CloseWindow, window, _| window.remove_window())
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BACKGROUND))
            .text_color(rgb(TEXT))
            .font_family(".AppleSystemUIFont")
            .text_sm()
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(sidebar())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .h(px(56.))
                                    .px_6()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .border_b_1()
                                    .border_color(rgb(BORDER))
                                    .child("Terminal")
                                    .child(badge("GPUI PREVIEW")),
                            )
                            .child(
                                div()
                                    .id("workspace")
                                    .flex_1()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .p_8()
                                    .child(label("WORKSPACE / LOCAL", MUTED))
                                    .child(
                                        div()
                                            .mt_4()
                                            .text_3xl()
                                            .child("Your next command starts here."),
                                    )
                                    .child(
                                        div()
                                            .mt_3()
                                            .text_color(rgb(MUTED))
                                            .child("A quiet space for your terminal. Built with Rust and GPUI."),
                                    )
                                    .child(terminal_preview())
                                    .child(
                                        div()
                                            .mt_5()
                                            .text_xs()
                                            .text_color(rgb(MUTED))
                                            .child("Static UI preview · Shell input and sessions are coming later."),
                                    ),
                            ),
                    ),
            )
            .child(
                div()
                    .h_8()
                    .flex_shrink_0()
                    .px_4()
                    .flex()
                    .items_center()
                    .justify_between()
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(label("●  GPUI renderer", GREEN))
                    .child("UTF-8    /    macOS    /    v0.1.0"),
            )
    }
}

fn sidebar() -> Div {
    div()
        .w_56()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .p_5()
        .bg(rgb(PANEL))
        .border_r_1()
        .border_color(rgb(BORDER))
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .size_9()
                        .rounded_lg()
                        .bg(rgb(0x30364f))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(rgb(ACCENT))
                        .child(">_"),
                )
                .child(div().text_lg().child("ITerm")),
        )
        .child(div().mt_8().child(label("WORKSPACE", MUTED)))
        .child(
            div()
                .id("local-terminal")
                .on_click(|_, _, _| {
                    println!("点击了 local-terminal");
                })
                .mt_3()
                .p_3()
                .rounded_lg()
                .bg(rgb(0x282d40))
                .text_color(rgb(ACCENT))
                .cursor_pointer()
                .child("⌘  Local terminal"),
        )
        .child(div().mt_8().child(label("SESSIONS", MUTED)))
        .child(div().mt_4().child("●  zsh"))
        .child(div().mt_2().pl_4().child(label("~/Developer/ITerm", MUTED)))
        .child(div().flex_1())
        .child(label("NATIVE BY DESIGN", MUTED))
        .child(
            div()
                .mt_2()
                .text_color(rgb(MUTED))
                .child("One window. A fresh start."),
        )
}

fn terminal_preview() -> Div {
    div()
        .mt_8()
        .rounded_xl()
        .border_1()
        .border_color(rgb(BORDER))
        .bg(rgb(0x15181e))
        .overflow_hidden()
        .child(
            div()
                .h_11()
                .px_5()
                .flex()
                .items_center()
                .justify_between()
                .bg(rgb(PANEL))
                .border_b_1()
                .border_color(rgb(BORDER))
                .child(label("~/Developer/ITerm", MUTED))
                .child(badge("ZSH · DEMO")),
        )
        .child(
            div()
                .p_6()
                .font_family("Menlo")
                .text_sm()
                .child(label("❯  printf 'Hello, GPUI!\\n'", ACCENT))
                .child(div().mt_3().child("Hello, GPUI!"))
                .child(div().mt_6().child(label("❯  about this preview", ACCENT)))
                .child(div().mt_3().child(label("Rust + GPUI 0.2.2", GREEN)))
                .child(
                    div()
                        .mt_2()
                        .child(label("Native macOS window · GPU-rendered UI", MUTED)),
                )
                .child(
                    div()
                        .mt_2()
                        .child(label("Ready for the next chapter.", MUTED)),
                )
                .child(
                    div()
                        .mt_6()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(label("❯", ACCENT))
                        .child(div().w_2().h_4().bg(rgb(ACCENT))),
                ),
        )
}

fn label(text: &'static str, color: u32) -> Div {
    div().text_xs().text_color(rgb(color)).child(text)
}

fn badge(text: &'static str) -> Div {
    label(text, ACCENT)
        .px_2()
        .py_1()
        .rounded_md()
        .bg(rgb(0x282d40))
}

fn accordion() -> Div {
    div().mt_8().child(label("ACCORDION", MUTED)).child(
        Accordion::new("my-accordion")
            .item(|item| item.title("Section 1").child("Content for section 1"))
            .item(|item| item.title("Section 2").child("Content for section 2")),
    )
}
