//! In-app guest display.
/// Traces clipboard traffic when `HYDROXL_DEBUG_CLIPBOARD` is set.
macro_rules! clip_log {
    ($($arg:tt)*) => {
        if std::env::var_os("HYDROXL_DEBUG_CLIPBOARD").is_some() {
            eprintln!("clipboard: {}", format_args!($($arg)*));
        }
    };
}
pub(crate) use clip_log;

pub mod vnc;

mod damage;
mod dbus;
pub(crate) mod frame;
pub(crate) mod frame_stats;
pub mod geometry;
mod graphics_fd;
pub mod input;
mod keys;
pub(crate) mod scanout;
pub(crate) mod session;
mod spice;
#[cfg(test)]
mod texture_tests;
pub(crate) mod thumbnail;
