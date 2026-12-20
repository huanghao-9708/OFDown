//! Token buckets are shared by every range in a job. Charge payload bytes before
//! polling the next chunk; waits are interruptible by the engine's pause signal.
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone)]
pub(crate) struct Bucket(Arc<Mutex<State>>);
struct State {
    per_second: f64,
    tokens: f64,
    last: Instant,
}
impl State {
    fn replenish(&mut self, now: Instant) {
        self.tokens = (self.tokens + now.duration_since(self.last).as_secs_f64() * self.per_second)
            .min(self.per_second * 0.1);
        self.last = now;
    }
}

/// Share extra range requests across tasks. Each task can always make
/// progress with its primary request, even after a live limit reduction.
#[derive(Clone)]
pub(crate) struct RangeBudget(Arc<Mutex<RangeState>>);

struct RangeState {
    ceiling: usize,
    used: usize,
}
pub(crate) struct RangePermit(RangeBudget);

impl RangeBudget {
    pub fn new(ceiling: u8) -> Self {
        Self(Arc::new(Mutex::new(RangeState {
            ceiling: ceiling as usize,
            used: 0,
        })))
    }
    pub fn ceiling(&self) -> usize {
        self.0.lock().unwrap().ceiling
    }
    pub fn change(&self, ceiling: u8) {
        self.0.lock().unwrap().ceiling = ceiling as usize;
    }
    pub fn acquire(&self) -> Option<RangePermit> {
        let mut state = self.0.lock().unwrap();
        if state.used + 1 >= state.ceiling {
            return None;
        }
        state.used += 1;
        Some(RangePermit(self.clone()))
    }
}
impl Drop for RangePermit {
    fn drop(&mut self) {
        self.0.0.lock().unwrap().used -= 1;
    }
}

impl Bucket {
    pub fn new(kib: u32) -> Self {
        Self(Arc::new(Mutex::new(State {
            per_second: 1024. * kib as f64,
            tokens: 0.,
            last: Instant::now(),
        })))
    }
    pub fn change(&self, kib: u32) {
        let mut s = self.0.lock().unwrap();
        s.per_second = kib as f64 * 1024.;
        s.tokens = 0.;
        s.last = Instant::now();
    }
}
#[derive(Clone)]
pub(crate) struct Limits {
    pub global: Bucket,
    pub local: Bucket,
    #[cfg_attr(not(feature = "bt"), allow(dead_code))]
    pub upload_global: Bucket,
    #[cfg_attr(not(feature = "bt"), allow(dead_code))]
    pub upload_local: Bucket,
    #[cfg(feature = "bt")]
    pub bt_queue: Option<tokio::sync::watch::Receiver<crate::queue::BtQueueSignal>>,
    #[cfg(feature = "bt")]
    pub bt_policy: Option<crate::engine::bt::sources::BtPolicy>,
    #[cfg(feature = "bt")]
    pub upload_allowed: Option<tokio::sync::watch::Receiver<bool>>,
    pub logger: Option<Arc<crate::Logger>>,
}
impl Limits {
    #[cfg(feature = "bt")]
    pub fn peer_rate(&self) -> Option<std::num::NonZeroU32> {
        [&self.global, &self.local]
            .iter()
            .filter_map(|b| std::num::NonZeroU32::new(b.0.lock().unwrap().per_second as u32))
            .min()
            .map(|n| n.max(std::num::NonZeroU32::new(16384).unwrap()))
    }
    #[cfg(feature = "bt")]
    pub fn peer_upload_rate(&self) -> Option<std::num::NonZeroU32> {
        [&self.upload_global, &self.upload_local]
            .iter()
            .filter_map(|b| std::num::NonZeroU32::new(b.0.lock().unwrap().per_second as u32))
            .min()
            .map(|n| n.max(std::num::NonZeroU32::new(4096).unwrap()))
    }
    pub fn quantum(&self) -> usize {
        let mut size = usize::MAX;
        for bucket in [&self.global, &self.local] {
            let rate = bucket.0.lock().unwrap().per_second;
            if rate > 0. {
                size = size.min((rate * 0.1).max(1.) as usize);
            }
        }
        size
    }
    pub fn enabled(&self) -> bool {
        self.global.0.lock().unwrap().per_second > 0.
            || self.local.0.lock().unwrap().per_second > 0.
    }
    fn take(&self, left: &mut f64) -> Duration {
        let mut global = self.global.0.lock().unwrap();
        let mut local = self.local.0.lock().unwrap();
        let now = Instant::now();
        let mut portion = *left;
        for b in [&mut global, &mut local] {
            if b.per_second > 0. {
                b.replenish(now);
                portion = portion.min(b.tokens);
            }
        }
        *left -= portion;
        let mut seconds = 0.0_f64;
        for b in [&mut global, &mut local] {
            if b.per_second > 0. {
                b.tokens -= portion;
                seconds = seconds.max((*left - b.tokens) / b.per_second);
            }
        }
        Duration::from_secs_f64(seconds.clamp(0.001, 0.025))
    }
    pub async fn charge(&self, bytes: usize) {
        let mut left = bytes as f64;
        self.charge_pending(&mut left).await;
    }
    // BT can receive more data while the shared budget is depleted. Keep the
    // unpaid balance across UI ticks instead of blocking the stats loop.
    pub(crate) async fn charge_pending(&self, left: &mut f64) {
        while *left > 0. {
            let wait = self.take(left);
            if *left > 0. {
                tokio::time::sleep(wait).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn live_range_limit_and_cancellation_preserve_the_shared_bound() {
        let budget = RangeBudget::new(4);
        let first = budget.acquire().unwrap();
        let second = budget.acquire().unwrap();
        let third = budget.acquire().unwrap();
        assert!(budget.acquire().is_none());
        budget.change(2);
        drop((first, second));
        assert!(budget.acquire().is_none());
        drop(third);
        let last = budget.acquire().unwrap();
        budget.change(32);
        let permits = (0..30)
            .map(|_| budget.acquire().unwrap())
            .collect::<Vec<_>>();
        assert!(budget.acquire().is_none());
        drop((permits, last));
        assert_eq!(budget.0.lock().unwrap().used, 0);
    }
}
