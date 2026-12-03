// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! Tiny non-cryptographic randomness for download backoff jitter and randomized
//! playback continuation (no security relevance, so no extra dependency).

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static STATE: AtomicU64 = AtomicU64::new(0);

fn next_u64() -> u64 {
    let mut current = STATE.load(Ordering::Relaxed);
    if current == 0 {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0x9E37_79B9_7F4A_7C15, |elapsed| {
                u64::try_from(elapsed.as_nanos() & u128::from(u64::MAX)).unwrap_or(1)
            });
        current = nanos | 1;
    }
    // xorshift64*
    let mut x = current;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    STATE.store(x, Ordering::Relaxed);
    x.wrapping_mul(0x2545_F491_4F6C_DD1D)
}

/// Uniform value in `[low, high)`.
#[must_use]
pub fn uniform(low: f64, high: f64) -> f64 {
    #[allow(clippy::cast_precision_loss)] // 53 random bits are plenty for jitter.
    let unit = (next_u64() >> 11) as f64 / (1_u64 << 53) as f64;
    low + (high - low) * unit
}

/// Uniform index in `0..len`; `None` for an empty range.
#[must_use]
pub fn index(len: usize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let len_u64 = u64::try_from(len).unwrap_or(u64::MAX);
    usize::try_from(next_u64() % len_u64).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_stay_in_range() {
        for _ in 0..1000 {
            let value = uniform(1.0, 5.0);
            assert!((1.0..5.0).contains(&value));
            assert!(index(3).unwrap() < 3);
        }
        assert_eq!(index(0), None);
        assert_eq!(index(1), Some(0));
    }
}
