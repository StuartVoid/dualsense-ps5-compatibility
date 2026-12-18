//! The PS5 build's haptic sounds on the DualSense's actuators, and the `Pad` group on its speaker.
//!
//! Sounds meant for the pad's actuators go to the `PadHaptics` mix group, which the Xbox build makes but sends
//! nowhere. A hook in front of the mixer's per-group output step (title +0x4e59960, the title's mixer thread, once
//! per frame for each live group) copies that group's two channels into a ring, and `Pad`'s one channel into the
//! speaker's ([`crate::speaker`]). A thread of ours plays them:
//!
//! - over USB, on the pad's 4-channel audio endpoint through WASAPI: channels 3 and 4 the actuators, channel 2 the
//!   speaker;
//! - over Bluetooth, which has no audio endpoint, in HID reports: 0x32 with the actuators at 3 kHz, or 0x36 with
//!   one Opus frame for the speaker too.
//!
//! Ported from VODKA (itself from lobomfz/VIctory-xmem#273), GPL-3.0-or-later.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::band::Band;
use crate::reports::{HAPTICS_SAMPLES, haptics_report, speaker_report};
use crate::{hook, pad, speaker};

/// The mixer's per-group output step and its first 17 bytes (`push rsi; push rdi; push rbx; sub rsp, 0xa0;
/// mov rsi, [rcx+0x7b0]`, all position independent).
const OUTPUT_STEP: usize = 0x4e5_9960;
const OUTPUT_PROLOGUE: [u8; 17] =
    [0x56, 0x57, 0x53, 0x48, 0x81, 0xec, 0xa0, 0x00, 0x00, 0x00, 0x48, 0x8b, 0xb1, 0xb0, 0x07, 0x00, 0x00];
/// The mix group manager (a pointer) and the `PadHaptics` group's index (u16).
pub const MANAGER: usize = 0xa92_4088;
const PAD_HAPTICS_ID: usize = 0xaa3_6944;
/// In the manager: group count (u32) and the groups (pointer); a group's size.
pub const GROUP_COUNT: usize = 0x14;
pub const GROUPS: usize = 0x18;
pub const GROUP_SIZE: usize = 0x820;
/// In a group: channel buffer pointers, channel count.
pub const GROUP_BUFFERS: usize = 0x670;
pub const GROUP_CHANNELS: usize = 0x7d0;
/// Samples per channel in a mixer frame.
pub const FRAME: usize = 256;
const RATE: u32 = 48_000;
/// Ring capacity in stereo frames (~85 ms), and most kept waiting (~43 ms).
const RING: usize = 4096;
const BACKLOG: usize = 2048;

static IMAGE: AtomicUsize = AtomicUsize::new(0);
static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
/// Whether `PadHaptics` is taken (the `haptics` setting).
static FEEL_HAPTICS: AtomicBool = AtomicBool::new(false);
/// The PS5's band limit on the USB actuators (`ps5_feel`).
static BAND: AtomicBool = AtomicBool::new(false);
/// Linear gain, as f32 bits.
static GAIN: AtomicU32 = AtomicU32::new(0);
/// A haptics stream to a pad (USB or Bluetooth) is open, and it sounded in the last quarter second.
static STREAMING: AtomicBool = AtomicBool::new(false);
static PLAYING: AtomicBool = AtomicBool::new(false);

pub fn streaming() -> bool {
    STREAMING.load(Ordering::Acquire)
}

pub fn playing() -> bool {
    PLAYING.load(Ordering::Acquire)
}

/// Whether the game's haptics sound now (not counting the layer's motors).
fn sounding(now: bool) {
    PLAYING.store(now, Ordering::Release);
}

/// The layer's motors as haptics: the heavy one a low hum on the left actuator, the light one a higher hum on the
/// right, as the PS5 mixes rumble into the haptics (a DualSense cannot rumble while it plays them).
struct Hum {
    t: u32,
}

impl Hum {
    const HEAVY_HZ: f32 = 60.0;
    const LIGHT_HZ: f32 = 160.0;
    const LEVEL: f32 = 0.5;

    /// Adds the hum to `frames`, scaled by `scale` (one over the gain the frames get next); whether it hums.
    fn add(&mut self, frames: &mut [[f32; 2]], scale: f32) -> bool {
        let (heavy, light) = crate::layer::motors();
        if heavy == 0.0 && light == 0.0 {
            self.t = 0;
            return false;
        }
        let step = std::f32::consts::TAU / RATE as f32;
        for frame in frames {
            let t = self.t as f32 * step;
            frame[0] += heavy * Self::LEVEL * scale * (Self::HEAVY_HZ * t).sin();
            frame[1] += light * Self::LEVEL * scale * (Self::LIGHT_HZ * t).sin();
            // Both hums repeat whole every 50 ms (3 and 8 cycles).
            self.t = (self.t + 1) % (RATE / 20);
        }
        true
    }
}

/// Stereo frames from the mixer to the player.
struct Ring {
    data: Box<[[f32; 2]]>,
    start: usize,
    len: usize,
}

impl Ring {
    fn push(&mut self, left: &[f32], right: &[f32]) {
        let cap = self.data.len();
        for (&l, &r) in left.iter().zip(right) {
            if self.len == cap {
                note_drop(&self.data[self.start..self.start + 1]);
                self.start = (self.start + 1) % cap;
                self.len -= 1;
            }
            self.data[(self.start + self.len) % cap] = [l, r];
            self.len += 1;
        }
    }

    fn pop_into(&mut self, out: &mut [[f32; 2]]) -> usize {
        let n = out.len().min(self.len);
        let cap = self.data.len();
        for (i, o) in out[..n].iter_mut().enumerate() {
            *o = self.data[(self.start + i) % cap];
        }
        self.start = (self.start + n) % cap;
        self.len -= n;
        n
    }

    /// Drops the oldest frames beyond `max`, so latency stays bounded when the mixer runs a little fast.
    fn trim(&mut self, max: usize) {
        if self.len > max {
            let cap = self.data.len();
            for i in 0..self.len - max {
                note_drop(&self.data[(self.start + i) % cap..][..1]);
            }
            self.start = (self.start + self.len - max) % cap;
            self.len = max;
        }
    }
}

/// `log_haptics`: frames dropped from the ring, and how many of them had sound.
static DROPPED: AtomicUsize = AtomicUsize::new(0);
static DROPPED_LOUD: AtomicUsize = AtomicUsize::new(0);

fn note_drop(frames: &[[f32; 2]]) {
    DROPPED.fetch_add(frames.len(), Ordering::Relaxed);
    let loud = frames.iter().filter(|f| f[0].abs() > 1e-4 || f[1].abs() > 1e-4).count();
    DROPPED_LOUD.fetch_add(loud, Ordering::Relaxed);
}

/// Logs what was dropped since the last call, if any had sound.
fn report_drops() {
    if LOG_BURSTS.load(Ordering::Relaxed) && DROPPED_LOUD.load(Ordering::Relaxed) > 0 {
        let (all, loud) = (DROPPED.swap(0, Ordering::Relaxed), DROPPED_LOUD.swap(0, Ordering::Relaxed));
        crate::log!("haptics ring: dropped {all} frames, {loud} of them with sound");
    }
}

static RING_STATE: Mutex<Option<Ring>> = Mutex::new(None);

fn lock() -> std::sync::MutexGuard<'static, Option<Ring>> {
    RING_STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Writes `frames` (before gain) into `out`, interleaved `channels` wide, on channels 3 and 4; the rest zero.
fn interleave(frames: &[[f32; 2]], gain: f32, channels: usize, out: &mut [f32]) {
    out.fill(0.0);
    if channels < 4 {
        return;
    }
    for (frame, o) in frames.iter().zip(out.chunks_exact_mut(channels)) {
        o[2] = (frame[0] * gain).clamp(-1.0, 1.0);
        o[3] = (frame[1] * gain).clamp(-1.0, 1.0);
    }
}

/// Mixer frames per frame sent over Bluetooth (48 kHz to 3 kHz), and per report.
const BT_STEP: usize = 16;
const BT_BLOCK: usize = BT_STEP * HAPTICS_SAMPLES / 2;
const SPEAKER_FRAMES: usize = 480;

/// One Bluetooth report's samples: the frames times `gain`, low-passed, every 16th as signed bytes.
fn bluetooth_samples(band: &mut Band, frames: &[[f32; 2]; BT_BLOCK], gain: f32) -> [i8; HAPTICS_SAMPLES] {
    let mut out = [0i8; HAPTICS_SAMPLES];
    for (chunk, pair) in frames.chunks_exact(BT_STEP).zip(out.chunks_exact_mut(2)) {
        let mut last = [0.0; 2];
        for frame in chunk {
            last = band.push([frame[0] * gain, frame[1] * gain]);
        }
        for (sample, value) in pair.iter_mut().zip(last) {
            *sample = (value * 127.0).round() as i8;
        }
    }
    out
}

/// The speaker's samples of one report (48 kHz mono) as the stereo Opus frame the pad plays in that time: 512
/// samples squeezed into 480 frames (DS5Dongle does the same).
fn speaker_frame(samples: &[f32; BT_BLOCK]) -> [f32; 2 * SPEAKER_FRAMES] {
    std::array::from_fn(|i| {
        let at = (i / 2) as f32 * (BT_BLOCK - 1) as f32 / (SPEAKER_FRAMES - 1) as f32;
        let (k, f) = (at as usize, at.fract());
        samples[k] + (samples[(k + 1).min(BT_BLOCK - 1)] - samples[k]) * f
    })
}

/// The `PadHaptics` group, once the title has made it.
unsafe fn pad_haptics_group(base: usize) -> Option<usize> {
    // SAFETY: globals of the mapped image; the manager and its groups are the title's.
    unsafe {
        let manager = std::ptr::read_volatile((base + MANAGER) as *const usize);
        if manager == 0 {
            return None;
        }
        let id = std::ptr::read_volatile((base + PAD_HAPTICS_ID) as *const u16);
        let count = std::ptr::read_volatile((manager + GROUP_COUNT) as *const u32);
        let groups = std::ptr::read_volatile((manager + GROUPS) as *const usize);
        (id != 0xffff && u32::from(id) < count && groups != 0).then(|| groups + usize::from(id) * GROUP_SIZE)
    }
}

/// In front of the mixer's per-group output step.
unsafe extern "system" fn output_step(group: usize) -> usize {
    if FEEL_HAPTICS.load(Ordering::Relaxed) {
        // SAFETY: the title's group, on its mixer thread, after the frame's mix.
        unsafe {
            if pad_haptics_group(IMAGE.load(Ordering::Relaxed)) == Some(group) {
                take(group);
            }
        }
    }
    if speaker::is_pad(group) {
        // SAFETY: the `Pad` group, after its frame's mix.
        unsafe { speaker::take(group) };
    }
    // SAFETY: our trampoline runs the displaced prologue (or the layer's hook) and goes on.
    unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize) -> usize>(TRAMPOLINE.load(Ordering::Relaxed))(group) }
}

/// Copies the group's frame into the ring.
unsafe fn take(group: usize) {
    // SAFETY: fields of the title's group; its buffers hold FRAME floats each.
    unsafe {
        let channels = std::ptr::read_volatile((group + GROUP_CHANNELS) as *const u32);
        if channels == 0 {
            return;
        }
        let buffers = (group + GROUP_BUFFERS) as *const *const f32;
        let left = *buffers;
        let right = if channels >= 2 { *buffers.add(1) } else { left };
        if left.is_null() || right.is_null() {
            return;
        }
        let (left, right) = (std::slice::from_raw_parts(left, FRAME), std::slice::from_raw_parts(right, FRAME));
        if LOG_BURSTS.load(Ordering::Relaxed) {
            burst(left, right);
        }
        if let Some(ring) = lock().as_mut() {
            ring.push(left, right);
        }
    }
}

/// `log_haptics`: one line per haptic sound the game mixes, as it ends.
pub static LOG_BURSTS: AtomicBool = AtomicBool::new(false);

/// A sound starts after 3 silent mixer frames (16 ms) and ends at the next 3.
fn burst(left: &[f32], right: &[f32]) {
    static STATE: Mutex<(u32, u32, [f32; 2], [f32; 2], Option<Instant>)> = Mutex::new((u32::MAX, 0, [0.0; 2], [0.0; 2], None));
    let peak = |c: &[f32]| c.iter().fold(0f32, |m, s| m.max(s.abs()));
    let mean = |c: &[f32]| c.iter().sum::<f32>() / c.len() as f32;
    let (l, r) = (peak(left), peak(right));
    let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let (silent, frames, top, dc, started) = &mut *s;
    if l.max(r) > 1e-4 {
        if *silent >= 3 {
            *frames = 0;
            *top = [0.0; 2];
            *dc = [0.0; 2];
            *started = Some(Instant::now());
        }
        *silent = 0;
        *frames += 1;
        *top = [top[0].max(l), top[1].max(r)];
        *dc = [dc[0] + mean(left), dc[1] + mean(right)];
    } else {
        *silent = silent.saturating_add(1);
        if *silent == 3 && *frames > 0 {
            let ms = started.map_or(0, |t| t.elapsed().as_millis());
            let n = *frames as f32;
            crate::log!(
                "haptic sound: {ms} ms, {} mixer frames, peak left {:.3} right {:.3}, mean left {:+.3} right {:+.3}",
                *frames, top[0], top[1], dc[0] / n, dc[1] / n
            );
        }
    }
}

/// Puts the hook in front of the mixer's output step and starts the player. `haptics`: take `PadHaptics`;
/// `gain_db`: ours on it; `band`: the PS5's band limit over USB.
pub fn install(base: usize, haptics: bool, gain_db: f32, band: bool) -> hook::Result {
    let at = base + OUTPUT_STEP;
    let trampoline = hook::trampoline(at, &OUTPUT_PROLOGUE)?;
    IMAGE.store(base, Ordering::Relaxed);
    TRAMPOLINE.store(trampoline, Ordering::Release);
    GAIN.store(10f32.powf(gain_db.clamp(-24.0, 24.0) / 20.0).to_bits(), Ordering::Relaxed);
    BAND.store(band, Ordering::Relaxed);
    FEEL_HAPTICS.store(haptics, Ordering::Relaxed);
    *lock() = Some(Ring { data: vec![[0.0; 2]; RING].into_boxed_slice(), start: 0, len: 0 });
    hook::enter(at, OUTPUT_PROLOGUE.len(), output_step as unsafe extern "system" fn(usize) -> usize as usize)?;
    std::thread::Builder::new().name("dualsense-ps5 player".into()).spawn(player::run).map_err(|e| e.to_string())?;
    Ok(())
}

/// Plays the ring on the pad.
mod player {
    use super::*;
    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::Win32::Media::Audio::{
        AUDCLNT_SHAREMODE_SHARED, DEVICE_STATE_ACTIVE, IAudioClient, IAudioRenderClient, IMMDevice,
        IMMDeviceEnumerator, MMDeviceEnumerator, eRender,
    };
    use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
    use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, STGM_READ};
    use windows::Win32::System::Variant::VT_LPWSTR;
    use windows::core::GUID;

    /// `PKEY_Device_FriendlyName`.
    const FRIENDLY_NAME: PROPERTYKEY =
        PROPERTYKEY { fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 14 };
    /// Buffer asked of WASAPI and how full we keep it.
    const BUFFER_HNS: i64 = 400_000;
    const TARGET_FRAMES: u32 = RATE / 1000 * 25;
    const FLOAT_TAG: u16 = 3;
    const EXTENSIBLE_TAG: u16 = 0xfffe;
    const FLOAT_SUBTYPE: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

    pub fn run() {
        // SAFETY: COM on this thread of ours.
        if let Err(e) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok() {
            crate::log!("haptics: no COM ({e}); not played");
            return;
        }
        let (mut announced, mut seen) = (false, 0);
        loop {
            // SAFETY: COM calls with parameters built here.
            match unsafe { find() } {
                Ok(Some((device, name))) => {
                    announced = false;
                    // SAFETY: as above.
                    if let Err(e) = unsafe { play(&device, &name) } {
                        crate::log!("haptics: USB playback stopped ({e}); looking for the pad again");
                    }
                }
                Ok(None) => {
                    if let Some(pad) = pad::bluetooth() {
                        announced = false;
                        play_bluetooth(&pad);
                    } else if !announced {
                        crate::log!("haptics: no DualSense to play on yet (USB or Bluetooth); waiting for one");
                        announced = true;
                    }
                }
                Err(e) => crate::log!("haptics: could not list audio endpoints ({e})"),
            }
            if let Some(ring) = lock().as_mut() {
                ring.len = 0;
            }
            // Until a pad comes or goes. While one is here and not played on (its USB audio endpoint can come
            // after its HID device, or go away and come back with Windows' audio), a look every 3 s as well.
            seen = pad::wait_change(seen, pad::present());
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    /// Sends the phone and radio to the pad's speaker for as long as it lives.
    struct Routed;
    impl Routed {
        fn new() -> Routed {
            speaker::route(true);
            Routed
        }
    }
    impl Drop for Routed {
        fn drop(&mut self) {
            speaker::route(false);
        }
    }

    /// The USB stream is open for as long as it lives.
    struct Streaming;
    impl Streaming {
        fn new() -> Streaming {
            STREAMING.store(true, Ordering::Release);
            pad::to_haptics(false);
            Streaming
        }
    }
    impl Drop for Streaming {
        fn drop(&mut self) {
            PLAYING.store(false, Ordering::Release);
            STREAMING.store(false, Ordering::Release);
            crate::layer::stream_ended();
        }
    }

    /// Streams the ring to a Bluetooth DualSense, one report every 10.7 ms while there is sound.
    fn play_bluetooth(pad: &pad::Pad) {
        let mut band = Band::new();
        // 200 bytes every 10 ms of the pad's clock, CELT only, cheapest.
        let mut encoder = crate::opus::Encoder::new(48_000, 2, 160_000, 0);
        if encoder.is_none() {
            crate::log!("speaker: no Opus encoder; haptics only over Bluetooth");
        }
        let mut spoken = [0f32; BT_BLOCK];
        let (mut voiced, mut hushed) = (false, u32::MAX);
        const PERIOD: Duration = Duration::from_nanos(1_000_000_000 * BT_BLOCK as u64 / RATE as u64);
        /// Silent reports still sent after a sound, to leave the actuators at rest.
        const TAIL: u32 = 3;
        /// Reports of silence after which the motors are the layer's again (~250 ms).
        const HOLD: u32 = 24;
        crate::log!("haptics: playing over Bluetooth");
        STREAMING.store(true, Ordering::Release);
        pad::to_haptics(true);
        let mut hum = Hum { t: 0 };
        let _routed = Routed::new();
        let mut next = Instant::now();
        let (mut counter, mut quiet, mut failed, mut ticks) = (0u8, u32::MAX, 0u32, 0u32);
        let mut flowing = false;
        let mut felt_quiet = u32::MAX;
        let mut frames = [[0f32; 2]; BT_BLOCK];
        while failed < 20 {
            let now = Instant::now();
            if next > now {
                std::thread::sleep(next - now);
            } else if now - next > PERIOD * 4 {
                next = now;
            }
            next += PERIOD;
            ticks = ticks.wrapping_add(1);
            if ticks % 100 == 0 && !pad.connected() {
                break;
            }
            let got = {
                let mut guard = lock();
                let Some(ring) = guard.as_mut() else { break };
                ring.trim(BACKLOG);
                report_drops();
                // A block and a half before starting, so one late mixer frame leaves no gap.
                flowing = ring.len >= if flowing { 1 } else { BT_BLOCK * 3 / 2 };
                if flowing { ring.pop_into(&mut frames) } else { 0 }
            };
            frames[got..].fill([0.0; 2]);
            let felt = frames.iter().any(|f| f[0] != 0.0 || f[1] != 0.0);
            let gain = f32::from_bits(GAIN.load(Ordering::Relaxed));
            hum.add(&mut frames, 1.0 / gain);
            let samples = bluetooth_samples(&mut band, &frames, gain);
            voiced = speaker::routed() && speaker::queued() >= if voiced { 1 } else { BT_BLOCK * 3 / 2 };
            let heard = if voiced { speaker::drain_into(&mut spoken) } else { 0 };
            spoken[heard..].fill(0.0);
            hushed = if spoken.iter().any(|&s| s.abs() > 1.0 / 32768.0) { 0 } else { hushed.saturating_add(1) };
            quiet = if samples.iter().any(|&s| s != 0) { 0 } else { quiet.saturating_add(1) };
            felt_quiet = if felt { 0 } else { felt_quiet.saturating_add(1) };
            sounding(felt_quiet < HOLD);
            let mut opus = [0u8; 200];
            let speaking =
                hushed <= TAIL && encoder.as_mut().is_some_and(|e| e.encode(&speaker_frame(&spoken), &mut opus) == Some(200));
            // Silent reports go on between sounds, as a USB stream does: a pad whose reports stopped loses
            // the start of the next sound (a short one, a menu tick, entirely).
            let report = if speaking {
                speaker_report(counter, &samples, &opus, pad.length)
            } else {
                haptics_report(counter, &samples, pad.length)
            };
            failed = if pad.send(&report) { 0 } else { failed + 1 };
            counter = counter.wrapping_add(1);
        }
        PLAYING.store(false, Ordering::Release);
        STREAMING.store(false, Ordering::Release);
        crate::layer::stream_ended();
        if failed >= 20 {
            crate::log!("haptics: the Bluetooth pad stopped taking haptics reports");
        }
    }

    pub fn is_dualsense(name: &str) -> bool {
        name.contains("DualSense") || name.contains("Wireless Controller")
    }

    /// The pad's render endpoint: by its name, with 4 channels.
    unsafe fn find() -> windows::core::Result<Option<(IMMDevice, String)>> {
        // SAFETY: COM calls with parameters built here; the property and mix format are read, then freed.
        unsafe {
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let list = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
            for i in 0..list.GetCount()? {
                let Ok(device) = list.Item(i) else { continue };
                let Ok(store) = device.OpenPropertyStore(STGM_READ) else { continue };
                let Ok(mut value) = store.GetValue(&FRIENDLY_NAME) else { continue };
                let inner = &value.Anonymous.Anonymous;
                let name = if inner.vt == VT_LPWSTR && !inner.Anonymous.pwszVal.is_null() {
                    inner.Anonymous.pwszVal.to_string().unwrap_or_default()
                } else {
                    String::new()
                };
                let _ = PropVariantClear(&mut value);
                if !is_dualsense(&name) {
                    continue;
                }
                let Ok(client) = device.Activate::<IAudioClient>(CLSCTX_ALL, None) else { continue };
                let Ok(format) = client.GetMixFormat() else { continue };
                if format.is_null() {
                    continue;
                }
                let channels = (*format).nChannels;
                CoTaskMemFree(Some(format as *const _));
                if channels == 4 {
                    return Ok(Some((device, name)));
                }
            }
            Ok(None)
        }
    }

    unsafe fn play(device: &IMMDevice, name: &str) -> windows::core::Result<()> {
        // SAFETY: COM calls with parameters built here; the render buffer is written only between `GetBuffer`
        // and `ReleaseBuffer`.
        unsafe {
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let format = client.GetMixFormat()?;
            if format.is_null() {
                return Ok(());
            }
            let f = *format;
            let float = f.wFormatTag == FLOAT_TAG
                || (f.wFormatTag == EXTENSIBLE_TAG
                    && f.cbSize >= 22
                    && (format as *const u8).add(24).cast::<GUID>().read_unaligned() == FLOAT_SUBTYPE);
            let channels = usize::from(f.nChannels);
            let (rate, bits) = (f.nSamplesPerSec, f.wBitsPerSample);
            let result = client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, BUFFER_HNS, 0, format, None);
            CoTaskMemFree(Some(format as *const _));
            result?;
            if !(float && bits == 32 || !float && bits == 16) {
                crate::log!("haptics: the pad's mix format is {bits}-bit, not 32-bit float or 16-bit; not played");
                return Ok(());
            }
            if rate != RATE {
                crate::log!("haptics: the pad runs at {rate} Hz, not 48 kHz; haptics play off pitch");
            }
            let size = client.GetBufferSize()?;
            let render: IAudioRenderClient = client.GetService()?;
            client.Start()?;
            let _routed = Routed::new();
            let _streaming = Streaming::new();
            let mut last_felt = None::<Instant>;
            let mut voiced = false;
            let mut hum = Hum { t: 0 };
            // Mixer frames since speech last came in, while too little of it waits to start.
            let mut stale = 0u32;
            let mut band = Band::new();
            let mut mono = vec![0f32; size as usize];
            crate::log!("haptics: playing on {name} over USB ({channels} channels, {rate} Hz, {bits}-bit)");
            let target = TARGET_FRAMES.min(size);
            let mut frames = vec![[0f32; 2]; size as usize];
            let mut mixed = vec![0f32; size as usize * channels];
            loop {
                std::thread::sleep(Duration::from_millis(3));
                let padding = client.GetCurrentPadding()?;
                if padding >= target {
                    continue;
                }
                let mut want = (target - padding) as usize;
                // Speech once a frame and a half is waiting, so one late mixer frame leaves no gap in it.
                let queued = speaker::queued();
                voiced = queued >= if voiced { 1 } else { FRAME * 3 / 2 };
                // A remnant too short to start, left by the end of a call, is dropped once nothing follows it
                // (~30 ms), or it would open the next call.
                stale = if voiced || queued == 0 { 0 } else { stale + 1 };
                if stale > 10 {
                    speaker::clear();
                    stale = 0;
                }
                let felt = {
                    let mut guard = lock();
                    let Some(ring) = guard.as_mut() else { return Ok(()) };
                    ring.trim(BACKLOG);
                    report_drops();
                    // Both streams share the frames: as many of each, or one would get silence put in the middle.
                    if voiced && ring.len > 0 {
                        want = want.min(ring.len).min(queued);
                    }
                    ring.pop_into(&mut frames[..want])
                };
                let heard = if voiced { speaker::drain_into(&mut mono[..want]) } else { 0 };
                if frames[..felt].iter().any(|f| f[0] != 0.0 || f[1] != 0.0) {
                    last_felt = Some(Instant::now());
                }
                // Sounding while anything was felt in the last quarter second.
                sounding(last_felt.is_some_and(|t| t.elapsed() < Duration::from_millis(250)));
                let (heavy, light) = crate::layer::motors();
                let humming = heavy != 0.0 || light != 0.0;
                let got = felt.max(heard).max(if humming { want } else { 0 });
                if got == 0 {
                    // Let the endpoint run dry (it plays silence) rather than add latency.
                    continue;
                }
                let data = render.GetBuffer(got as u32)?;
                let mut gain = f32::from_bits(GAIN.load(Ordering::Relaxed));
                frames[felt..got].fill([0.0; 2]);
                hum.add(&mut frames[..got], 1.0 / gain);
                if BAND.load(Ordering::Relaxed) {
                    for frame in &mut frames[..got] {
                        *frame = band.push([frame[0] * gain, frame[1] * gain]);
                    }
                    gain = 1.0;
                }
                let out = &mut mixed[..got * channels];
                interleave(&frames[..got], gain, channels, out);
                for (&sample, frame) in mono[..heard].iter().zip(out.chunks_exact_mut(channels)) {
                    frame[1] = sample;
                }
                if float {
                    std::ptr::copy_nonoverlapping(out.as_ptr(), data.cast::<f32>(), out.len());
                } else {
                    let data = std::slice::from_raw_parts_mut(data.cast::<i16>(), out.len());
                    for (d, &s) in data.iter_mut().zip(out.iter()) {
                        *d = (s * 32767.0) as i16;
                    }
                }
                render.ReleaseBuffer(got as u32, 0)?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actuators_on_channels_3_and_4() {
        let mut out = [9.0f32; 8];
        interleave(&[[0.5, -0.25], [2.0, 0.0]], 2.0, 4, &mut out);
        assert_eq!(out, [0.0, 0.0, 1.0, -0.5, 0.0, 0.0, 1.0, 0.0]);
    }

    #[test]
    fn the_ring_keeps_the_newest() {
        let mut ring = Ring { data: vec![[0.0; 2]; 4].into_boxed_slice(), start: 0, len: 0 };
        ring.push(&[1.0, 2.0, 3.0, 4.0, 5.0], &[0.0; 5]);
        ring.trim(3);
        let mut out = [[0.0; 2]; 4];
        assert_eq!(ring.pop_into(&mut out), 3);
        assert_eq!(out[..3].iter().map(|f| f[0]).collect::<Vec<_>>(), [3.0, 4.0, 5.0]);
    }

    #[test]
    fn a_speaker_frame_spans_the_block() {
        let samples: [f32; BT_BLOCK] = std::array::from_fn(|i| i as f32);
        let f = speaker_frame(&samples);
        assert_eq!((f[0], f[1]), (0.0, 0.0));
        assert_eq!(f[2 * SPEAKER_FRAMES - 1], (BT_BLOCK - 1) as f32);
    }

    #[test]
    fn bluetooth_samples_are_signed_bytes() {
        let frames = [[1.0f32, -1.0]; BT_BLOCK];
        let mut band = Band::new();
        let mut last = [0i8; HAPTICS_SAMPLES];
        for _ in 0..40 {
            last = bluetooth_samples(&mut band, &frames, 1.0);
        }
        assert!(last[62] > 120 && last[63] < -120, "{last:?}");
    }
}
