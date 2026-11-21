use std::{ops::Range, rc::Rc, sync::Arc};

use gpui_kit::component::ActiveTheme;
use gpui_kit::{
    App, BorderStyle, Bounds, Canvas, ContentMask, Font, FontFeatures, Pixels, StrikethroughStyle,
    TextAlign, TextRun, UnderlineStyle, Window, canvas, fill, font, outline, point, prelude::*, px,
    rgb, size,
};
use terminal_alacritty::{
    Color, Colors, CursorShape, Flags, NamedColor, RenderableContent, Rgb, Terminal,
    point_to_viewport,
};

pub(super) const FOREGROUND: u32 = 0xe4e7ef;
pub(super) const BACKGROUND: u32 = 0x15181e;
pub(super) const COMPOSITION_BACKGROUND: u32 = 0x282d40;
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

struct DisplayCell<'a> {
    character: Option<char>,
    combining: &'a [char],
    column: usize,
    columns: u8,
    foreground: u32,
    background: u32,
    flags: Flags,
    cursor: Option<CursorShape>,
}

fn display_cells(content: RenderableContent<'_>) -> impl Iterator<Item = (usize, DisplayCell<'_>)> {
    let mut cells = content.display_iter.peekable();
    std::iter::from_fn(move || {
        let indexed = cells.next()?;
        // ECH can erase one half of a wide glyph. Consume the spacer only when
        // it belongs to this lead; otherwise the next cell keeps its own column.
        let paired_lead = indexed.flags.contains(Flags::WIDE_CHAR)
            && cells
                .next_if(|next| {
                    next.flags.contains(Flags::WIDE_CHAR_SPACER)
                        && next.point.line == indexed.point.line
                        && next.point.column.0 == indexed.point.column.0 + 1
                })
                .is_some();
        let point = point_to_viewport(content.display_offset, indexed.point)?;
        let visible = !indexed
            .flags
            .intersects(Flags::HIDDEN | Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER);
        let mut foreground = resolve_color(indexed.fg, content.colors);
        let mut background = resolve_color(indexed.bg, content.colors);
        if indexed.flags.contains(Flags::DIM) {
            foreground = dim(foreground);
        }
        if indexed.flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut foreground, &mut background);
        }
        if content.selection.is_some_and(|range| {
            range.contains_cell(&indexed, content.cursor.point, content.cursor.shape)
        }) {
            background = SELECTION_BACKGROUND;
            foreground = 0xffffff;
        }
        let cursor = (indexed.point == content.cursor.point
            && content.cursor.shape != CursorShape::Hidden)
            .then_some(content.cursor.shape);
        Some((
            point.line,
            DisplayCell {
                character: visible.then_some(indexed.c),
                combining: indexed.cell.zerowidth().unwrap_or_default(),
                column: point.column.0,
                columns: if paired_lead { 2 } else { 1 },
                foreground,
                background,
                flags: indexed.flags,
                cursor,
            },
        ))
    })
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

struct TextSpan {
    columns: Range<usize>,
    text: String,
    foreground: u32,
    flags: Flags,
    // None keeps a complex cluster anchored at its own grid position.
    cell_width: Option<u8>,
}

#[derive(Default)]
struct PaintRow {
    text: Vec<TextSpan>,
    backgrounds: Vec<(Range<usize>, u32)>,
    cursor: Option<(Range<usize>, CursorShape)>,
}

impl PaintRow {
    fn push(&mut self, cell: DisplayCell<'_>, cursor_color: u32) {
        let columns = cell.column..cell.column + usize::from(cell.columns);
        let (foreground, background) = if cell.cursor == Some(CursorShape::Block) {
            (cell.background, cursor_color)
        } else {
            (cell.foreground, cell.background)
        };
        if background != BACKGROUND {
            if let Some((prev, color)) = self.backgrounds.last_mut()
                && *color == background
                && prev.end == columns.start
            {
                prev.end = columns.end;
            } else {
                self.backgrounds.push((columns.clone(), background));
            }
        }
        if let Some(
            shape @ (CursorShape::Beam | CursorShape::Underline | CursorShape::HollowBlock),
        ) = cell.cursor
        {
            self.cursor = Some((columns.clone(), shape));
        }
        let Some(ch) = cell.character else { return };
        let decorations = Flags::ALL_UNDERLINES | Flags::STRIKEOUT;
        let flags = cell.flags & (decorations | Flags::BOLD | Flags::ITALIC);
        if ch.is_whitespace() && cell.combining.is_empty() && !flags.intersects(decorations) {
            return;
        }

        // Batch simple cells of equal advance. Anchor combining sequences and
        // single-column non-ASCII cells individually to preserve terminal order
        // for bidirectional scripts and font fallback.
        let cell_width = (cell.combining.is_empty() && (ch.is_ascii() || cell.columns == 2))
            .then_some(cell.columns);
        if let Some(run) = self.text.last_mut()
            && cell_width.is_some()
            && run.cell_width == cell_width
            && run.foreground == foreground
            && run.flags == flags
            && (run.columns.end == columns.start
                || (cell_width == Some(1) && !flags.intersects(decorations)))
        {
            run.text
                .extend(std::iter::repeat_n(' ', columns.start - run.columns.end));
            run.text.push(ch);
            run.columns.end = columns.end;
        } else {
            let mut text = String::from(ch);
            text.extend(cell.combining);
            self.text.push(TextSpan {
                columns,
                text,
                foreground,
                flags,
                cell_width,
            });
        }
    }
}

fn paint_rows(terminal: &Terminal) -> (Vec<PaintRow>, u32) {
    let content = terminal.content();
    let cursor_color = resolve_color(Color::Named(NamedColor::Cursor), content.colors);
    let mut rows: Vec<_> = (0..terminal.size().rows)
        .map(|_| PaintRow::default())
        .collect();
    for (row, cell) in display_cells(content) {
        rows[row].push(cell, cursor_color);
    }
    (rows, cursor_color)
}

/// The visible rows already projected for painting. Holding this display list
/// across a drag also handles a platform-requested full window repaint.
pub(super) struct GridFrame {
    rows: Vec<PaintRow>,
    metrics: CellMetrics,
    cursor_color: u32,
    base_font: Font,
    pub(super) cursor_position: gpui_kit::Point<Pixels>,
    pub(super) history: usize,
    pub(super) offset: usize,
}

impl GridFrame {
    pub(super) fn new(terminal: &Terminal, metrics: CellMetrics, cx: &App) -> Self {
        let (rows, cursor_color) = paint_rows(terminal);
        let content = terminal.content();
        let cursor = content.cursor.point;
        let mut base_font = font(cx.theme().mono_font_family.clone());
        // Ligatures would change the number of grid columns occupied by a run.
        base_font.features = FontFeatures(Arc::new(
            ["liga", "clig", "calt"]
                .map(|tag| (tag.to_owned(), 0))
                .into(),
        ));
        Self {
            rows,
            cursor_color,
            metrics,
            base_font,
            cursor_position: point(
                px(cursor.column.0 as f32 * metrics.width),
                px(cursor.line.0.max(0) as f32 * metrics.height),
            ),
            history: terminal.history_size(),
            offset: content.display_offset,
        }
    }

    pub(super) fn row_count(&self) -> usize {
        self.rows.len()
    }

    pub(super) fn canvas(self: &Rc<Self>) -> Canvas<()> {
        let frame = self.clone();
        let metrics = self.metrics;
        let cursor_color = rgb(self.cursor_color);
        canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                for (row_index, row) in frame.rows.iter().enumerate() {
                    let row_origin =
                        bounds.origin + point(px(0.), px(metrics.height * row_index as f32));
                    let cell_bounds = |cols: &Range<usize>| {
                        Bounds::new(
                            row_origin + point(px(metrics.width * cols.start as f32), px(0.)),
                            size(px(metrics.width * cols.len() as f32), px(metrics.height)),
                        )
                    };
                    for (columns, color) in &row.backgrounds {
                        window.paint_quad(fill(cell_bounds(columns), rgb(*color)));
                    }
                    for span in &row.text {
                        let bounds = cell_bounds(&span.columns);
                        span.paint(bounds, metrics, &frame.base_font, window, cx);
                    }
                    if let Some((columns, shape)) = &row.cursor {
                        let mut bounds = cell_bounds(columns);
                        let quad = match shape {
                            CursorShape::Beam => {
                                bounds.size.width = px(2.);
                                fill(bounds, cursor_color)
                            }
                            CursorShape::Underline => {
                                bounds.origin.y = bounds.bottom() - px(2.);
                                bounds.size.height = px(2.);
                                fill(bounds, cursor_color)
                            }
                            CursorShape::HollowBlock => {
                                outline(bounds, cursor_color, BorderStyle::Solid)
                            }
                            _ => unreachable!("only non-block cursor shapes need an overlay"),
                        };
                        window.paint_quad(quad);
                    }
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }
}

impl TextSpan {
    fn paint(
        &self,
        bounds: Bounds<Pixels>,
        metrics: CellMetrics,
        base_font: &Font,
        window: &mut Window,
        cx: &mut App,
    ) {
        let mut font = base_font.clone();
        if self.flags.contains(Flags::BOLD) {
            font = font.bold();
        }
        if self.flags.contains(Flags::ITALIC) {
            font = font.italic();
        }
        let style = TextRun {
            len: self.text.len(),
            font,
            color: rgb(self.foreground).into(),
            background_color: None,
            underline: self
                .flags
                .intersects(Flags::ALL_UNDERLINES)
                .then(|| UnderlineStyle {
                    thickness: px(1.),
                    ..Default::default()
                }),
            strikethrough: self
                .flags
                .contains(Flags::STRIKEOUT)
                .then(|| StrikethroughStyle {
                    thickness: px(1.),
                    ..Default::default()
                }),
        };
        let line = window.text_system().shape_line(
            self.text.as_str().into(),
            px(14.),
            &[style],
            self.cell_width.map(|w| px(f32::from(w) * metrics.width)),
        );
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            let _ = line.paint(
                bounds.origin,
                bounds.size.height,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{DisplayCell, demo_terminal, display_cells, resolve_color};
    use terminal_alacritty::{
        Color, Colors, CursorShape, NamedColor, Rgb, Scroll, Terminal, TerminalSize,
    };

    fn project_cells(terminal: &Terminal) -> Vec<Vec<DisplayCell<'_>>> {
        let mut rows: Vec<Vec<_>> = (0..terminal.size().rows).map(|_| Vec::new()).collect();
        for (row, cell) in display_cells(terminal.content()) {
            rows[row].push(cell);
        }
        rows
    }

    impl DisplayCell<'_> {
        fn text(&self) -> String {
            self.character
                .into_iter()
                .flat_map(|ch| std::iter::once(ch).chain(self.combining.iter().copied()))
                .collect()
        }
    }

    #[test]
    fn demo_output_is_parsed_and_progress_is_overwritten() {
        let terminal = demo_terminal();
        let rows: Vec<_> = project_cells(&terminal)
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|cell| cell.text())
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
    fn canvas_batches_text_without_losing_terminal_columns_or_styles() {
        let mut term = Terminal::new(
            TerminalSize {
                columns: 24,
                rows: 2,
            },
            0,
        )
        .unwrap();
        term.feed("log ok\x1b[31;44mERR \x1b[0m界面e\u{301}!".as_bytes());
        let (rows, _) = super::paint_rows(&term);
        let row = &rows[0];
        let spans: Vec<_> = row
            .text
            .iter()
            .map(|run| (run.columns.clone(), run.text.as_str()))
            .collect();
        assert_eq!(
            spans,
            [
                (0..6, "log ok"),
                (6..9, "ERR"),
                (10..14, "界面"),
                (14..15, "e\u{301}"),
                (15..16, "!"),
            ]
        );
        assert_eq!(row.text[1].foreground, 0xed8796);
        assert_eq!(
            row.backgrounds,
            [(6..10, 0x8aadf4), (16..17, super::CURSOR)]
        );
        assert!(rows[1].text.is_empty());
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
        assert_eq!(rows[0][1].text(), "界");
        assert_eq!(rows[0][1].columns, 2);
        assert_eq!(rows[0][2].text(), "e\u{301}");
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
        assert_eq!(rows[0][1].text(), "");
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
        assert_eq!(rows[0][1].text(), "界");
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
        assert_eq!(rows[0][0].text(), "a");
        assert_eq!(rows[1][0].text(), "b");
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
                .take_while(|cell| cell.text() != "A")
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
