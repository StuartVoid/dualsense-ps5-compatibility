//! The one Opus encoder the speaker needs over Bluetooth: CELT only, constant bit rate, interleaved floats.

use std::ffi::{c_int, c_void};

unsafe extern "C" {
    fn opus_encoder_create(fs: i32, channels: c_int, application: c_int, error: *mut c_int) -> *mut c_void;
    fn opus_encode_float(st: *mut c_void, pcm: *const f32, frame_size: c_int, data: *mut u8, max: i32) -> i32;
    fn opus_encoder_ctl(st: *mut c_void, request: c_int, ...) -> c_int;
    fn opus_encoder_destroy(st: *mut c_void);
}

/// `OPUS_APPLICATION_RESTRICTED_LOWDELAY`, then `OPUS_SET_BITRATE`, `_VBR`, `_COMPLEXITY`.
const LOWDELAY: c_int = 2051;
const SET_BITRATE: c_int = 4002;
const SET_VBR: c_int = 4006;
const SET_COMPLEXITY: c_int = 4010;

pub struct Encoder {
    st: *mut c_void,
    channels: usize,
}

// SAFETY: the encoder is used by one thread at a time.
unsafe impl Send for Encoder {}

impl Encoder {
    pub fn new(rate: u32, channels: usize, bitrate: i32, complexity: i32) -> Option<Encoder> {
        let mut error = 0;
        // SAFETY: plain arguments and a place for the error.
        let st = unsafe { opus_encoder_create(rate as i32, channels as c_int, LOWDELAY, &mut error) };
        if st.is_null() || error != 0 {
            return None;
        }
        let encoder = Encoder { st, channels };
        for (request, value) in [(SET_BITRATE, bitrate), (SET_VBR, 0), (SET_COMPLEXITY, complexity)] {
            // SAFETY: a live encoder; each request takes one int.
            if unsafe { opus_encoder_ctl(encoder.st, request, value as c_int) } < 0 {
                return None;
            }
        }
        Some(encoder)
    }

    /// One frame of interleaved samples into `out`: the bytes written.
    pub fn encode(&mut self, pcm: &[f32], out: &mut [u8]) -> Option<usize> {
        let frames = pcm.len() / self.channels;
        // SAFETY: a live encoder; the input and output hold what is passed.
        let n = unsafe { opus_encode_float(self.st, pcm.as_ptr(), frames as c_int, out.as_mut_ptr(), out.len() as i32) };
        (n >= 0).then_some(n as usize)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: the encoder this owns.
        unsafe { opus_encoder_destroy(self.st) };
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn ten_ms_of_stereo_is_one_200_byte_packet() {
        let mut encoder = super::Encoder::new(48_000, 2, 160_000, 0).unwrap();
        let tone: Vec<f32> = (0..960).map(|i| 0.5 * (std::f32::consts::TAU * 1000.0 * (i / 2) as f32 / 48_000.0).sin()).collect();
        let mut packet = [0u8; 400];
        for _ in 0..3 {
            assert_eq!(encoder.encode(&tone, &mut packet), Some(200));
        }
    }
}
