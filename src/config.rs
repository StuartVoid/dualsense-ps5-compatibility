//! `dualsense-ps5.ini`, read once when the game starts.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Config {
    /// The game's haptic sounds on the pad's actuators (USB audio, or Bluetooth reports).
    pub haptics: bool,
    /// Our gain on them in dB, -24 to 24; `None`: 8 dB, or 0 dB when `ps5_feel` puts the game's own +20 dB in.
    pub haptics_gain_db: Option<f32>,
    /// The PS5's haptic gain and band limit, engine haptics, motor levels, player 1 light.
    pub ps5_feel: bool,
    /// The PS5's Adaptive Speed Limiter.
    pub speed_limiter: bool,
    /// Phone, calls and police radio on the pad's speaker.
    pub speaker: bool,
    /// The speaker's sound, in percent of the game's level (0 to 100).
    pub speaker_volume: u8,
    /// A log line for each haptic sound the game mixes.
    pub log_haptics: bool,
    /// The light bar and player lights (`indicator.rs`).
    pub lights: crate::indicator::Settings,
}

impl Default for Config {
    fn default() -> Config {
        Config { haptics: true, haptics_gain_db: None, ps5_feel: true, speed_limiter: false, speaker: true, speaker_volume: 100, log_haptics: false, lights: Default::default() }
    }
}

impl Config {
    pub fn parse(text: &str) -> Config {
        let mut c = Config::default();
        for line in text.lines() {
            let line = line.trim();
            let Some((key, value)) = line.split_once('=') else { continue };
            if line.starts_with(';') || line.starts_with('#') {
                continue;
            }
            let value = value.trim();
            let on = value == "1" || value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("on");
            match key.trim() {
                "haptics" => c.haptics = on,
                "haptics_gain_db" => {
                    c.haptics_gain_db = value.parse::<f32>().ok().filter(|v| v.is_finite()).map(|v| v.clamp(-24.0, 24.0))
                }
                "ps5_feel" => c.ps5_feel = on,
                "speed_limiter" => c.speed_limiter = on,
                "speaker" => c.speaker = on,
                "log_haptics" => c.log_haptics = on,
                "lightbar" => c.lights.on = on,
                "lightbar_base" => {
                    use crate::indicator::Base;
                    c.lights.base = match value.to_ascii_lowercase().as_str() {
                        "stamina" => Base::Stamina,
                        "game" => Base::Game,
                        _ => Base::Health,
                    }
                }
                "lightbar_wanted" => {
                    use crate::indicator::Wanted;
                    c.lights.wanted = match value.to_ascii_lowercase().as_str() {
                        "off" | "0" => Wanted::Off,
                        "stars" => Wanted::Stars,
                        _ => Wanted::Police,
                    }
                }
                "lightbar_police" => c.lights.blue_off = value.eq_ignore_ascii_case("blue_off"),
                "lightbar_stealth" => c.lights.stealth = on,
                "lightbar_fuel" => c.lights.fuel = on,
                "player_lights" => {
                    use crate::indicator::Leds;
                    c.lights.leds = match value.to_ascii_lowercase().as_str() {
                        "off" | "0" => Leds::Off,
                        "wanted" => Leds::Wanted,
                        _ => Leds::Ammo,
                    }
                }
                "speaker_volume" => {
                    if let Ok(v) = value.parse::<u32>() {
                        c.speaker_volume = v.min(100) as u8;
                    }
                }
                _ => {}
            }
        }
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        let c = Config::parse("[dualsense-ps5]\nhaptics=0\n; speaker=0\nspeed_limiter=1\nhaptics_gain_db=40\n");
        assert_eq!(
            c,
            Config { haptics: false, haptics_gain_db: Some(24.0), ps5_feel: true, speed_limiter: true, speaker: true, speaker_volume: 100, log_haptics: false, lights: Default::default() }
        );
        let l = Config::parse("lightbar_base=stamina\nplayer_lights=wanted\nlightbar_fuel=0\n").lights;
        assert_eq!((l.base, l.leds, l.fuel), (crate::indicator::Base::Stamina, crate::indicator::Leds::Wanted, false));
        assert_eq!(Config::parse("haptics_gain_db=\n").haptics_gain_db, None);
    }
}
