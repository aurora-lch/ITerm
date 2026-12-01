//! Desktop-owned terminal model shared by the background parser and the UI.

use alacritty_terminal::sync::FairMutex;
use async_channel::Sender;
use gpui_kit::component::ThemeMode;
use std::{
    ops::{Deref, DerefMut},
    sync::Arc,
    time::Instant,
};
use terminal_alacritty::{Event, Terminal, TerminalSize, WindowSize};

use crate::terminal_palette::TerminalPalette;

pub const OUTPUT_CHUNK_SIZE: usize = 64 * 1024;
pub type SharedTerminal = Arc<FairMutex<TerminalModel>>;

pub struct TerminalModel {
    terminal: Terminal,
    title_directory: Option<String>,
    pub theme_mode: ThemeMode,
    pub cell_width: u16,
    pub cell_height: u16,
    // Titles are display state, just like cells: retain only the latest value.
    pub title: Option<String>,
}

impl Deref for TerminalModel {
    type Target = Terminal;
    fn deref(&self) -> &Terminal {
        &self.terminal
    }
}

impl DerefMut for TerminalModel {
    fn deref_mut(&mut self) -> &mut Terminal {
        &mut self.terminal
    }
}

impl TerminalModel {
    pub fn sftp_directory(&self) -> Option<String> {
        self.directory_uri()
            .and_then(iterm_files::osc7_directory)
            .or_else(|| directory_from_prompt(&self.cursor_line_text()?))
            .or_else(|| self.title_directory.clone())
    }

    pub fn palette(&self) -> &'static TerminalPalette {
        TerminalPalette::for_mode(self.theme_mode)
    }

    pub fn shared(size: TerminalSize, theme_mode: ThemeMode) -> SharedTerminal {
        Arc::new(FairMutex::new(Self {
            terminal: Terminal::new(size, 10_000).expect("valid terminal size"),
            title_directory: None,
            theme_mode,
            cell_width: 8,
            cell_height: 20,
            title: None,
        }))
    }
}

#[cfg(test)]
pub fn new_terminal(size: TerminalSize) -> SharedTerminal {
    TerminalModel::shared(size, ThemeMode::Dark)
}

pub struct TerminalOutput {
    model: SharedTerminal,
    redraws: Sender<()>,
}

impl TerminalOutput {
    pub fn new(model: SharedTerminal, redraws: Sender<()>) -> Self {
        Self { model, redraws }
    }

    /// The caller splits SSH payloads before acquiring the fair terminal lock.
    /// No guard or borrowed grid survives this call, especially across awaits.
    pub fn feed_chunk(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        assert!(bytes.len() <= OUTPUT_CHUNK_SIZE);
        let replies = {
            let mut model = self.model.lock();
            model.feed(bytes);
            Self::host_events(&mut model)
        };
        self.invalidate();
        replies
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.model.lock().synchronized_update_deadline()
    }

    pub fn expire(&mut self, now: Instant) -> Vec<Vec<u8>> {
        let replies = {
            let mut model = self.model.lock();
            if !model.expire_synchronized_update(now) {
                return Vec::new();
            }
            Self::host_events(&mut model)
        };
        self.invalidate();
        replies
    }

    pub fn finish(&mut self) -> Vec<Vec<u8>> {
        let replies = {
            let mut model = self.model.lock();
            if let Some(deadline) = model.synchronized_update_deadline() {
                // At EOF, flush the pending frame without waiting for its deadline.
                model.expire_synchronized_update(deadline);
            }
            Self::host_events(&mut model)
        };
        self.invalidate();
        replies
    }

    fn invalidate(&self) {
        // Only redundant invalidations can be dropped. Raw bytes never enter
        // this queue, and parsing never waits for the frontend to acknowledge it.
        let _ = self.redraws.try_send(());
    }

    fn host_events(model: &mut TerminalModel) -> Vec<Vec<u8>> {
        let mut replies = Vec::new();
        for event in model.take_events() {
            match event {
                Event::PtyWrite(text) => replies.push(text.into_bytes()),
                Event::TextAreaSizeRequest(format) => {
                    let size = model.size();
                    replies.push(
                        format(WindowSize {
                            num_lines: size.rows,
                            num_cols: size.columns,
                            cell_width: model.cell_width,
                            cell_height: model.cell_height,
                        })
                        .into_bytes(),
                    );
                }
                Event::ColorRequest(index, format) => {
                    let color = model.palette().query_color(index, model.content().colors);
                    replies.push(format(color).into_bytes());
                }
                Event::Title(title) => {
                    model.title_directory = directory_from_shell_title(&title);
                    model.title = Some(
                        title
                            .chars()
                            .filter(|c| !c.is_control())
                            .take(160)
                            .collect(),
                    )
                }
                Event::ResetTitle => model.title_directory = None,
                _ => {}
            }
        }
        replies
    }
}

fn directory_from_prompt(line: &str) -> Option<String> {
    let prompt = line.trim_end_matches(' ').strip_suffix(['$', '#', '%'])?;
    // Reject a command line whose last argument happens to end in a prompt marker.
    if ["$ ", "# ", "% "]
        .iter()
        .any(|marker| prompt.contains(marker))
    {
        return None;
    }
    directory_from_shell_title(prompt)
}

/// Debian and Ubuntu Bash prompts publish "user@host: cwd" as the xterm title.
/// Only use its path. The SSH session already identifies the SFTP endpoint.
fn directory_from_shell_title(title: &str) -> Option<String> {
    let (identity, directory) = title.split_once(':')?;
    let (user, host) = identity.split_once('@')?;
    let valid_name = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    if !valid_name(user) || !valid_name(host) {
        return None;
    }
    let directory = directory.trim_start_matches(' ');
    if directory.is_empty()
        || directory.len() > 16 * 1024
        || directory.chars().any(char::is_control)
        || directory
            .split('/')
            .any(|part| matches!(part, "." | ".." | "..." | "…"))
    {
        return None;
    }
    if directory == "~" {
        return Some(".".into());
    }
    if let Some(relative) = directory.strip_prefix("~/") {
        return Some(format!("./{relative}"));
    }
    directory.starts_with('/').then(|| directory.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use terminal_alacritty::{Color, NamedColor};

    fn output() -> (TerminalOutput, async_channel::Receiver<()>) {
        let (tx, rx) = async_channel::bounded(1);
        (
            TerminalOutput::new(
                new_terminal(TerminalSize {
                    columns: 80,
                    rows: 24,
                }),
                tx,
            ),
            rx,
        )
    }

    fn text(model: &SharedTerminal) -> String {
        model
            .lock()
            .content()
            .display_iter
            .map(|cell| cell.c)
            .collect()
    }

    #[test]
    fn sftp_uses_the_live_shell_prompt_when_no_directory_is_reported() {
        let (mut output, _) = output();
        let path = format!("/var/{}/中文  日志", "long".repeat(22));
        let prompt = format!("\x1b[32muser@host\x1b[0m:{path}$ ");
        output.feed_chunk(prompt.as_bytes());
        assert_eq!(
            output.model.lock().sftp_directory().as_deref(),
            Some(path.as_str())
        );
        output.feed_chunk(b"echo $");
        assert_eq!(output.model.lock().sftp_directory(), None);
        output.feed_chunk(b"\r\nuser@host:~/logs# ");
        assert_eq!(
            output.model.lock().sftp_directory().as_deref(),
            Some("./logs")
        );
        output.feed_chunk(b"\x1b[?1049huser@host:/unrelated$ ");
        assert_eq!(output.model.lock().sftp_directory(), None);
    }

    #[test]
    fn unread_redraws_do_not_stop_fragmented_output_or_lose_bytes() {
        let (mut output, redraws) = output();
        for byte in "\x1b[31m界e\u{301}\x1b[0m".as_bytes() {
            assert!(output.feed_chunk(&[*byte]).is_empty());
        }
        assert_eq!(redraws.len(), 1);
        let model = output.model.lock();
        let mut cells = model.content().display_iter;
        let cell = cells.next().unwrap();
        assert_eq!(cell.c, '界');
        assert_eq!(cell.fg, Color::Named(NamedColor::Red));
        let combining = cells.nth(1).unwrap();
        assert_eq!(combining.c, 'e');
        assert_eq!(combining.zerowidth(), Some(['\u{301}'].as_slice()));
    }

    #[test]
    fn replies_and_latest_title_do_not_depend_on_ui_consumption() {
        let (mut output, redraws) = output();
        assert!(output.feed_chunk(b"\x1b]2;old\x07").is_empty());
        let replies = output.feed_chunk(b"\x1b]2;new\x07\x1b[6n\x1b[18t");
        assert_eq!(replies, [b"\x1b[1;1R".to_vec(), b"\x1b[8;24;80t".to_vec()]);
        assert_eq!(output.model.lock().title.as_deref(), Some("new"));
        assert_eq!(redraws.len(), 1);
    }

    #[test]
    fn idle_synchronized_update_flushes_without_a_ui_timer() {
        let (mut output, redraws) = output();
        output.feed_chunk(b"\x1b[?2026hfinished\x1b[6n");
        let deadline = output.deadline().expect("synchronized frame deadline");
        while redraws.try_recv().is_ok() {}
        let replies = output.expire(deadline);
        assert!(text(&output.model).contains("finished"));
        assert_eq!(replies, [b"\x1b[1;9R".to_vec()]);
        assert_eq!(redraws.len(), 1);
        assert!(output.deadline().is_none());
    }

    #[test]
    fn closing_output_commits_the_last_synchronized_frame() {
        let (mut output, redraws) = output();
        assert!(output.feed_chunk(b"\x1b[?2026hlast\x1b[6n").is_empty());
        redraws.try_recv().unwrap();

        assert_eq!(output.finish(), [b"\x1b[1;5R".to_vec()]);
        assert!(text(&output.model).contains("last"));
        assert!(output.deadline().is_none());
        assert_eq!(redraws.len(), 1);
    }

    #[test]
    #[ignore = "manual byte-stream throughput measurement"]
    fn fragmented_output_throughput() {
        let (mut output, redraws) = output();
        let chunk = b"\x1b[32m0123456789abcdef\x1b[0m log\r\n";
        let iterations = 16 * 1024 * 1024 / chunk.len();
        let start = Instant::now();
        for _ in 0..iterations {
            output.feed_chunk(chunk);
        }
        let elapsed = start.elapsed();
        assert_eq!(redraws.len(), 1);
        assert_eq!(output.model.lock().history_size(), 10_000);
        assert!(text(&output.model).contains("0123456789abcdef log"));
        eprintln!(
            "{} bytes / {} packets in {:.3}s: {:.2} MiB/s, {:.0} packets/s (UI not consuming)",
            iterations * chunk.len(),
            iterations,
            elapsed.as_secs_f64(),
            (iterations * chunk.len()) as f64 / 1048576. / elapsed.as_secs_f64(),
            iterations as f64 / elapsed.as_secs_f64()
        );
    }
}
