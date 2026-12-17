//! `dualsense-ps5.log` beside the mod: one line per event, with the seconds since the mod started.

use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static FILE: Mutex<Option<std::fs::File>> = Mutex::new(None);
static START: OnceLock<Instant> = OnceLock::new();

pub fn open(path: &std::path::Path) {
    START.get_or_init(Instant::now);
    *FILE.lock().unwrap_or_else(|e| e.into_inner()) = std::fs::File::create(path).ok();
}

pub fn line(text: std::fmt::Arguments) {
    let at = START.get_or_init(Instant::now).elapsed().as_secs_f32();
    if let Some(file) = FILE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        let _ = writeln!(file, "[{at:9.3}] {text}");
    }
}

#[macro_export]
macro_rules! log {
    ($($t:tt)*) => { $crate::log::line(format_args!($($t)*)) };
}
