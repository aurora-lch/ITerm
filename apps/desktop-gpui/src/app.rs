use gpui_kit::component::ActiveTheme;
use gpui_kit::component::{
    Theme, ThemeMode,
    accordion::Accordion,
    button::{Button, ButtonVariants},
};
use gpui_kit::{
    App, Context, Div, FocusHandle, KeyBinding, Menu, MenuItem, TitlebarOptions, Window,
    WindowBounds, WindowOptions, actions, div, prelude::*, px, rgb, size,
};

actions!(desktop, [Quit, CloseWindow]);

const BACKGROUND: u32 = 0x111318;
const PANEL: u32 = 0x191c23;
const BORDER: u32 = 0x2a2e38;
const TEXT: u32 = 0xe4e7ef;
const MUTED: u32 = 0x9098aa;
const ACCENT: u32 = 0xa5b4fc;
const GREEN: u32 = 0x91d7b0;

pub fn run() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx: &mut App| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            cx.bind_keys([
                KeyBinding::new("cmd-q", Quit, None),
                KeyBinding::new("cmd-w", CloseWindow, None),
            ]);
            cx.on_action(|_: &Quit, cx| cx.quit());
            cx.set_menus(vec![Menu {
                name: "ITerm".into(),
                disabled: false,
                items: vec![
                    MenuItem::action("Close Window", CloseWindow),
                    MenuItem::separator(),
                    MenuItem::action("Quit ITerm", Quit),
                ],
            }]);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::centered(size(px(1080.), px(720.)), cx)),
                    window_min_size: Some(size(px(800.), px(560.))),
                    titlebar: Some(TitlebarOptions {
                        title: Some("ITerm — GPUI Kit Demo".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                cx,
                |window, cx| cx.new(|cx| Desktop::new(window, cx)),
            )
            .expect("failed to open the ITerm window");

            cx.activate(true);
        });
}

struct Desktop {
    focus: FocusHandle,
    open_sections: Vec<usize>,
}

impl Desktop {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self {
            focus,
            open_sections: vec![0],
        }
    }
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
            .font_family(_cx.theme().font_family.clone())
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
                                    .child(Button::new("reset-sections").label("Reset sections").ghost().on_click(_cx.listener(|this, _, _, cx| { this.open_sections = vec![0]; cx.notify(); }))),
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
                                            .child("A quiet space for your terminal. Built with Rust and GPUI Kit."),
                                    )
                                    .child(terminal_preview(_cx))
                                    .child(accordion(&self.open_sections, _cx))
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
                    .child(label("●  GPUI Kit renderer", GREEN))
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
                    println!("Selected the local terminal demo");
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

fn terminal_preview(cx: &App) -> Div {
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
                .font_family(cx.theme().mono_font_family.clone())
                .text_sm()
                .child(label("❯  printf 'Hello, GPUI!\\n'", ACCENT))
                .child(div().mt_3().child("Hello, GPUI!"))
                .child(div().mt_6().child(label("❯  about this preview", ACCENT)))
                .child(div().mt_3().child(label("Rust + GPUI Kit 0.10.0", GREEN)))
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

fn accordion(open: &[usize], cx: &mut Context<Desktop>) -> Div {
    div().mt_8().child(label("SESSION DETAILS", MUTED)).child(
        Accordion::new("session-details").h_auto()
            .item(|item| item.title("Session details").open(open.contains(&0)).child("Local shell · zsh · UTF-8 · demo output"))
            .item(|item| item.title("About this demo").open(open.contains(&1)).child("Built with GPUI Kit. Terminal output is static; shell and SFTP connections are not implemented."))
            .on_toggle_click(cx.listener(|this, open: &[usize], _, cx| {
                this.open_sections = open.to_vec();
                cx.notify();
            })),
    )
}
