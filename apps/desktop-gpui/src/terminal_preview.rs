use gpui_kit::component::ActiveTheme;
use gpui_kit::{App, Div, FontWeight, div, prelude::*, px, rgb};
use terminal_alacritty::{
    Color, Colors, CursorShape, Flags, NamedColor, Rgb, Terminal, point_to_viewport,
};

const FOREGROUND: u32 = 0xe4e7ef;
const BACKGROUND: u32 = 0x15181e;
const CURSOR: u32 = 0xa5b4fc;
const SELECTION_BACKGROUND: u32 = 0x394e70;
#[derive(Clone, Copy)]
pub struct CellMetrics {
    pub width: f32,
    pub height: f32,
}
const ANSI_COLORS: [u32; 16] = [
    0x24273a, 0xed8796, 0xa6da95, 0xeed49f, 0x8aadf4, 0xc6a0f6, 0x8bd5ca, 0xcad3f5, 0x6e738d,
    0xf5a9b8, 0xb8e6a7, 0xf5e0b5, 0xa6bff7, 0xd4b8fa, 0xa5e3d9, 0xffffff,
];

/// Sample bytes exercise the same feed API used by a future PTY/SSH consumer.
#[cfg(test)]
pub(super) fn demo_terminal() -> Terminal {
    use terminal_alacritty::TerminalSize;
    let mut terminal = Terminal::new(
        TerminalSize {
            columns: 80,
            rows: 10,
        },
        1_000,
    )
    .expect("the fixed preview dimensions are valid");
    let output = concat!(
        "\x1b[38;2;165;180;252m❯ printf 'Hello, terminal!\\n'\x1b[0m\r\n",
        "Hello, terminal!\r\n\r\n",
        "\x1b[38;2;165;180;252m❯ about this preview\x1b[0m\r\n",
        "\x1b[32mRust + GPUI Kit\x1b[0m\r\n",
        "Unicode: 界 e\u{301}\r\n",
        "Progress: 10%\r\x1b[2KProgress: 100%\r\n\r\n",
        "\x1b[38;2;165;180;252m❯ \x1b[0m",
    );
    for bytes in output.as_bytes().chunks(7) {
        terminal.feed(bytes);
        // This fixture has no transport. Real hosts dispatch these events,
        // including protocol replies, through their backend write path.
        terminal.take_events();
    }
    terminal
}

struct DisplayCell {
    text: String,
    column: usize,
    columns: u8,
    foreground: u32,
    background: u32,
    flags: Flags,
    cursor: Option<CursorShape>,
    cursor_color: u32,
}

/// Convert the visible grid before rendering so spacer and viewport handling
/// can be tested without creating a native window.
fn project_cells(terminal: &Terminal) -> Vec<Vec<DisplayCell>> {
    let content = terminal.content();
    let mut rows: Vec<Vec<DisplayCell>> = (0..terminal.size().rows).map(|_| Vec::new()).collect();
    let cells: Vec<_> = content.display_iter.collect();
    for (index, indexed) in cells.iter().enumerate() {
        // ECH can erase one half of a wide glyph without clearing the flag on
        // its other half. Only collapse actual adjacent lead/spacer pairs.
        let paired_spacer = indexed.flags.contains(Flags::WIDE_CHAR_SPACER)
            && index
                .checked_sub(1)
                .and_then(|previous| cells.get(previous))
                .is_some_and(|previous| {
                    previous.flags.contains(Flags::WIDE_CHAR)
                        && previous.point.line == indexed.point.line
                        && previous.point.column.0 + 1 == indexed.point.column.0
                });
        if paired_spacer {
            continue;
        }
        let paired_lead = indexed.flags.contains(Flags::WIDE_CHAR)
            && cells.get(index + 1).is_some_and(|next| {
                next.flags.contains(Flags::WIDE_CHAR_SPACER)
                    && next.point.line == indexed.point.line
                    && next.point.column.0 == indexed.point.column.0 + 1
            });
        let Some(point) = point_to_viewport(content.display_offset, indexed.point) else {
            continue;
        };
        let Some(row) = rows.get_mut(point.line) else {
            continue;
        };

        let mut text = String::new();
        if !indexed
            .flags
            .intersects(Flags::HIDDEN | Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        {
            text.push(indexed.c);
            if let Some(combining) = indexed.zerowidth() {
                text.extend(combining);
            }
        }
        let mut foreground = resolve_color(indexed.fg, content.colors);
        let mut background = resolve_color(indexed.bg, content.colors);
        if indexed.flags.contains(Flags::DIM) {
            foreground = dim(foreground);
        }
        if indexed.flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut foreground, &mut background);
        }
        if content.selection.is_some_and(|range| {
            range.contains_cell(indexed, content.cursor.point, content.cursor.shape)
        }) {
            background = SELECTION_BACKGROUND;
            foreground = 0xffffff;
        }
        let cursor = (indexed.point == content.cursor.point
            && content.cursor.shape != CursorShape::Hidden)
            .then_some(content.cursor.shape);
        row.push(DisplayCell {
            text,
            column: point.column.0,
            columns: if paired_lead { 2 } else { 1 },
            foreground,
            background,
            flags: indexed.flags,
            cursor,
            cursor_color: resolve_color(Color::Named(NamedColor::Cursor), content.colors),
        });
    }
    rows
}

fn pack(color: Rgb) -> u32 {
    (u32::from(color.r) << 16) | (u32::from(color.g) << 8) | u32::from(color.b)
}

fn dim(color: u32) -> u32 {
    let component = |shift: u32| -> u32 { ((color >> shift) & 0xff) * 2 / 3 };
    (component(16) << 16) | (component(8) << 8) | component(0)
}

fn resolve_color(color: Color, colors: &Colors) -> u32 {
    match color {
        Color::Spec(color) => pack(color),
        Color::Indexed(index) => {
            colors[usize::from(index)]
                .map(pack)
                .unwrap_or_else(|| match index {
                    0..=15 => ANSI_COLORS[usize::from(index)],
                    16..=231 => {
                        let index = index - 16;
                        let component = |n| if n == 0 { 0 } else { 55 + n * 40 };
                        pack(Rgb {
                            r: component(index / 36),
                            g: component((index / 6) % 6),
                            b: component(index % 6),
                        })
                    }
                    232..=255 => {
                        let value = 8 + (index - 232) * 10;
                        pack(Rgb {
                            r: value,
                            g: value,
                            b: value,
                        })
                    }
                })
        }
        Color::Named(named) => colors[named].map(pack).unwrap_or_else(|| match named {
            NamedColor::Foreground | NamedColor::BrightForeground => FOREGROUND,
            NamedColor::Background => BACKGROUND,
            NamedColor::Cursor => CURSOR,
            NamedColor::DimForeground => dim(FOREGROUND),
            _ if (named as usize) < 16 => ANSI_COLORS[named as usize],
            _ => dim(ANSI_COLORS[named as usize - NamedColor::DimBlack as usize]),
        }),
    }
}

pub(super) fn query_color(index: usize, colors: &Colors) -> Rgb {
    let color = if index <= 255 {
        resolve_color(Color::Indexed(index as u8), colors)
    } else if index == NamedColor::Background as usize {
        resolve_color(Color::Named(NamedColor::Background), colors)
    } else if index == NamedColor::Cursor as usize {
        resolve_color(Color::Named(NamedColor::Cursor), colors)
    } else {
        resolve_color(Color::Named(NamedColor::Foreground), colors)
    };
    Rgb {
        r: (color >> 16) as u8,
        g: (color >> 8) as u8,
        b: color as u8,
    }
}

pub(super) fn render_grid(terminal: &Terminal, metrics: CellMetrics, cx: &App) -> Div {
    let rows = project_cells(terminal);
    div().absolute().top_0().left_0().child(
        div().child(
            div()
                .w(px(metrics.width * f32::from(terminal.size().columns)))
                .font_family(cx.theme().mono_font_family.clone())
                .text_size(px(14.))
                .line_height(px(metrics.height))
                .children(rows.into_iter().map(|row| {
                    div().relative().w_full().h(px(metrics.height)).children(
                        row.into_iter()
                            .filter(|cell| {
                                cell.cursor.is_some()
                                    || cell.background != BACKGROUND
                                    || !cell.text.trim().is_empty()
                                    || cell
                                        .flags
                                        .intersects(Flags::ALL_UNDERLINES | Flags::STRIKEOUT)
                            })
                            .map(move |cell| render_cell(cell, metrics)),
                    )
                })),
        ),
    )
}

fn render_cell(cell: DisplayCell, metrics: CellMetrics) -> Div {
    let (foreground, background) = if cell.cursor == Some(CursorShape::Block) {
        (cell.background, cell.cursor_color)
    } else {
        (cell.foreground, cell.background)
    };
    let mut element = div()
        .absolute()
        .left(px(metrics.width * cell.column as f32))
        .w(px(metrics.width * f32::from(cell.columns)))
        .h(px(metrics.height))
        .flex_shrink_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_color(rgb(foreground))
        .bg(rgb(background))
        .child(cell.text);
    if cell.flags.contains(Flags::BOLD) {
        element = element.font_weight(FontWeight::BOLD);
    }
    if cell.flags.contains(Flags::ITALIC) {
        element = element.italic();
    }
    if cell.flags.intersects(Flags::ALL_UNDERLINES) {
        element = element.underline();
    }
    if cell.flags.contains(Flags::STRIKEOUT) {
        element = element.line_through();
    }
    match cell.cursor {
        Some(CursorShape::Underline) => element.border_b_2().border_color(rgb(cell.cursor_color)),
        Some(CursorShape::Beam) => element.border_l_2().border_color(rgb(cell.cursor_color)),
        Some(CursorShape::HollowBlock) => element.border_1().border_color(rgb(cell.cursor_color)),
        _ => element,
    }
}

#[cfg(test)]
mod tests {
    use super::{demo_terminal, project_cells, resolve_color};
    use terminal_alacritty::{
        Color, Colors, CursorShape, NamedColor, Rgb, Scroll, Terminal, TerminalSize,
    };

    #[test]
    fn demo_output_is_parsed_and_progress_is_overwritten() {
        let terminal = demo_terminal();
        let rows: Vec<_> = project_cells(&terminal)
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|cell| cell.text)
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect();
        assert_eq!(rows[1], "Hello, terminal!");
        assert_eq!(rows[5], "Unicode: 界 e\u{301}");
        assert_eq!(rows[6], "Progress: 100%");
        assert_eq!(rows[8], "❯");
        assert!(!rows.iter().any(|row| row.contains("10%")));
    }

    #[test]
    fn color_cube_and_grayscale_match_xterm_indices() {
        let colors = Colors::default();
        for (index, expected) in [
            (16, 0x000000),
            (21, 0x0000ff),
            (231, 0xffffff),
            (232, 0x080808),
            (255, 0xeeeeee),
        ] {
            assert_eq!(resolve_color(Color::Indexed(index), &colors), expected);
        }
        assert_eq!(
            resolve_color(
                Color::Spec(Rgb {
                    r: 18,
                    g: 52,
                    b: 86
                }),
                &colors
            ),
            0x123456
        );
        assert_eq!(
            resolve_color(Color::Named(NamedColor::Foreground), &colors),
            0xe4e7ef
        );
        assert_eq!(
            resolve_color(Color::Named(NamedColor::Background), &colors),
            0x15181e
        );
    }

    #[test]
    fn projection_keeps_wide_and_combining_cells_and_cursor_position() {
        let mut terminal = Terminal::new(
            TerminalSize {
                columns: 8,
                rows: 2,
            },
            0,
        )
        .unwrap();
        terminal.feed("a界e\u{301}".as_bytes());
        let rows = project_cells(&terminal);
        assert_eq!(rows[0].len(), 7);
        assert_eq!(rows[0][1].text, "界");
        assert_eq!(rows[0][1].columns, 2);
        assert_eq!(rows[0][2].text, "e\u{301}");
        assert_eq!(rows[0][3].cursor, Some(CursorShape::Block));
        terminal.feed(b"\x1b[?25l");
        assert!(
            project_cells(&terminal)
                .iter()
                .flatten()
                .all(|cell| cell.cursor.is_none())
        );
    }

    #[test]
    fn projection_honors_inverse_hidden_and_dynamic_colors() {
        let mut terminal = Terminal::new(
            TerminalSize {
                columns: 8,
                rows: 2,
            },
            0,
        )
        .unwrap();
        terminal.feed(b"\x1b]4;1;rgb:12/34/56\x07\x1b[31;44;7mA\x1b[8mB");
        let rows = project_cells(&terminal);
        assert_eq!(rows[0][0].foreground, 0x8aadf4);
        assert_eq!(rows[0][0].background, 0x123456);
        assert_eq!(rows[0][1].text, "");
    }

    #[test]
    fn selection_highlights_wide_glyphs_spaces_and_visible_history() {
        use terminal_alacritty::{SelectionType, Side};
        let mut terminal = Terminal::new(
            TerminalSize {
                columns: 8,
                rows: 2,
            },
            4,
        )
        .unwrap();
        terminal.feed("a界 b\r\nnext\r\nlast".as_bytes());
        terminal.scroll_display(Scroll::Top);
        terminal.start_selection(SelectionType::Simple, 0, 2, Side::Left);
        terminal.update_selection(0, 3, Side::Right);
        let rows = project_cells(&terminal);
        assert_eq!(rows[0][1].text, "界");
        assert_eq!(rows[0][1].columns, 2);
        assert_eq!(rows[0][1].background, super::SELECTION_BACKGROUND);
        assert_eq!(rows[0][2].background, super::SELECTION_BACKGROUND);
        assert_eq!(rows[0][3].background, super::BACKGROUND);
        assert_eq!(rows[1][0].background, super::BACKGROUND);
    }

    #[test]
    fn scrolled_viewport_does_not_draw_an_offscreen_cursor() {
        let mut terminal = Terminal::new(
            TerminalSize {
                columns: 8,
                rows: 2,
            },
            4,
        )
        .unwrap();
        terminal.feed(b"a\r\nb\r\nc\r\nd");
        terminal.scroll_display(Scroll::Top);
        let rows = project_cells(&terminal);
        assert_eq!(rows[0][0].text, "a");
        assert_eq!(rows[1][0].text, "b");
        assert!(rows.iter().flatten().all(|cell| cell.cursor.is_none()));
    }

    #[test]
    fn partial_wide_character_erasure_keeps_text_and_cursor_in_source_columns() {
        for erase_column in [1, 2] {
            let mut terminal = Terminal::new(
                TerminalSize {
                    columns: 8,
                    rows: 2,
                },
                0,
            )
            .unwrap();
            terminal.feed("界AB".as_bytes());
            terminal.feed(format!("\x1b[{erase_column}G\x1b[X\x1b[4G").as_bytes());
            let rows = project_cells(&terminal);
            let a_column: u8 = rows[0]
                .iter()
                .take_while(|cell| cell.text != "A")
                .map(|cell| cell.columns)
                .sum();
            let cursor_column: u8 = rows[0]
                .iter()
                .take_while(|cell| cell.cursor.is_none())
                .map(|cell| cell.columns)
                .sum();
            assert_eq!(a_column, 2, "erased source column {erase_column}");
            assert_eq!(cursor_column, 3, "erased source column {erase_column}");
            assert_eq!(rows[0].iter().map(|cell| cell.columns).sum::<u8>(), 8);
        }
    }

    #[test]
    fn faint_is_applied_to_the_foreground_before_inverse_swaps_colors() {
        let mut terminal = Terminal::new(
            TerminalSize {
                columns: 8,
                rows: 2,
            },
            0,
        )
        .unwrap();
        terminal.feed(b"\x1b[38;2;150;120;90m\x1b[48;2;60;90;120m\x1b[2;7mA");
        let rows = project_cells(&terminal);
        assert_eq!(rows[0][0].foreground, 0x3c5a78);
        assert_eq!(rows[0][0].background, 0x64503c);
    }
}
