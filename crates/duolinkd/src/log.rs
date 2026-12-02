//! Minimal leveled logging to stderr (systemd's journal picks it up).
//! Level comes from `DUOLINK_LOG` = error | warn | info | debug (default info).

use std::sync::atomic::{AtomicU8, Ordering};

pub static LEVEL: AtomicU8 = AtomicU8::new(2);

pub fn init() {
    let level = match std::env::var("DUOLINK_LOG").as_deref() {
        Ok("error") => 0,
        Ok("warn") => 1,
        Ok("debug") => 3,
        _ => 2,
    };
    LEVEL.store(level, Ordering::Relaxed);
}

pub fn enabled(level: u8) -> bool {
    level <= LEVEL.load(Ordering::Relaxed)
}

#[macro_export]
macro_rules! warn { ($($t:tt)*) => { if $crate::log::enabled(1) { eprintln!("warn: {}", format_args!($($t)*)); } } }
#[macro_export]
macro_rules! info { ($($t:tt)*) => { if $crate::log::enabled(2) { eprintln!("info: {}", format_args!($($t)*)); } } }
#[macro_export]
macro_rules! debug { ($($t:tt)*) => { if $crate::log::enabled(3) { eprintln!("debug: {}", format_args!($($t)*)); } } }
