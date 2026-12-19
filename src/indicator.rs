//! What the light bar and the player lights show from the game's state: health or stamina, wanted level, stealth,
//! fuel, magazine. Ported from RDTG's DualSense Lightbar Indicator 0.1.0 (`src/indicator.cpp`, GPL-3.0,
//! git.gtahub.st/rdtg/dualsense-lightbar-indicator), with its default colours and timings.

/// What the bar shows when nothing else does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Base {
    /// Only the game's own colours.
    Game,
    Health,
    Stamina,
}

/// Wanted level on the bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wanted {
    Off,
    /// Police blue and red (or blue and off).
    Police,
    /// A colour for each star.
    Stars,
}

/// The player lights under the touchpad.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leds {
    Off,
    /// Wanted stars.
    Wanted,
    /// How full the magazine is, and wanted stars over it.
    Ammo,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub on: bool,
    pub base: Base,
    pub wanted: Wanted,
    /// Police flashes blue and off instead of blue and red.
    pub blue_off: bool,
    pub stealth: bool,
    pub fuel: bool,
    pub leds: Leds,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings { on: true, base: Base::Health, wanted: Wanted::Police, blue_off: false, stealth: true, fuel: true, leds: Leds::Ammo }
    }
}

const HEALTH_FULL: u32 = 0x20D69A;
const HEALTH_LOW: u32 = 0xFF2030;
const STAMINA_FULL: u32 = 0x82DFFF;
const STAMINA_LOW: u32 = 0xFF8500;
const POLICE_BLUE: u32 = 0x0077FF;
const POLICE_RED: u32 = 0xFF2010;
const STARS: [u32; 6] = [0x80DCFF, 0x0035D0, 0xFFDD00, 0xFF8500, 0xFF2010, 0xFF2010];
const NOTICED: u32 = 0xFFDD00;
const AWARE: u32 = 0xFF2010;
const FUEL_FULL: u32 = 0x27E050;
const FUEL_LOW: u32 = 0xFF2010;
const FUEL_FLASHES: u64 = 5;
const FUEL_THRESHOLD: f32 = 0.15;
const EASE_MS: f32 = 350.0;
const FLASH_MS: u64 = 210;
const NOTICE_FLASHES: u64 = 3;
/// Player lights for 0 to 4 steps: none, the middle one, the two inner ones, three, four.
const LAMPS: [u8; 5] = [0, 0x04, 0x0A, 0x15, 0x1B];

/// One reading of the game. `None`: not known (the read failed, or it doesn't apply).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sample {
    pub health: Option<f32>,
    pub stamina: Option<f32>,
    pub fuel: Option<f32>,
    pub suspicion: Option<f32>,
    pub wanted: Option<u32>,
    pub clip_leds: Option<u32>,
    pub detected: bool,
    pub in_vehicle: bool,
}

/// What to show: `None` leaves it to the game (or as it is).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Lights {
    pub rgb: Option<u32>,
    pub leds: Option<u8>,
}

#[derive(Default)]
pub struct State {
    last: u64,
    wanted_start: u64,
    noticed_start: u64,
    detected_start: u64,
    fuel_start: u64,
    stars: u32,
    noticing: bool,
    detected: bool,
    low_fuel: bool,
    source: u8,
    smooth: [f32; 3],
}

fn mix(low: u32, full: u32, level: f32) -> [f32; 3] {
    let t = level.clamp(0.0, 1.0);
    std::array::from_fn(|i| {
        let shift = (2 - i) * 8;
        let (a, b) = (((low >> shift) & 255) as f32, ((full >> shift) & 255) as f32);
        a + (b - a) * t
    })
}

fn pack(c: [f32; 3]) -> u32 {
    c.iter().fold(0, |rgb, v| rgb << 8 | v.round().clamp(0.0, 255.0) as u32)
}

pub fn evaluate(sample: &Sample, cfg: &Settings, now: u64, s: &mut State) -> Lights {
    if !cfg.on {
        *s = State::default();
        return Lights::default();
    }
    let on = |since: u64| (now.saturating_sub(since) / FLASH_MS) % 2 == 0;
    let stars = sample.wanted.unwrap_or(0).min(6);
    if stars != s.stars {
        s.wanted_start = now;
    }
    s.stars = stars;

    let noticing = cfg.stealth && sample.suspicion.is_some_and(|v| v > 0.0);
    let detected = cfg.stealth && sample.suspicion.is_some() && sample.detected;
    if noticing && !s.noticing {
        s.noticed_start = now;
    }
    if detected && !s.detected {
        s.detected_start = now;
    }
    s.noticing = noticing;
    s.detected = detected;

    let fuel = cfg.fuel && sample.in_vehicle && sample.fuel.is_some();
    let low_fuel = fuel && sample.fuel.is_some_and(|f| f <= FUEL_THRESHOLD);
    if low_fuel && !s.low_fuel {
        s.fuel_start = now;
    }
    s.low_fuel = low_fuel;

    let mut out = Lights::default();
    let wanted_leds = matches!(cfg.leds, Leds::Wanted | Leds::Ammo);
    if wanted_leds && stars > 0 {
        let step = if stars <= 4 { stars } else if on(s.wanted_start) { 4 } else { stars - 4 };
        out.leds = Some(LAMPS[step as usize]);
    } else if cfg.leds == Leds::Ammo
        && let Some(clip) = sample.clip_leds
    {
        out.leds = Some(LAMPS[clip.min(4) as usize]);
    }

    let (mut low, mut full, mut level, mut source) = (0, 0, 1.0, 0u8);
    if cfg.wanted != Wanted::Off && stars > 0 {
        source = 1;
        full = if cfg.wanted == Wanted::Police {
            if on(s.wanted_start) { POLICE_BLUE } else if cfg.blue_off { 0 } else { POLICE_RED }
        } else if stars == 6 && !on(s.wanted_start) {
            0
        } else {
            STARS[stars as usize - 1]
        };
        low = full;
    } else if detected {
        source = 2;
        full = if now - s.detected_start < 2 * FLASH_MS * NOTICE_FLASHES {
            if on(s.detected_start) { NOTICED } else { 0 }
        } else {
            AWARE
        };
        low = full;
    } else if noticing {
        source = 3;
        full = NOTICED;
        level = if now - s.noticed_start < 100 { 0.0 } else { sample.suspicion.unwrap_or(0.0) };
    } else if fuel {
        source = 4;
        (low, full, level) = (FUEL_LOW, FUEL_FULL, sample.fuel.unwrap_or(1.0));
    } else if cfg.base == Base::Health
        && let Some(h) = sample.health
    {
        source = 5;
        (low, full, level) = (HEALTH_LOW, HEALTH_FULL, h);
    } else if cfg.base == Base::Stamina
        && let Some(st) = sample.stamina
    {
        source = 6;
        (low, full, level) = (STAMINA_LOW, STAMINA_FULL, st);
    }

    let desired = mix(low, full, level);
    if source <= 2 || source != s.source {
        s.smooth = desired;
    } else {
        let factor = 1.0 - (-((now - s.last) as f32) / EASE_MS).exp();
        for c in 0..3 {
            s.smooth[c] += (desired[c] - s.smooth[c]) * factor;
        }
    }
    s.source = source;
    s.last = now;
    if source != 0 {
        out.rgb = Some(pack(s.smooth));
    }
    if source == 4 && low_fuel && now - s.fuel_start < 2 * FLASH_MS * FUEL_FLASHES && !on(s.fuel_start) {
        out.rgb = Some(0);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_fades_and_wanted_flashes_over_it() {
        let cfg = Settings::default();
        let mut s = State::default();
        let full = Sample { health: Some(1.0), ..Default::default() };
        assert_eq!(evaluate(&full, &cfg, 1000, &mut s).rgb, Some(HEALTH_FULL));
        let low = Sample { health: Some(0.0), ..Default::default() };
        let mut later = State::default();
        assert_eq!(evaluate(&low, &cfg, 1000, &mut later).rgb, Some(HEALTH_LOW));
        let wanted = Sample { health: Some(1.0), wanted: Some(2), ..Default::default() };
        let mut w = State::default();
        assert_eq!(evaluate(&wanted, &cfg, 1000, &mut w).rgb, Some(POLICE_BLUE));
        assert_eq!(evaluate(&wanted, &cfg, 1000 + FLASH_MS, &mut w).rgb, Some(POLICE_RED));
    }

    #[test]
    fn player_lights_show_stars_over_the_magazine() {
        let cfg = Settings::default();
        let mut s = State::default();
        let ammo = Sample { clip_leds: Some(2), ..Default::default() };
        assert_eq!(evaluate(&ammo, &cfg, 0, &mut s).leds, Some(0x0A));
        let both = Sample { clip_leds: Some(2), wanted: Some(3), ..Default::default() };
        assert_eq!(evaluate(&both, &cfg, 0, &mut s).leds, Some(0x15));
        let off = Settings { leds: Leds::Off, ..cfg };
        assert_eq!(evaluate(&both, &off, 0, &mut s).leds, None);
    }

    #[test]
    fn low_fuel_flashes_then_holds_and_game_base_shows_nothing() {
        let cfg = Settings::default();
        let mut s = State::default();
        let car = Sample { fuel: Some(0.1), in_vehicle: true, ..Default::default() };
        assert_eq!(evaluate(&car, &cfg, 0, &mut s).rgb, Some(pack(mix(FUEL_LOW, FUEL_FULL, 0.1))));
        assert_eq!(evaluate(&car, &cfg, FLASH_MS, &mut s).rgb, Some(0));
        let game = Settings { base: Base::Game, ..cfg };
        assert_eq!(evaluate(&Sample { health: Some(1.0), ..Default::default() }, &game, 0, &mut State::default()), Lights::default());
    }
}
