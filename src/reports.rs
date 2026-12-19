//! The DualSense output reports this mod writes. Each one sets only the fields whose enable bits it carries, so it
//! leaves the motors, triggers and light bar the layer sets as they are.

/// CRC-32 (IEEE) as Sony's Bluetooth output reports carry it.
pub fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = !0u32;
    for byte in parts.iter().flat_map(|p| p.iter()) {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

/// Actuator samples in one Bluetooth haptics report: 32 stereo frames at 3 kHz, signed bytes, left first.
pub const HAPTICS_SAMPLES: usize = 64;

/// The Bluetooth haptics report (0x32, 142 bytes): a control packet with a running `counter`, then the samples.
/// The layout is Sdore's research in SAxense (https://apps.sdore.me/SAxense). Padded to `length`.
pub fn haptics_report(counter: u8, samples: &[i8; HAPTICS_SAMPLES], length: usize) -> Vec<u8> {
    let mut r = vec![0u8; 142];
    r[0] = 0x32;
    r[1] = counter << 4;
    r[2..11].copy_from_slice(&[0x91, 7, 0xFE, 0, 0, 0, 0, 0xFF, counter]);
    r[11] = 0x92;
    r[12] = HAPTICS_SAMPLES as u8;
    for (to, &sample) in r[13..].iter_mut().zip(samples) {
        *to = sample as u8;
    }
    end_report(r, length)
}

/// The same with one 10 ms Opus frame for the speaker (0x36, 398 bytes), as DS5Dongle
/// (github.com/awalol/DS5Dongle, MIT) sends it.
pub fn speaker_report(counter: u8, samples: &[i8; HAPTICS_SAMPLES], opus: &[u8; 200], length: usize) -> Vec<u8> {
    let mut r = vec![0u8; 398];
    r[0] = 0x36;
    r[1] = counter << 4;
    r[2..11].copy_from_slice(&[0x91, 7, 0xFE, 48, 48, 48, 48, 48, counter]);
    r[11] = 0x92;
    r[12] = HAPTICS_SAMPLES as u8;
    for (to, &sample) in r[13..].iter_mut().zip(samples) {
        *to = sample as u8;
    }
    r[77] = 0x93;
    r[78] = opus.len() as u8;
    r[79..79 + opus.len()].copy_from_slice(opus);
    end_report(r, length)
}

/// The CRC in the last four bytes, then padded to `length`.
fn end_report(mut r: Vec<u8>, length: usize) -> Vec<u8> {
    let body = r.len() - 4;
    let crc = crc32(&[&[0xA2], &r[..body]]);
    r[body..].copy_from_slice(&crc.to_le_bytes());
    r.resize(length.max(body + 4), 0);
    r
}

/// What a report says of the pad's audio.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Audio {
    /// Nothing.
    Untouched,
    /// The speaker's volume, and the output path to the speaker.
    Speaker,
    /// The output path back to the pad's own (headphones).
    Restored,
}

/// The state report (USB 0x02, Bluetooth 0x31) with `audio` and `lights` (light bar, player lights). No motor or
/// trigger bit is set, and neither of the two vibration-emulation bits: the pad keeps its actuators for
/// the haptics streamed to it.
pub fn state_report(bluetooth: bool, length: usize, audio: Audio, lights: crate::lights::Shown) -> Vec<u8> {
    let mut r = vec![0u8; if bluetooth { 78 } else { length.max(48) }];
    let common = if bluetooth {
        r[0] = 0x31;
        r[2] = 0x10;
        3
    } else {
        r[0] = 0x02;
        1
    };
    let e = &mut r[common..];
    match audio {
        Audio::Untouched => {}
        Audio::Speaker => {
            // Enable bits for the audio control (0x80) and speaker volume (0x20); volume; path 3 (speaker) with
            // noise cancelling on, without which the pad turns its speaker down (DS5Dongle #263).
            e[0] |= 0x80 | 0x20;
            e[5] = 0x64;
            e[7] = (e[7] & !0x30) | 0x30 | 0x08;
        }
        Audio::Restored => {
            e[0] |= 0x80;
            e[7] &= !0x30;
        }
    }
    crate::lights::apply(e, lights);
    if bluetooth {
        let crc = crc32(&[&[0xA2], &r[..74]]);
        r[74..78].copy_from_slice(&crc.to_le_bytes());
        r.resize(length.max(78), 0);
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_crc_is_ieee_crc_32() {
        assert_eq!(crc32(&[b"1234", b"56789"]), 0xCBF4_3926);
    }

    #[test]
    fn a_haptics_report_is_laid_out_as_the_pad_reads_it() {
        let mut samples = [0i8; HAPTICS_SAMPLES];
        samples[0] = 1;
        samples[63] = -1;
        let r = haptics_report(7, &samples, 547);
        assert_eq!(r.len(), 547);
        assert_eq!(&r[..13], &[0x32, 0x70, 0x91, 7, 0xFE, 0, 0, 0, 0, 0xFF, 7, 0x92, 64]);
        assert_eq!((r[13], r[76], r[77]), (1, 0xFF, 0));
        assert_eq!(r[138..142], crc32(&[&[0xA2], &r[..138]]).to_le_bytes());
        assert_eq!(haptics_report(0, &samples, 78).len(), 142);
    }

    #[test]
    fn a_speaker_report_carries_the_haptics_and_one_opus_frame() {
        let r = speaker_report(17, &[5; HAPTICS_SAMPLES], &[0xAB; 200], 547);
        assert_eq!(&r[..13], &[0x36, 0x10, 0x91, 7, 0xFE, 48, 48, 48, 48, 48, 17, 0x92, 64]);
        assert_eq!((r[13], r[76], r[77], r[78]), (5, 5, 0x93, 200));
        assert_eq!((r[79], r[278], r[279]), (0xAB, 0xAB, 0));
        assert_eq!(r[394..398], crc32(&[&[0xA2], &r[..394]]).to_le_bytes());
    }

    #[test]
    fn state_reports_set_only_audio_and_the_light() {
        let one = crate::lights::Shown { rgb: None, leds: Some(0x04) };
        let r = state_report(true, 547, Audio::Speaker, one);
        assert_eq!(r.len(), 547);
        assert_eq!((r[0], r[2], r[3], r[4], r[8], r[10], r[46]), (0x31, 0x10, 0xA0, 0x10, 0x64, 0x38, 0x04));
        assert_eq!(r[74..78], crc32(&[&[0xA2], &r[..74]]).to_le_bytes());
        let none = crate::lights::Shown::default();
        let r = state_report(false, 48, Audio::Restored, none);
        assert_eq!((r[0], r[1], r[2], r[8]), (0x02, 0x80, 0, 0));
        assert!(state_report(false, 64, Audio::Untouched, none)[1..].iter().all(|&b| b == 0));
    }
}
