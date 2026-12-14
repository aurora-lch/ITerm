use iterm_files::TransferRate;
use std::time::Instant;

#[derive(Default)]
pub(super) struct TransferProgress {
    pub(super) bytes: u64,
    pub(super) total: Option<u64>,
    pub(super) rate: TransferRate,
}

impl TransferProgress {
    pub(super) fn report(&mut self, bytes: u64, total: Option<u64>, now: Instant) {
        self.rate.report(bytes, now);
        self.bytes = bytes;
        self.total = total;
    }
}
