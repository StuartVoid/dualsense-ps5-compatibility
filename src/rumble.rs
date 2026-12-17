//! The motor levels as the PS5 build makes them.
//!
//! Besides the single-strength curve (`the layer's ps5_rumble`), two small
//! functions split a strength between the two motors. Each is replaced at its
//! entry by one that splits as the PS5 build does while a PlayStation pad is
//! open, and as the Xbox build does otherwise:
//!
//! - the pad-shake helper `0x14112d920` (28 callers: vehicles, weapons,
//!   impacts), duration, intensity and delay, levels of 256:
//!   - PS5 (`0x270f220`): both motors at `254 v + 1`;
//!   - Xbox: below 0.2 the light motor only, at `249 v + 1`; from 0.2 the
//!     heavy one at `160 v + 40`; above 0.9 the light one at 250;
//! - its copy `0x142234860`, with no delay, whose only caller (`0x140538ba0`)
//!   plays the Xbox build's rumble tracks: envelopes some sounds carry for
//!   its motors (engine, driving, burnout). The PS5 build reads none of
//!   them for its motors (its control update has no such call; its pad
//!   plays the sounds' haptics instead), so with a DualSense they are
//!   dropped.
//!
//! The helpers hand their levels to the title's two-motor submit
//! (`0x14112d9d0`) as the originals do.
//!
//! Ported from DualSense PS5 Parity 1.3
//! (github.com/Chris346logo/dualsense-ps5-parity, GPL-3.0-or-later), without
//! its tracing. Addresses are title offsets of game 1.0.2.1; every placement
//! compares the bytes it replaces first.

use std::sync::atomic::{AtomicUsize, Ordering};

const SHAKE: usize = 0x112_d920;
/// `sub rsp, 0x38; vmulss xmm0, xmm1, [rip+..]`.
const SHAKE_ENTRY: [u8; 12] = [0x48, 0x83, 0xec, 0x38, 0xc5, 0xf2, 0x59, 0x05, 0x64, 0xa8, 0x71, 0x05];
const TRACKS: usize = 0x223_4860;
const TRACKS_ENTRY: [u8; 12] = [0x48, 0x83, 0xec, 0x38, 0xc5, 0xf2, 0x59, 0x05, 0x24, 0x39, 0x61, 0x04];
/// The two-motor submit and the pad-shake manager the helpers hand it.
const SUBMIT: usize = 0x112_d9d0;
const MANAGER: usize = 0xab7_78d0;

static BASE: AtomicUsize = AtomicUsize::new(0);
/// Puts the two functions in place. The single-strength curve is
/// `the layer's ps5_rumble`'s.
///
/// # Safety
/// The image of `the supported build` is mapped at `base` and no title
/// code runs yet.
pub unsafe fn install(base: usize) -> Result<(), String> {
    BASE.store(base, Ordering::Release);
    let functions = [
        (SHAKE, &SHAKE_ENTRY[..], shake as *const () as usize),
        (TRACKS, &TRACKS_ENTRY[..], tracks as *const () as usize),
    ];
    // All or none: each entry is compared before any is written.
    // SAFETY: the caller's; mapped code.
    if let Some(&(rva, ..)) = functions
        .iter()
        .find(|(rva, entry, _)| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, entry.len()) } != *entry)
    {
        return Err(format!("title+{rva:#x} is not the expected code"));
    }
    for (rva, entry, hook) in functions {
        // SAFETY: the caller's; the entry was compared above.
        crate::hook::replace(base + rva, entry, hook)
            .map_err(|e| format!("title+{rva:#x}: {e}"))?;
    }
    Ok(())
}

/// The PS5's pad-shake levels for intensity `v`: (heavy, light) of 256,
/// `min(v, 1) * 254 + 1` (a negative intensity as 0).
fn ps5_shake(v: f32) -> (i32, i32) {
    let level = if v.is_nan() || v < 0.0 { 1 } else { v.min(1.0).mul_add(254.0, 1.0) as i32 };
    (level, level)
}

/// The Xbox build's, exactly as `0x14112d920` makes them.
fn xbox_shake(v: f32) -> (i32, i32) {
    let v = if v.is_nan() || v < 0.0 { 0.0 } else { v.min(1.0) };
    if v == 0.0 {
        return (0, 0);
    }
    let light = v.mul_add(249.0, 1.0) as i32;
    if v < 0.2 {
        (0, light)
    } else if v > 0.9 {
        (v.mul_add(160.0, 40.0) as i32, 250)
    } else {
        (v.mul_add(160.0, 40.0) as i32, light)
    }
}

/// The title's submit: manager; heavy motor's duration and level; light
/// motor's; delay.
fn submit(duration: i32, (heavy, light): (i32, i32), delay: i32) -> usize {
    let base = BASE.load(Ordering::Acquire);
    // SAFETY: the title's function, called as the helpers call it.
    let submit: extern "system" fn(usize, i32, i32, i32, i32, i32) -> usize =
        unsafe { std::mem::transmute(base + SUBMIT) };
    submit(base + MANAGER, duration, heavy, duration, light, delay)
}

/// In place of the pad-shake helper: duration (ms), intensity, delay.
extern "system" fn shake(duration: i32, intensity: f32, delay: i32) -> usize {
    let levels = if crate::pad::present() { ps5_shake(intensity) } else { xbox_shake(intensity) };
    submit(duration, levels, delay)
}

/// In place of its copy, the rumble tracks' way to the motors.
extern "system" fn tracks(duration: i32, intensity: f32) -> usize {
    if crate::pad::present() {
        return 0;
    }
    submit(duration, xbox_shake(intensity), 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shake_levels() {
        assert_eq!(xbox_shake(0.0), (0, 0));
        assert_eq!(xbox_shake(0.02), (0, 5));
        assert_eq!(xbox_shake(0.5), (120, 125));
        assert_eq!(xbox_shake(0.95), (192, 250));
        assert_eq!(xbox_shake(-1.0), (0, 0));
        assert_eq!(ps5_shake(0.02), (6, 6));
        assert_eq!(ps5_shake(0.5), (128, 128));
        assert_eq!(ps5_shake(2.0), (255, 255));
        assert_eq!(ps5_shake(0.0), (1, 1));
        assert_eq!(ps5_shake(-1.0), (1, 1));
    }
}
