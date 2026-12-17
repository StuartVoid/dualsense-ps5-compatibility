//! What the actuators get: the DualSense runs them from 3 kHz samples and
//! takes every 16th sample of a 48 kHz USB stream without filtering it first
//! (DS5Dongle's measurement), so tones above 1.5 kHz fold back. The PS5 sends
//! 3 kHz samples, which hold nothing above that: each channel is clamped and
//! low-passed below 1.5 kHz, over USB and before the Bluetooth stream is
//! thinned to 3 kHz.
//!
//! Ported from DualSense PS5 Parity 1.3
//! (github.com/Chris346logo/dualsense-ps5-parity, GPL-3.0-or-later), without
//! its tracing. Addresses are title offsets of game 1.0.2.1; every placement
//! compares the bytes it replaces first.

use std::sync::LazyLock;

/// Filter length: a Kaiser-windowed sinc (beta 5) cut at 1.3 kHz, 385 taps
/// at 48 kHz (4 ms delay). Flat to 1.1 kHz (-1.2 dB at 1.2 kHz), and at
/// least 53 dB down from 1.5 kHz on, where the pad's 3 kHz would fold it.
const TAPS: usize = 385;
const CUTOFF_HZ: f64 = 1300.0;
const BETA: f64 = 5.0;
const RATE: u32 = 48_000;

static FILTER: LazyLock<[f32; TAPS]> = LazyLock::new(|| {
    // The zeroth-order modified Bessel function of the first kind.
    let i0 = |x: f64| {
        let (mut sum, mut term, mut k) = (1.0, 1.0, 1.0);
        while term > 1e-12 * sum {
            term *= (x / (2.0 * k)).powi(2);
            sum += term;
            k += 1.0;
        }
        sum
    };
    let middle = (TAPS - 1) as f64 / 2.0;
    let cut = 2.0 * CUTOFF_HZ / f64::from(RATE);
    let taps: Vec<f64> = (0..TAPS)
        .map(|n| {
            let m = n as f64 - middle;
            let sinc = if m == 0.0 { 1.0 } else { (std::f64::consts::PI * cut * m).sin() / (std::f64::consts::PI * cut * m) };
            let r = m / middle;
            sinc * i0(BETA * (1.0 - r * r).sqrt()) / i0(BETA)
        })
        .collect();
    let sum: f64 = taps.iter().sum();
    std::array::from_fn(|n| (taps[n] / sum) as f32)
});

/// One stream's way to the pad: per channel, clamped to -1..1 and
/// low-passed.
pub struct Band {
    /// Each channel's last [`TAPS`] samples, twice over (a window is then
    /// one slice, oldest first).
    history: Box<[[f32; 2 * TAPS]; 2]>,
    at: usize,
}

impl Band {
    pub fn new() -> Band {
        Band {
            history: Box::new([[0.0; 2 * TAPS]; 2]),
            at: 0,
        }
    }

    /// The pad's sample for the next stream frame.
    pub fn push(&mut self, frame: [f32; 2]) -> [f32; 2] {
        for (history, x) in self.history.iter_mut().zip(frame) {
            let x = if x.is_finite() { x.clamp(-1.0, 1.0) } else { 0.0 };
            history[self.at] = x;
            history[self.at + TAPS] = x;
        }
        self.at = (self.at + 1) % TAPS;
        let at = self.at;
        self.history.each_ref().map(|history| dot(&history[at..at + TAPS], &FILTER[..]).clamp(-1.0, 1.0))
    }
}

/// `a . b`, in eight lanes (vectorised).
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut lanes = [0f32; 8];
    let (a8, b8) = (a.chunks_exact(8), b.chunks_exact(8));
    let tail: f32 = a8.remainder().iter().zip(b8.remainder()).map(|(x, y)| x * y).sum();
    for (x, y) in a8.zip(b8) {
        for i in 0..8 {
            lanes[i] += x[i] * y[i];
        }
    }
    lanes.iter().sum::<f32>() + tail
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The loudest of what the pad is given (every 16th sample) for a tone,
    /// after the filter has filled.
    fn peak(hz: f32) -> f32 {
        let mut band = Band::new();
        (0..8 * TAPS)
            .map(|n| (n, band.push([(std::f32::consts::TAU * hz * n as f32 / 48_000.0).sin(); 2])))
            .filter(|&(n, _)| n > 2 * TAPS && n % 16 == 0)
            .fold(0.0, |m, (_, f)| m.max(f[0].abs()))
    }

    #[test]
    fn lows_pass_and_what_would_fold_back_does_not() {
        assert!(peak(150.0) > 0.9);
        // 2.9 kHz would be heard as 100 Hz by a pad sampling at 3 kHz.
        assert!(peak(2900.0) < 0.01);
    }
}
