// SPDX-License-Identifier: AGPL-3.0-only
//! In-memory rate limiting with progressive lockout, keyed per account and per IP.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Failures allowed before lockouts start.
const FREE_ATTEMPTS: u32 = 5;
const BASE_LOCK: Duration = Duration::from_secs(30);
const MAX_LOCK: Duration = Duration::from_secs(60 * 60);
/// Lower cap for per-username keys: anyone who knows a username can trip them, so they must
/// not lock the real owner out for long. IP and second-factor keys keep the full cap.
const MAX_ACCOUNT_LOCK: Duration = Duration::from_secs(15 * 60);

fn max_lock(key: &str) -> Duration {
    if key.starts_with("acct:") || key.starts_with("jf:") {
        MAX_ACCOUNT_LOCK
    } else {
        MAX_LOCK
    }
}
/// Failure counters reset after this much quiet time.
const FORGET_AFTER: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, Clone, Copy)]
struct Entry {
    failures: u32,
    locked_until: Option<Instant>,
    last_failure: Instant,
}

#[derive(Default)]
pub struct RateLimiter {
    entries: Mutex<HashMap<String, Entry>>,
}

impl RateLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    /// `Err(remaining)` if any of the keys is currently locked.
    pub fn check(&self, keys: &[&str]) -> Result<(), Duration> {
        self.check_at(keys, Instant::now())
    }

    pub fn record_failure(&self, keys: &[&str]) {
        self.record_failure_at(keys, Instant::now());
    }

    pub fn record_success(&self, keys: &[&str]) {
        if let Ok(mut map) = self.entries.lock() {
            for k in keys {
                map.remove(*k);
            }
        }
    }

    fn check_at(&self, keys: &[&str], now: Instant) -> Result<(), Duration> {
        let Ok(map) = self.entries.lock() else {
            return Ok(());
        };
        let wait = keys
            .iter()
            .filter_map(|k| map.get(*k))
            .filter_map(|e| e.locked_until)
            .filter(|until| *until > now)
            .map(|until| until - now)
            .max();
        wait.map_or(Ok(()), Err)
    }

    fn record_failure_at(&self, keys: &[&str], now: Instant) {
        let Ok(mut map) = self.entries.lock() else {
            return;
        };
        if map.len() > 50_000 {
            map.retain(|_, e| now.duration_since(e.last_failure) < FORGET_AFTER);
        }
        for k in keys {
            let e = map.entry((*k).to_owned()).or_insert(Entry {
                failures: 0,
                locked_until: None,
                last_failure: now,
            });
            if now.duration_since(e.last_failure) > FORGET_AFTER {
                e.failures = 0;
            }
            e.failures += 1;
            e.last_failure = now;
            if e.failures >= FREE_ATTEMPTS {
                let exp = (e.failures - FREE_ATTEMPTS).min(10);
                let lock = BASE_LOCK.saturating_mul(1 << exp).min(max_lock(k));
                e.locked_until = Some(now + lock);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locks_progressively_and_resets_on_success() {
        let rl = RateLimiter::new();
        let t0 = Instant::now();
        for _ in 0..4 {
            rl.record_failure_at(&["ip:1"], t0);
        }
        assert!(rl.check_at(&["ip:1"], t0).is_ok());
        rl.record_failure_at(&["ip:1"], t0);
        let wait = rl.check_at(&["ip:1"], t0).unwrap_err();
        assert_eq!(wait, BASE_LOCK);
        assert!(rl.check_at(&["ip:1"], t0 + BASE_LOCK).is_ok());
        rl.record_failure_at(&["ip:1"], t0 + BASE_LOCK);
        assert_eq!(
            rl.check_at(&["ip:1"], t0 + BASE_LOCK).unwrap_err(),
            BASE_LOCK * 2
        );
        // Other keys unaffected; success clears.
        assert!(rl.check_at(&["ip:2"], t0).is_ok());
        rl.record_success(&["ip:1"]);
        assert!(rl.check_at(&["ip:1"], t0 + BASE_LOCK).is_ok());
    }

    #[test]
    fn lock_is_capped() {
        let rl = RateLimiter::new();
        let t0 = Instant::now();
        for _ in 0..40 {
            rl.record_failure_at(&["acct:a"], t0);
        }
        assert_eq!(rl.check_at(&["acct:a"], t0).unwrap_err(), MAX_ACCOUNT_LOCK);
        for _ in 0..40 {
            rl.record_failure_at(&["ip:9"], t0);
        }
        assert_eq!(rl.check_at(&["ip:9"], t0).unwrap_err(), MAX_LOCK);
    }
}
