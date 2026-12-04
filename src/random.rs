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

    const MULTIPLIER: u64 = 0x2545_F491_4F6C_DD1D;

    /// Hand-written xorshift64* step: `(new_state, output)`.
    fn reference_step(state: u64) -> (u64, u64) {
        let a = state ^ (state >> 12);
        let b = a ^ (a << 25);
        let c = b ^ (b >> 27);
        (c, c.wrapping_mul(MULTIPLIER))
    }

    fn undo_right(value: u64, shift: u32) -> u64 {
        let mut result = value;
        for _ in 0..64 / shift + 1 {
            result = value ^ (result >> shift);
        }
        result
    }

    fn undo_left(value: u64, shift: u32) -> u64 {
        let mut result = value;
        for _ in 0..64 / shift + 1 {
            result = value ^ (result << shift);
        }
        result
    }

    /// Recover the pre-step state from an output of `next_u64`.
    fn invert_output(output: u64) -> u64 {
        let mut inverse: u64 = 1;
        for _ in 0..6 {
            inverse = inverse.wrapping_mul(2_u64.wrapping_sub(MULTIPLIER.wrapping_mul(inverse)));
        }
        let state = output.wrapping_mul(inverse);
        undo_right(undo_left(undo_right(state, 27), 25), 12)
    }

    /// Run `body` from `seed`; retried because other tests share `STATE`.
    fn seeded<T: PartialEq>(seed: u64, expected: &T, body: impl Fn() -> T) -> bool {
        (0..50).any(|_| {
            STATE.store(seed, Ordering::Relaxed);
            body() == *expected
        })
    }

    #[test]
    fn reference_inversion_is_exact() {
        let (_, output) = reference_step(0x0123_4567_89AB_CDEF);
        assert_eq!(invert_output(output), 0x0123_4567_89AB_CDEF);
    }

    #[test]
    fn seeded_sequence_matches_xorshift64_star() {
        let seed = 0x0123_4567_89AB_CDEF;
        let (s1, o1) = reference_step(seed);
        let (s2, o2) = reference_step(s1);
        let (_, o3) = reference_step(s2);
        assert!(seeded(seed, &vec![o1, o2, o3], || vec![
            next_u64(),
            next_u64(),
            next_u64()
        ]));
        assert!(seeded(seed, &s1, || {
            next_u64();
            STATE.load(Ordering::Relaxed)
        }));
        #[allow(clippy::cast_precision_loss)]
        let unit = (o1 >> 11) as f64 / (1_u64 << 53) as f64;
        assert!(seeded(seed, &(2.0 + 4.0 * unit), || uniform(2.0, 6.0)));
        assert!(seeded(seed, &usize::try_from(o1 % 7).unwrap(), || index(7)
            .unwrap()));
    }

    #[test]
    fn zero_state_is_seeded_from_the_clock_with_an_odd_value() {
        let now = || {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        };
        for _ in 0..32 {
            let ok = (0..50).any(|_| {
                let before = now();
                STATE.store(0, Ordering::Relaxed);
                let output = next_u64();
                let after = now();
                let start = u128::from(invert_output(output));
                output != 0 && start % 2 == 1 && (before..=after + 1).contains(&start)
            });
            assert!(ok, "zero state must be replaced by clock nanos | 1");
        }
    }
}
