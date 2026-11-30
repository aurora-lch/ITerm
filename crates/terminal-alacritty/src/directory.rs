//! Alacritty 0.26 consumes OSC 7 without producing a host event. Observe only
//! that sequence alongside its parser, retaining no other terminal output.

const MAX_URI_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Default, PartialEq)]
enum State {
    #[default]
    Ground,
    Escape,
    Osc,
    Seven,
    Uri,
    Terminator,
}

#[derive(Default)]
pub(super) struct DirectoryReport {
    state: State,
    bytes: Vec<u8>,
    pub(super) uri: Option<String>,
}

impl DirectoryReport {
    pub(super) fn feed(&mut self, bytes: &[u8]) {
        use State::*;
        if self.state == Ground && !bytes.contains(&0x1b) {
            return;
        }
        for &byte in bytes {
            self.state = match (self.state, byte) {
                (Uri, 0x07) | (Terminator, b'\\') => {
                    self.uri = (self.bytes.len() <= MAX_URI_BYTES)
                        .then(|| std::str::from_utf8(&self.bytes).ok())
                        .flatten()
                        .map(str::to_owned);
                    Ground
                }
                (Uri, 0x1b) => Terminator,
                (_, 0x1b) => Escape,
                (Escape | Terminator, b']') => Osc,
                (Osc, b'7') => Seven,
                (Seven, b';') => {
                    self.bytes.clear();
                    Uri
                }
                (Uri, 0x18 | 0x1a) => Ground, // CAN or SUB cancels the sequence.
                (Uri, _) => {
                    // One extra byte marks the entire report as oversized.
                    if self.bytes.len() <= MAX_URI_BYTES {
                        self.bytes.push(byte);
                    }
                    Uri
                }
                _ => Ground,
            }
        }
    }
}
