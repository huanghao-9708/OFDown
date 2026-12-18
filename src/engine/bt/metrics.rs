//! Live BT throughput and verified progress have different clocks. Count only
//! bytes from the current session here. A local recheck is never network input.
use crate::{BtActivity, BtStats};
use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};

pub(super) const POLL: Duration = Duration::from_millis(300);
const WINDOW: Duration = Duration::from_secs(4);

/// The chart is backed by the same four-second measurement as the speed label.
/// Align slots to monotonic time so irregular UI updates cannot stretch history.
pub(super) struct Trend {
    start: Instant,
    slot: u64,
}

impl Trend {
    pub fn new(start: Instant) -> Self {
        Self { start, slot: 0 }
    }
    pub fn sample(&mut self, bt: &mut BtStats, now: Instant, last: Instant, rate: f64) {
        bt.idle_seconds = now.duration_since(last).as_secs() as u32;
        bt.activity = if rate > 0. {
            BtActivity::Receiving
        } else if bt.connected_peers > 0 {
            BtActivity::Waiting
        } else if bt.connecting_peers > 0 {
            BtActivity::Connecting
        } else {
            BtActivity::Searching
        };
        let slot = now.duration_since(self.start).as_secs() / 2;
        let len = bt.recent_bps.len();
        let advance = (slot - self.slot).min(len as u64) as usize;
        if advance > 0 {
            bt.recent_bps.rotate_left(advance);
            bt.recent_bps[len - advance..].fill(0);
            self.slot = slot;
        }
        bt.recent_bps[len - 1] = rate.round() as u32;
        bt.sample_count = (slot + 1).min(len as u64) as u8;
    }
}

pub(super) struct Throughput {
    samples: VecDeque<(Instant, u64)>,
    pub last_received: Instant,
}

impl Throughput {
    pub fn new(now: Instant) -> Self {
        Self {
            samples: VecDeque::from([(now, 0)]),
            last_received: now,
        }
    }

    /// Return new payload for rate limiting and the windowed bytes per second.
    pub fn observe(&mut self, now: Instant, total: u64) -> (u64, f64) {
        let (at, previous) = *self.samples.back().unwrap();
        if total < previous {
            // A new counter epoch must not turn previously received data into a burst.
            self.samples.clear();
            self.samples.push_back((now, total));
            self.last_received = now;
            return (0, 0.);
        }
        let delta = total - previous;
        if delta != 0 {
            self.last_received = now;
        }
        if at == now {
            self.samples.back_mut().unwrap().1 = total;
        } else {
            self.samples.push_back((now, total));
        }
        // Keep one sample just outside the window so an irregular tick can
        // interpolate the exact boundary instead of dropping an entire chunk.
        while self.samples.len() > 1 && now.duration_since(self.samples[1].0) >= WINDOW {
            self.samples.pop_front();
        }
        let (first, base) = self.samples[0];
        let elapsed = now.duration_since(first);
        let mut bytes = (total - base) as f64;
        if elapsed > WINDOW {
            let (next, count) = self.samples[1];
            bytes -= (count - base) as f64 * (elapsed - WINDOW).as_secs_f64()
                / next.duration_since(first).as_secs_f64();
        }
        // Do not extrapolate the first (often bursty) 300 ms to a whole
        // second. Start with a one-second denominator, then use actual time.
        let seconds = elapsed.clamp(Duration::from_secs(1), WINDOW).as_secs_f64();
        (delta, bytes.max(0.) / seconds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chart_rolls_by_elapsed_seconds_and_distinguishes_idle_states() {
        let t = Instant::now();
        let mut trend = Trend::new(t);
        let mut stats = BtStats::default();
        let sec = |n| t + Duration::from_secs(n);
        trend.sample(&mut stats, t, t, 0.);
        assert_eq!(stats.activity, BtActivity::Searching);
        stats.connecting_peers = 1;
        trend.sample(&mut stats, sec(1), t, 0.);
        assert_eq!(
            (stats.activity, stats.sample_count),
            (BtActivity::Connecting, 1)
        );
        stats.connected_peers = 1;
        trend.sample(&mut stats, sec(2), sec(2), 123.);
        assert_eq!(stats.activity, BtActivity::Receiving);
        trend.sample(&mut stats, sec(8), sec(2), 0.);
        assert_eq!(stats.idle_seconds, 6);
        assert_eq!(stats.activity, BtActivity::Waiting);
        assert_eq!(&stats.recent_bps[26..], &[123, 0, 0, 0]);
        trend.sample(&mut stats, sec(62), sec(62), 321.);
        assert_eq!(stats.sample_count, 30);
        assert_eq!(stats.recent_bps.iter().sum::<u32>(), 321);
        trend.sample(&mut stats, sec(130), sec(62), 0.);
        assert_eq!(stats.recent_bps, [0; 30]);
    }

    #[test]
    fn steady_payload_is_independent_of_piece_boundaries() {
        let start = Instant::now();
        let mut meter = Throughput::new(start);
        let mut total = 0;
        let mut elapsed = 0;
        // 500 KiB/s for more than two 4 MiB pieces, with non-uniform ticks.
        for ms in [300, 325, 417, 303, 341, 370].into_iter().cycle().take(65) {
            elapsed += ms;
            total += ms * 512;
            let (delta, rate) = meter.observe(start + Duration::from_millis(elapsed), total);
            assert_eq!(delta, ms * 512);
            let expected = (total as f64).min(512000.);
            assert!((rate - expected).abs() < 0.01, "{rate}");
            assert!(meter.samples.len() <= 16);
        }
    }

    #[test]
    fn initial_burst_is_not_multiplied_by_the_poll_frequency() {
        let t = Instant::now();
        let mut meter = Throughput::new(t);
        let first = 512 * 1024;
        assert_eq!(meter.observe(t + POLL, first), (first, first as f64));
        assert_eq!(meter.observe(t + POLL * 2, first), (0, first as f64));
        assert_eq!(meter.observe(t + POLL * 4, first).0, 0);
    }

    #[test]
    fn real_stall_expires_and_new_counter_never_replays_old_bytes() {
        let t = Instant::now();
        let mut meter = Throughput::new(t);
        let at = |ms| t + Duration::from_millis(ms);
        assert_eq!(meter.observe(at(300), 0), (0, 0.));
        assert_eq!(meter.observe(at(1200), 600000), (600000, 500000.));
        assert!(meter.observe(at(1500), 600000).1 > 0.);
        assert!(meter.observe(at(4900), 600000).1 > 0.);
        assert_eq!(meter.observe(at(5200), 600000), (0, 0.));
        assert_eq!(meter.last_received, at(1200));
        let (delta, rate) = meter.observe(at(5500), 650000);
        assert_eq!((delta, rate), (50000, 12500.));
        assert_eq!(meter.observe(at(6100), 8192), (0, 0.));
        assert_eq!(meter.observe(at(6500), 12288), (4096, 4096.));
    }

    #[test]
    fn only_recent_suppliers_are_active_and_disconnected_peers_are_forgotten() {
        let t = Instant::now();
        let mut peers = Peers::default();
        let pair = |a, b| [("p0".into(), a), ("p1".into(), b)].into_iter();
        assert_eq!(peers.observe(t, pair(8192, 0)), (2, 1));
        assert_eq!(
            peers.observe(t + Duration::from_secs(2), pair(8192, 16384)),
            (2, 2)
        );
        assert_eq!(peers.observe(t + WINDOW, pair(8192, 16384)), (2, 1));
        assert_eq!(peers.observe(t + WINDOW, std::iter::empty()), (0, 0));
        assert!(peers.last.is_empty());
    }
}

/// Count connected peers that supplied data recently. Keep each address only
/// while connected. The UI and local control protocol receive counts only.
#[derive(Default)]
pub(super) struct Peers {
    last: HashMap<String, (u64, Option<Instant>)>,
}

impl Peers {
    pub fn observe(
        &mut self,
        now: Instant,
        live: impl Iterator<Item = (String, u64)>,
    ) -> (u32, u32) {
        let mut active = 0;
        let mut current = HashMap::with_capacity(self.last.len());
        for (id, bytes) in live {
            let (before, last) = self.last.get(&id).copied().unwrap_or_default();
            let latest = if bytes > before {
                Some(now)
            } else if bytes < before {
                None
            } else {
                last
            };
            if latest.is_some_and(|time| now.duration_since(time) < WINDOW) {
                active += 1;
            }
            current.insert(id, (bytes, latest));
        }
        self.last = current;
        (self.last.len() as u32, active)
    }
}
