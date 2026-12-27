//! Token-bucket rate limits, kept in memory per key (IP address or device).

use std::collections::HashMap;
use std::hash::Hash;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

#[derive(Debug, Clone, Copy)]
struct Bucket {
    tokens: f64,
    last: Instant,
}

/// `rate` tokens per second, up to `burst` saved up.
pub struct RateLimiter<K> {
    rate: f64,
    burst: f64,
    buckets: Mutex<HashMap<K, Bucket>>,
}

impl<K: Eq + Hash + Clone> RateLimiter<K> {
    pub fn new(rate_per_sec: f64, burst: f64) -> Self {
        Self { rate: rate_per_sec.max(0.0), burst: burst.max(1.0), buckets: Mutex::new(HashMap::new()) }
    }

    /// Takes `cost` tokens for `key` if it has them.
    pub fn check(&self, key: &K, cost: f64) -> bool {
        self.check_at(key, cost, Instant::now())
    }

    fn check_at(&self, key: &K, cost: f64, now: Instant) -> bool {
        let mut map = self.buckets.lock();
        let b = map.entry(key.clone()).or_insert(Bucket { tokens: self.burst, last: now });
        let elapsed = now.saturating_duration_since(b.last).as_secs_f64();
        b.tokens = (b.tokens + elapsed * self.rate).min(self.burst);
        b.last = now;
        if b.tokens >= cost {
            b.tokens -= cost;
            true
        } else {
            false
        }
    }

    /// Forgets keys whose buckets are full again (idle longer than a refill).
    pub fn prune(&self) {
        let now = Instant::now();
        let refill = if self.rate > 0.0 { Duration::from_secs_f64(self.burst / self.rate) } else { Duration::MAX };
        self.buckets.lock().retain(|_, b| now.saturating_duration_since(b.last) < refill);
    }

    pub fn len(&self) -> usize {
        self.buckets.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn bucket_refills() {
        let l = RateLimiter::new(10.0, 3.0);
        let t0 = Instant::now();
        assert!(l.check_at(&1, 1.0, t0));
        assert!(l.check_at(&1, 1.0, t0));
        assert!(l.check_at(&1, 1.0, t0));
        assert!(!l.check_at(&1, 1.0, t0));
        assert!(l.check_at(&2, 1.0, t0), "keys are independent");
        assert!(l.check_at(&1, 1.0, t0 + Duration::from_millis(150)));
        assert!(!l.check_at(&1, 5.0, t0 + Duration::from_secs(10)), "never more than the burst");
    }
}
