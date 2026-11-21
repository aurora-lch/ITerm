use std::time::Instant;

#[derive(Clone, Copy, Default)]
pub(super) struct TransferProgress {
    pub(super) bytes: u64,
    pub(super) total: Option<u64>,
    pub(super) speed: u64,
    sample: Option<(u64, Instant)>,
}

impl TransferProgress {
    pub(super) fn report(&mut self, bytes: u64, total: Option<u64>, now: Instant) {
        // The first report is the resume offset, before any new data has moved.
        self.sample.get_or_insert((bytes, now));
        self.bytes = bytes;
        self.total = total;
    }

    pub(super) fn started(&self) -> bool {
        self.sample.is_some()
    }

    pub(super) fn sample_speed(&mut self, now: Instant) {
        if let Some((previous, start)) = self.sample {
            let elapsed = now.duration_since(start).as_secs_f64();
            if elapsed > 0. {
                self.speed = (self.bytes.saturating_sub(previous) as f64 / elapsed) as u64;
                self.sample = Some((self.bytes, now));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn rate_counts_only_new_bytes_and_returns_to_zero_when_stalled() {
        let start = Instant::now();
        let mut progress = TransferProgress::default();
        progress.report(8000, Some(20000), start);
        progress.report(9000, Some(20000), start + Duration::from_millis(250));
        progress.sample_speed(start + Duration::from_millis(500));
        assert_eq!(progress.speed, 2000);
        progress.sample_speed(start + Duration::from_secs(1));
        assert_eq!(progress.speed, 0);
    }
}
