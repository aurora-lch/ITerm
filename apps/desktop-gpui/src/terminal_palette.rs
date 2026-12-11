use crate::theme::ThemePreference;
use gpui_kit::{
    App,
    component::{ActiveTheme, ThemeMode},
};
use terminal_alacritty::{Color, Colors, NamedColor, Rgb};

pub(super) struct TerminalPalette {
    pub foreground: u32,
    pub background: u32,
    pub cursor: u32,
    pub selection_foreground: u32,
    pub selection_background: u32,
    pub composition_background: u32,
    dim_target: u32,
    ansi: [u32; 16],
}

pub(super) static DARK: TerminalPalette = TerminalPalette {
    foreground: 0xedf0fa,
    background: 0x0c1424,
    cursor: 0xaea2ff,
    selection_foreground: 0xffffff,
    selection_background: 0x443d78,
    composition_background: 0x292944,
    dim_target: 0x000000,
    ansi: [
        0x24273a, 0xed8796, 0x8fd49f, 0xe9c481, 0xa59aff, 0xd4a2f5, 0x8bd5ca, 0xcad3f5, 0x6e738d,
        0xf5a9b8, 0xb8e6a7, 0xf5e0b5, 0xa6bff7, 0xd4b8fa, 0xa5e3d9, 0xffffff,
    ],
};

static LIGHT: TerminalPalette = TerminalPalette {
    foreground: 0x202139,
    background: 0xfcfcff,
    cursor: 0x5545cb,
    selection_foreground: 0x231e43,
    selection_background: 0xd9d3fa,
    composition_background: 0xeae7f5,
    dim_target: 0xfcfcff,
    ansi: [
        0x141821, 0xa52736, 0x246739, 0x775600, 0x473cbb, 0x773f8d, 0x17616c, 0xcdd4e0, 0x535b69,
        0xc12742, 0x227441, 0x886000, 0x5849c8, 0x943e9a, 0x0a707a, 0xffffff,
    ],
};

static NORD: TerminalPalette = TerminalPalette {
    foreground: 0xd8dee9,
    background: 0x2e3440,
    cursor: 0xeceff4,
    selection_foreground: 0xeceff4,
    selection_background: 0x4c566a,
    composition_background: 0x434c5e,
    dim_target: 0x2e3440,
    ansi: [
        0x3b4252, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x88c0d0, 0xe5e9f0, 0x4c566a,
        0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x8fbcbb, 0xeceff4,
    ],
};

fn pack(color: Rgb) -> u32 {
    (u32::from(color.r) << 16) | (u32::from(color.g) << 8) | u32::from(color.b)
}

impl TerminalPalette {
    pub(super) fn active(cx: &App) -> &'static Self {
        if ThemePreference::current(cx) == ThemePreference::Nord {
            return &NORD;
        }
        match cx.theme().mode {
            ThemeMode::Light => &LIGHT,
            ThemeMode::Dark => &DARK,
        }
    }

    pub(super) fn dim(&self, color: u32) -> u32 {
        let component = |shift: u32| -> u32 {
            (((color >> shift) & 0xff) * 2 + ((self.dim_target >> shift) & 0xff)) / 3
        };
        (component(16) << 16) | (component(8) << 8) | component(0)
    }

    pub(super) fn resolve(&self, color: Color, colors: &Colors) -> u32 {
        match color {
            Color::Spec(color) => pack(color),
            Color::Indexed(index) => {
                colors[usize::from(index)]
                    .map(pack)
                    .unwrap_or_else(|| match index {
                        0..=15 => self.ansi[usize::from(index)],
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
                NamedColor::Foreground | NamedColor::BrightForeground => self.foreground,
                NamedColor::Background => self.background,
                NamedColor::Cursor => self.cursor,
                NamedColor::DimForeground => self.dim(self.foreground),
                _ if (named as usize) < 16 => self.ansi[named as usize],
                _ => self.dim(self.ansi[named as usize - NamedColor::DimBlack as usize]),
            }),
        }
    }

    pub(super) fn query_color(&self, index: usize, colors: &Colors) -> Rgb {
        let requested = if index <= 255 {
            Color::Indexed(index as u8)
        } else if index == NamedColor::Background as usize {
            Color::Named(NamedColor::Background)
        } else if index == NamedColor::Cursor as usize {
            Color::Named(NamedColor::Cursor)
        } else {
            Color::Named(NamedColor::Foreground)
        };
        let color = self.resolve(requested, colors);
        Rgb {
            r: (color >> 16) as u8,
            g: (color >> 8) as u8,
            b: color as u8,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_and_extended_colors_are_independent_of_theme() {
        let override_rgb = Rgb {
            r: 18,
            g: 52,
            b: 86,
        };
        let mut colors = Colors::default();
        colors[NamedColor::Red] = Some(override_rgb);
        for palette in [&LIGHT, &DARK, &NORD] {
            for (color, expected) in [
                (Color::Spec(override_rgb), 0x123456),
                (Color::Named(NamedColor::Red), 0x123456),
                (Color::Indexed(1), 0x123456),
                (Color::Indexed(16), 0x000000),
                (Color::Indexed(21), 0x0000ff),
                (Color::Indexed(231), 0xffffff),
                (Color::Indexed(232), 0x080808),
                (Color::Indexed(255), 0xeeeeee),
            ] {
                assert_eq!(palette.resolve(color, &colors), expected);
            }
            assert_eq!(palette.query_color(1, &colors), override_rgb);
        }
    }
}
