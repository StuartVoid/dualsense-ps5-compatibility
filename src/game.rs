//! The game's state for the indicator, read through ViceHook's script commands (a script of ours on the game's
//! script thread). Without ViceHook the bar shows only the game's own colours. The reads are those of RDTG's
//! DualSense Lightbar Indicator 0.1.0 (`src/plugin.cpp`, GPL-3.0), by their 1.0.2.1 ids.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

use crate::indicator::{self, Base, Leds, Sample, Settings, Wanted};

const PLAYER_PED: u64 = 0x6471F11FF69D8A77;
const PLAYER_INDEX: u64 = 0x26A8372BB81C7A4F;
const HEALTH: u64 = 0x158C3F087DC97878;
const MAX_HEALTH: u64 = 0x92E8F3C3EA28A89F;
const STAMINA: u64 = 0x76C5574A88A5E358;
const MAX_STAMINA: u64 = 0x49EC11AA34BD501D;
const WANTED: u64 = 0xF6740262543ACD06;
const PED_VEHICLE: u64 = 0xE5D157829F6B52FE;
const PED_SEATED: u64 = 0x86DCF03D57F755E2;
const PETROL: u64 = 0x9D3825FF88C2ACF0;
const WEAPON_GUID: u64 = 0xC498B5E24B6DE1D7;
const WEAPON_TYPE: u64 = 0xDCE05283B904C370;
const CLIP_AMMO: u64 = 0x767F0AE99870FF7A;
const CLIP_MAX: u64 = 0x15769D055C723003;
const SUSPICIOUS: u64 = 0xCE3B788D5B3C6F40;
const SUSPICION_LEVEL: u64 = 0x54EB353FB695866D;
const COMBAT: u64 = 0x9959D871B7A60E03;

type Register = unsafe extern "C" fn(HMODULE, extern "C" fn());
type Wait = unsafe extern "C" fn(u32);
type Init = unsafe extern "C" fn(u64);
type Push = unsafe extern "C" fn(u64);
type Call = unsafe extern "C" fn() -> *const u64;
type Exists = unsafe extern "C" fn(u64) -> i32;
type WorldAll = unsafe extern "C" fn(i32, *mut [u64; 2], i32) -> i32;

struct Vh {
    wait: Wait,
    init: Init,
    push: Push,
    call: Call,
    exists: Exists,
    world: Option<WorldAll>,
}

static VH: std::sync::OnceLock<Vh> = std::sync::OnceLock::new();
static MODULE: AtomicUsize = AtomicUsize::new(0);
static SETTINGS: Mutex<Option<Settings>> = Mutex::new(None);

type Cells = [u64; 2];

fn vh() -> &'static Vh {
    VH.get().expect("set before the script runs")
}

/// A script command: its first `n` result cells, `None` when it is missing or gave nothing.
fn call(id: u64, args: &[u64], n: usize) -> Option<Cells> {
    let v = vh();
    // SAFETY: ViceHook's exports, on its script fiber.
    unsafe {
        if (v.exists)(id) == 0 {
            return None;
        }
        (v.init)(id);
        for a in args {
            (v.push)(*a);
        }
        let out = (v.call)();
        if out.is_null() {
            return None;
        }
        Some([if n > 0 { *out } else { 0 }, if n > 1 { *out.add(1) } else { 0 }])
    }
}

fn float(cell: u64) -> f32 {
    f32::from_bits(cell as u32)
}

fn ratio(level: f32, max: f32) -> Option<f32> {
    (level.is_finite() && max.is_finite() && max > 0.0 && level >= 0.0).then(|| (level / max).clamp(0.0, 1.0))
}

fn valid(c: &Cells) -> bool {
    c[0] | c[1] != 0
}

#[derive(Default)]
struct Stealth {
    observer: Cells,
    suspicion: Option<f32>,
    detected: bool,
    last: Option<Instant>,
}

impl Stealth {
    fn read(&mut self, ped: &Cells) {
        let alert = call(PLAYER_INDEX, &[], 1).and_then(|i| call(SUSPICIOUS, &[i[0]], 1));
        let Some(alert) = alert else {
            *self = Stealth { last: self.last, ..Default::default() };
            return;
        };
        if alert[0] & 0xFF != 0
            && let Some(world) = vh().world
        {
            let mut peds = [[0u64; 2]; 96];
            // SAFETY: ViceHook's export with our buffer of 96 entities.
            let n = unsafe { world(0, peds.as_mut_ptr(), peds.len() as i32) }.clamp(0, 96) as usize;
            let mut max = 0.0f32;
            for npc in peds[..n].iter().filter(|p| valid(p) && *p != ped) {
                if let Some(r) = call(SUSPICION_LEVEL, &[npc[0], npc[1]], 1) {
                    let mut level = float(r[0]);
                    if level.is_finite() && (0.0..=100.0).contains(&level) {
                        if level > 1.0 {
                            level *= 0.01;
                        }
                        if level > max {
                            self.observer = *npc;
                            max = level;
                        }
                    }
                }
            }
            if max > 0.0 {
                self.suspicion = Some(max);
                self.detected = max >= 0.999;
                return;
            }
        }
        if valid(&self.observer)
            && self.suspicion.is_some()
            && call(COMBAT, &[self.observer[0], self.observer[1], ped[0], ped[1]], 1).is_some_and(|c| c[0] & 0xFF != 0)
        {
            self.detected = true;
            return;
        }
        *self = Stealth { last: self.last, ..Default::default() };
    }
}

fn sample(cfg: &Settings, stealth: &mut Stealth) -> Sample {
    let mut s = Sample::default();
    let Some(ped) = call(PLAYER_PED, &[], 2).filter(valid) else { return s };
    let [lo, hi] = ped;
    match cfg.base {
        Base::Health => {
            if let (Some(v), Some(m)) = (call(HEALTH, &[lo, hi], 1), call(MAX_HEALTH, &[lo, hi, 0], 1)) {
                s.health = ratio(v[0] as i32 as f32, m[0] as i32 as f32);
            }
        }
        Base::Stamina => {
            if let (Some(v), Some(m)) = (call(STAMINA, &[lo, hi], 1), call(MAX_STAMINA, &[lo, hi], 1)) {
                s.stamina = ratio(float(v[0]), float(m[0]));
            }
        }
        Base::Game => {}
    }
    if cfg.wanted != Wanted::Off || cfg.leds != Leds::Off {
        s.wanted = call(WANTED, &[lo, hi], 1).map(|w| w[0]).filter(|w| *w <= 6).map(|w| w as u32);
    }
    if cfg.leds == Leds::Ammo {
        #[repr(C, align(16))]
        struct Guid([u64; 2]);
        let mut guid = Guid([0; 2]);
        let mut current: i32 = -1;
        let g = &mut guid as *mut Guid as u64;
        if call(WEAPON_GUID, &[lo, hi, g], 1).is_some_and(|r| r[0] & 0xFF != 0) && valid(&guid.0) {
            let weapon = call(WEAPON_TYPE, &[lo, hi, g], 1);
            let read = call(CLIP_AMMO, &[lo, hi, &mut current as *mut i32 as u64, g], 1);
            let max = weapon.and_then(|w| call(CLIP_MAX, &[lo, hi, w[0] as u32 as u64], 1));
            if read.is_some_and(|r| r[0] & 0xFF != 0)
                && current >= 0
                && let Some(fill) = max.and_then(|m| ratio(current as f32, m[0] as i32 as f32))
            {
                s.clip_leds = Some((fill * 4.0).ceil() as u32);
            }
        }
    }
    if cfg.fuel
        && let Some(veh) = call(PED_VEHICLE, &[lo, hi, 0], 2).filter(valid)
        && call(PED_SEATED, &[lo, hi, veh[0], veh[1]], 1).is_some_and(|r| r[0] & 0xFF != 0)
    {
        let (mut capacity, mut level) = (0.0f32, -1.0f32);
        s.in_vehicle = true;
        if call(PETROL, &[veh[0], veh[1], &mut capacity as *mut f32 as u64, &mut level as *mut f32 as u64], 0).is_some() {
            s.fuel = ratio(level, capacity);
        }
    }
    if cfg.stealth {
        if stealth.last.is_none_or(|t| t.elapsed() >= Duration::from_millis(175)) {
            stealth.read(&ped);
            stealth.last = Some(Instant::now());
        }
        s.suspicion = stealth.suspicion;
        s.detected = stealth.detected;
    }
    s
}

extern "C" fn script() {
    let cfg = SETTINGS.lock().unwrap_or_else(|e| e.into_inner()).unwrap_or_default();
    let mut state = indicator::State::default();
    let mut stealth = Stealth::default();
    let start = Instant::now();
    loop {
        let now = start.elapsed().as_millis() as u64;
        let s = sample(&cfg, &mut stealth);
        crate::lights::set_indicator(indicator::evaluate(&s, &cfg, now, &mut state));
        // SAFETY: ViceHook's export, in its script fiber.
        unsafe { (vh().wait)(40) };
    }
}

/// Starts the indicator once ViceHook is there (it may load after us): looked for for 5 minutes.
pub fn start(module: HMODULE, cfg: Settings) {
    MODULE.store(module as usize, Ordering::Relaxed);
    *SETTINGS.lock().unwrap_or_else(|e| e.into_inner()) = Some(cfg);
    std::thread::spawn(|| {
        let name: Vec<u16> = "ViceHook.dll\0".encode_utf16().collect();
        let since = Instant::now();
        loop {
            // SAFETY: a terminated name; ViceHook stays loaded while the game runs.
            let m = unsafe { GetModuleHandleW(name.as_ptr()) };
            if !m.is_null() {
                // SAFETY: ViceHook's exports by their names in sdk/inc/main.h.
                let f = |n: &[u8]| unsafe { GetProcAddress(m, n.as_ptr()) };
                let found = (|| {
                    Some((
                        f(b"scriptRegister\0")?,
                        Vh {
                            wait: unsafe { std::mem::transmute::<_, Wait>(f(b"scriptWait\0")?) },
                            init: unsafe { std::mem::transmute::<_, Init>(f(b"nativeInit\0")?) },
                            push: unsafe { std::mem::transmute::<_, Push>(f(b"nativePush64\0")?) },
                            call: unsafe { std::mem::transmute::<_, Call>(f(b"nativeCall\0")?) },
                            exists: unsafe { std::mem::transmute::<_, Exists>(f(b"nativeExists\0")?) },
                            world: f(b"worldGetAll\0").map(|p| unsafe { std::mem::transmute::<_, WorldAll>(p) }),
                        },
                    ))
                })();
                match found {
                    Some((register, vh)) => {
                        let _ = VH.set(vh);
                        let register: Register = unsafe { std::mem::transmute(register) };
                        // SAFETY: our module, a script main that loops and waits.
                        unsafe { register(MODULE.load(Ordering::Relaxed) as HMODULE, script) };
                        crate::log!("light bar indicator: running as a ViceHook script");
                    }
                    None => crate::log!("light bar indicator: this ViceHook lacks script commands; only the game's colours"),
                }
                return;
            }
            if since.elapsed() > Duration::from_secs(300) {
                crate::log!("light bar indicator: no ViceHook in 5 minutes; only the game's colours");
                return;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    });
}
