use gpui_kit::Keystroke;
use terminal_alacritty::{TermMode, TerminalSize};

/// Only encode control keys here. Printable text belongs to native text input,
/// so keyboard layouts and IME commits are never sent twice.
pub fn encode_key(stroke: &Keystroke, mode: TermMode) -> Option<Vec<u8>> {
    let modifiers = stroke.modifiers;
    if modifiers.platform {
        return None;
    }
    let key = stroke.key.as_str();
    let modifier = 1
        + u8::from(modifiers.shift)
        + 2 * u8::from(modifiers.alt)
        + 4 * u8::from(modifiers.control);
    let cursor = match key {
        "up" => Some('A'),
        "down" => Some('B'),
        "right" => Some('C'),
        "left" => Some('D'),
        "home" => Some('H'),
        "end" => Some('F'),
        _ => None,
    };
    if let Some(suffix) = cursor {
        return Some(
            if modifier > 1 {
                format!("\x1b[1;{modifier}{suffix}")
            } else if mode.contains(TermMode::APP_CURSOR) {
                format!("\x1bO{suffix}")
            } else {
                format!("\x1b[{suffix}")
            }
            .into_bytes(),
        );
    }
    let tilde = match key {
        "insert" => Some(2),
        "delete" => Some(3),
        "pageup" => Some(5),
        "pagedown" => Some(6),
        "f5" => Some(15),
        "f6" => Some(17),
        "f7" => Some(18),
        "f8" => Some(19),
        "f9" => Some(20),
        "f10" => Some(21),
        "f11" => Some(23),
        "f12" => Some(24),
        _ => None,
    };
    if let Some(number) = tilde {
        return Some(
            if modifier > 1 {
                format!("\x1b[{number};{modifier}~")
            } else {
                format!("\x1b[{number}~")
            }
            .into_bytes(),
        );
    }
    if let Some(suffix) = match key {
        "f1" => Some('P'),
        "f2" => Some('Q'),
        "f3" => Some('R'),
        "f4" => Some('S'),
        _ => None,
    } {
        return Some(
            if modifier > 1 {
                format!("\x1b[1;{modifier}{suffix}")
            } else {
                format!("\x1bO{suffix}")
            }
            .into_bytes(),
        );
    }
    if key == "tab" && modifiers.shift {
        return Some(b"\x1b[Z".to_vec());
    }
    let byte = match key {
        "enter" => {
            if mode.contains(TermMode::LINE_FEED_NEW_LINE) {
                return Some(b"\r\n".to_vec());
            } else {
                b'\r'
            }
        }
        "tab" => b'\t',
        "escape" => 0x1b,
        "backspace" => {
            if modifiers.control {
                0x08
            } else {
                0x7f
            }
        }
        "space" | "2" if modifiers.control => 0,
        "3" if modifiers.control => 0x1b,
        "4" if modifiers.control => 0x1c,
        "5" if modifiers.control => 0x1d,
        "6" if modifiers.control => 0x1e,
        "7" | "/" if modifiers.control => 0x1f,
        "8" | "?" if modifiers.control => 0x7f,
        _ if modifiers.control && key.len() == 1 => {
            let byte = key.as_bytes()[0].to_ascii_uppercase();
            if (b'@'..=b'_').contains(&byte) {
                byte & 0x1f
            } else {
                return None;
            }
        }
        _ => return None,
    };
    Some(if modifiers.alt {
        vec![0x1b, byte]
    } else {
        vec![byte]
    })
}

pub fn paste(text: &str, mode: TermMode) -> Vec<u8> {
    if mode.contains(TermMode::BRACKETED_PASTE) {
        // Escape cannot appear in bracketed paste payloads: it could close the
        // bracket early and execute the remaining text as terminal input.
        format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', "")).into_bytes()
    } else {
        text.replace("\r\n", "\n").replace('\n', "\r").into_bytes()
    }
}

pub fn grid_size(width: f32, height: f32, cell_width: f32, cell_height: f32) -> TerminalSize {
    TerminalSize {
        columns: (width / cell_width.max(1.))
            .floor()
            .clamp(2., f32::from(u16::MAX)) as u16,
        rows: (height / cell_height.max(1.))
            .floor()
            .clamp(1., f32::from(u16::MAX)) as u16,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::Keystroke;
    use terminal_alacritty::{TermMode, TerminalSize};

    fn key(value: &'static str, mode: TermMode) -> Option<Vec<u8>> {
        encode_key(&Keystroke::parse(value).unwrap(), mode)
    }

    #[test]
    fn control_keys_do_not_send_printable_text_or_command_shortcuts() {
        assert_eq!(key("ctrl-c", TermMode::empty()), Some(vec![3]));
        assert_eq!(key("ctrl-d", TermMode::empty()), Some(vec![4]));
        assert_eq!(key("ctrl-space", TermMode::empty()), Some(vec![0]));
        assert_eq!(key("enter", TermMode::empty()), Some(b"\r".to_vec()));
        assert_eq!(key("backspace", TermMode::empty()), Some(vec![127]));
        assert_eq!(key("a", TermMode::empty()), None);
        assert_eq!(key("cmd-q", TermMode::empty()), None);
    }

    #[test]
    fn cursor_keys_follow_remote_modes_and_modifiers() {
        assert_eq!(key("up", TermMode::empty()), Some(b"\x1b[A".to_vec()));
        assert_eq!(key("up", TermMode::APP_CURSOR), Some(b"\x1bOA".to_vec()));
        assert_eq!(
            key("ctrl-left", TermMode::APP_CURSOR),
            Some(b"\x1b[1;5D".to_vec())
        );
        assert_eq!(
            key("shift-tab", TermMode::empty()),
            Some(b"\x1b[Z".to_vec())
        );
        assert_eq!(key("delete", TermMode::empty()), Some(b"\x1b[3~".to_vec()));
        assert_eq!(key("f5", TermMode::empty()), Some(b"\x1b[15~".to_vec()));
    }

    #[test]
    fn paste_normalizes_line_endings_and_cannot_inject_bracketed_paste_terminator() {
        assert_eq!(paste("界\r\ne\n", TermMode::empty()), "界\re\r".as_bytes());
        assert_eq!(
            paste("界\x1b[201~\n", TermMode::BRACKETED_PASTE),
            "\x1b[200~界[201~\n\x1b[201~".as_bytes()
        );
    }

    #[test]
    fn grid_uses_measured_cells_and_never_has_zero_dimensions() {
        assert_eq!(
            grid_size(804., 402., 8., 20.),
            TerminalSize {
                columns: 100,
                rows: 20
            }
        );
        assert_eq!(
            grid_size(0., -5., 8., 20.),
            TerminalSize {
                columns: 2,
                rows: 1
            }
        );
    }
}
