// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! Shaking the mouse dismisses the screensaver (ADR 0023), a port of
//! Electron's `detectShake`: four reversals of horizontal direction within
//! half a second, each counted only on a move of more than 10 px. A nudged
//! mouse or a slow drift never counts, so a passer-by does not end it.
//!
//! Pure: the caller feeds pointer positions and the time.

use std::time::{Duration, Instant};

/// A horizontal move must be longer than this to have a direction.
pub const MIN_MOVE: f32 = 10.0;
/// Reversals needed...
pub const REVERSALS: usize = 4;
/// ...within this window.
pub const WINDOW: Duration = Duration::from_millis(500);

#[derive(Debug, Default)]
pub struct Shake {
    last_x: Option<f32>,
    /// The last direction a long-enough move had: true is right.
    direction: Option<bool>,
    reversals: Vec<Instant>,
}

impl Shake {
    /// Feed one pointer position. True when this move completes a shake;
    /// the history starts over then.
    pub fn moved(&mut self, x: f32, now: Instant) -> bool {
        if let Some(last) = self.last_x {
            let dx = x - last;
            if dx.abs() > MIN_MOVE {
                let right = dx > 0.0;
                if self.direction.is_some_and(|d| d != right) {
                    self.reversals.push(now);
                }
                self.direction = Some(right);
            }
        }
        self.last_x = Some(x);
        self.reversals.retain(|&t| now.duration_since(t) < WINDOW);
        if self.reversals.len() >= REVERSALS {
            *self = Self::default();
            return true;
        }
        false
    }

    /// Forget everything, as when the saver goes away.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Positions `step` ms apart, starting now.
    fn feed(shake: &mut Shake, xs: &[f32], step: u64) -> bool {
        let t0 = Instant::now();
        xs.iter().enumerate().any(|(i, &x)| shake.moved(x, t0 + Duration::from_millis(i as u64 * step)))
    }

    #[test]
    fn four_quick_reversals_are_a_shake() {
        let mut s = Shake::default();
        // right, left, right, left, right: four reversals.
        assert!(feed(&mut s, &[0.0, 50.0, 0.0, 50.0, 0.0, 50.0], 50));
    }

    #[test]
    fn three_reversals_are_not() {
        let mut s = Shake::default();
        assert!(!feed(&mut s, &[0.0, 50.0, 0.0, 50.0, 0.0], 50));
    }

    #[test]
    fn small_moves_never_count() {
        let mut s = Shake::default();
        assert!(!feed(&mut s, &[0.0, 8.0, 0.0, 8.0, 0.0, 8.0, 0.0, 8.0, 0.0], 20));
    }

    #[test]
    fn slow_reversals_are_not_a_shake() {
        let mut s = Shake::default();
        // 200 ms apart: never four inside 500 ms.
        assert!(!feed(&mut s, &[0.0, 50.0, 0.0, 50.0, 0.0, 50.0, 0.0, 50.0], 200));
    }

    #[test]
    fn moving_one_way_is_not_a_shake() {
        let mut s = Shake::default();
        let xs: Vec<f32> = (0..40).map(|i| i as f32 * 30.0).collect();
        assert!(!feed(&mut s, &xs, 10));
    }

    #[test]
    fn a_shake_starts_over() {
        let mut s = Shake::default();
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut hit = false;
        for (i, x) in [0.0, 50.0, 0.0, 50.0, 0.0, 50.0].into_iter().enumerate() {
            hit |= s.moved(x, at(i as u64 * 50));
        }
        assert!(hit);
        // One more reversal right after is not a second shake.
        assert!(!s.moved(0.0, at(300)));
    }
}
