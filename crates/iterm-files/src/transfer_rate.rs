use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const WINDOW: Duration = Duration::from_secs(3);
const BUCKET: Duration = Duration::from_millis(250);

/// Payload bytes per second over the most recent three seconds of this attempt.
#[derive(Clone, Default)]
pub struct TransferRate {
    start: Option<Instant>,
    previous: u64,
    // Coalesce packet callbacks into quarter-second buckets. Each timestamp is
    // the last actual byte in the bucket, independent of UI refresh frequency.
    buckets: VecDeque<(Instant, u64)>,
}

impl TransferRate {
    pub fn started(&self) -> bool {
        self.start.is_some()
    }

    pub fn report(&mut self, bytes: u64, now: Instant) {
        if self.start.is_none() || bytes < self.previous {
            self.start = Some(now);
            self.previous = bytes;
            self.buckets.clear();
            return;
        }
        let delta = bytes - self.previous;
        if delta == 0 {
            return;
        }
        self.previous = bytes;
        while self
            .buckets
            .front()
            .is_some_and(|(time, _)| now.duration_since(*time) >= WINDOW)
        {
            self.buckets.pop_front();
        }
        let start = self.start.unwrap();
        let bucket = |time: Instant| time.duration_since(start).as_millis() / BUCKET.as_millis();
        if let Some((time, count)) = self.buckets.back_mut()
            && bucket(*time) == bucket(now)
        {
            *time = now;
            *count += delta;
        } else {
            self.buckets.push_back((now, delta));
        }
    }

    pub fn bytes_per_second(&self, now: Instant) -> u64 {
        let Some(start) = self.start else { return 0 };
        let elapsed = now.duration_since(start).min(WINDOW);
        if elapsed.is_zero() {
            return 0;
        }
        let bytes: u64 = self
            .buckets
            .iter()
            .filter(|(time, _)| now.duration_since(*time) < WINDOW)
            .map(|(_, bytes)| bytes)
            .sum();
        (bytes as f64 / elapsed.as_secs_f64()) as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bursts_survive_empty_refreshes_and_a_real_stall_expires() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut rate = TransferRate::default();
        rate.report(1_000_000, start); // resumed prefix
        assert_eq!(rate.bytes_per_second(at(500)), 0);
        for second in 1..=5 {
            rate.report(1_000_000 + 3000 * second, at(second * 1000));
            assert!(rate.bytes_per_second(at(second * 1000 + 500)) > 0);
        }
        assert_eq!(rate.bytes_per_second(at(5500)), 3000);
        assert_eq!(rate.bytes_per_second(at(7500)), 1000);
        assert_eq!(rate.bytes_per_second(at(8000)), 0);
        rate.report(75, at(8100)); // a newly verified offset starts a new attempt
        assert_eq!(rate.bytes_per_second(at(8200)), 0);
    }
}
