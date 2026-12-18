use crate::Result;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct QueueOptions {
    /// Zero follows the total concurrency limit.
    pub bt_jobs: u8,
    pub magnet_probes: u8,
    pub yield_slow: bool,
    pub slow_secs: u16,
    /// Zero detects a gap between payloads, regardless of the smoothed rate.
    pub slow_kib: u32,
}

impl Default for QueueOptions {
    fn default() -> Self {
        Self {
            bt_jobs: 0,
            magnet_probes: 2,
            yield_slow: false,
            slow_secs: 30,
            slow_kib: 0,
        }
    }
}

impl QueueOptions {
    pub fn validate(self) -> Result<()> {
        if self.bt_jobs > 10 || !(1..=10).contains(&self.magnet_probes) {
            return Err("BT 并行数范围 0–10，磁链探测数范围 1–10".into());
        }
        if !(5..=600).contains(&self.slow_secs) || self.slow_kib > 1024 {
            return Err("慢速观察时长范围 5–600 秒，速度阈值范围 0–1024 KiB/s".into());
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RateMode {
    #[default]
    Normal,
    Alternate,
    Schedule,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RateOptions {
    pub mode: RateMode,
    pub alternate_kib: u32,
    pub from_minute: u16,
    pub until_minute: u16,
}

impl Default for RateOptions {
    fn default() -> Self {
        Self {
            mode: RateMode::Normal,
            alternate_kib: 256,
            from_minute: 23 * 60,
            until_minute: 7 * 60,
        }
    }
}

impl RateOptions {
    pub fn validate(self) -> Result<()> {
        if self.alternate_kib > 1_048_576 {
            return Err("备用限速范围 0–1048576 KiB/s".into());
        }
        if self.from_minute >= 1440
            || self.until_minute >= 1440
            || (self.mode == RateMode::Schedule && self.from_minute == self.until_minute)
        {
            return Err("请填写不同的开始与结束时间，使用 HH:MM".into());
        }
        Ok(())
    }

    pub fn uses_alternate(self, local_minute: u16) -> bool {
        match self.mode {
            RateMode::Normal => false,
            RateMode::Alternate => true,
            RateMode::Schedule if self.from_minute <= self.until_minute => {
                (self.from_minute..self.until_minute).contains(&local_minute)
            }
            RateMode::Schedule => {
                local_minute >= self.from_minute || local_minute < self.until_minute
            }
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct BtQueueSignal {
    pub options: QueueOptions,
    pub allow_yield: bool,
}

#[cfg(feature = "bt")]
pub(crate) struct SlowTransfer {
    since: std::time::Instant,
    options: QueueOptions,
}

#[cfg(feature = "bt")]
impl SlowTransfer {
    pub fn new(now: std::time::Instant) -> Self {
        Self {
            since: now,
            options: QueueOptions::default(),
        }
    }

    pub fn observe(
        &mut self,
        now: std::time::Instant,
        opts: QueueOptions,
        limited: bool,
        rate: f64,
        delta: u64,
    ) -> bool {
        if opts != self.options {
            self.options = opts;
            self.since = now;
        }
        let receiving = if opts.slow_kib == 0 {
            delta != 0
        } else {
            rate > f64::from(opts.slow_kib) * 1024.
        };
        if !opts.yield_slow || limited || receiving {
            self.since = now;
            return false;
        }
        now.duration_since(self.since).as_secs() >= u64::from(opts.slow_secs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alternate_rate_window_starts_inclusively_and_can_cross_midnight() {
        let day = RateOptions {
            mode: RateMode::Schedule,
            from_minute: 8 * 60,
            until_minute: 17 * 60,
            ..RateOptions::default()
        };
        assert!(!day.uses_alternate(479));
        assert!(day.uses_alternate(480));
        assert!(day.uses_alternate(1019));
        assert!(!day.uses_alternate(1020));
        let night = RateOptions {
            from_minute: 23 * 60,
            until_minute: 7 * 60,
            ..day
        };
        assert!(night.uses_alternate(0));
        assert!(night.uses_alternate(419));
        assert!(!night.uses_alternate(420));
        assert!(!night.uses_alternate(1379));
        assert!(night.uses_alternate(1380));
        assert!(!RateOptions::default().uses_alternate(0));
        assert!(
            RateOptions {
                mode: RateMode::Alternate,
                ..day
            }
            .uses_alternate(1020)
        );
        assert!(
            RateOptions {
                until_minute: 480,
                ..day
            }
            .validate()
            .is_err()
        );
    }

    #[cfg(feature = "bt")]
    #[test]
    fn slow_transfer_uses_payload_and_restarts_observation_after_limiting() {
        use std::time::{Duration, Instant};
        let origin = Instant::now();
        let t = |sec| origin + Duration::from_secs(sec);
        let options = QueueOptions {
            yield_slow: true,
            slow_secs: 5,
            ..QueueOptions::default()
        };
        let mut meter = SlowTransfer::new(origin);
        assert!(!meter.observe(t(0), options, false, 0., 0));
        assert!(!meter.observe(t(4), options, false, 0., 1));
        assert!(!meter.observe(t(8), options, false, 0., 0));
        assert!(meter.observe(t(9), options, false, 0., 0));
        assert!(!meter.observe(t(10), options, true, 0., 0));
        assert!(!meter.observe(t(14), options, false, 0., 0));
        let threshold = QueueOptions {
            slow_kib: 1,
            ..options
        };
        assert!(!meter.observe(t(15), threshold, false, 50., 1));
        assert!(meter.observe(t(20), threshold, false, 50., 1));
        assert!(!meter.observe(t(21), threshold, false, 1040., 1));
    }
}
