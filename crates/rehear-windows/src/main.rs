//! rehear. for Windows — keeps a rolling buffer of the last minutes of system audio and
//! microphone and saves "what just happened" from the notification area.

#![cfg_attr(all(windows, not(debug_assertions), not(test)), windows_subsystem = "windows")]
#![allow(clippy::needless_range_loop, clippy::new_ret_no_self, clippy::type_complexity, clippy::enum_variant_names)]

#[cfg(windows)]
mod app;
#[cfg(windows)]
mod autostart;
#[cfg(windows)]
mod capture;
#[cfg(windows)]
mod controller;
#[cfg(windows)]
mod devices;
#[cfg(windows)]
mod hotkeys;
#[cfg(windows)]
mod log;
#[cfg(windows)]
mod mf;
#[cfg(windows)]
mod paths;
#[cfg(windows)]
mod resources;
#[cfg(windows)]
mod settings_window;
#[cfg(windows)]
mod theme;
#[cfg(windows)]
mod tray;
#[cfg(windows)]
mod util;

#[cfg(windows)]
fn main() {
    let code = app::run();
    std::process::exit(code);
}

#[cfg(not(windows))]
fn main() {
    eprintln!("rehear-windows só roda no Windows. O núcleo (rehear-core) compila e testa em qualquer sistema.");
}
