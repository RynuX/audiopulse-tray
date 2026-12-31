//! AudioPulse Tray : moniteur audio dans la zone de notification Windows.

// Pas de console en release.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
// Hors Windows, seul le code testable est compilé : le reste paraît inutilisé.
#![cfg_attr(not(windows), allow(dead_code))]

mod activity;
mod analysis;
mod bitstream;
mod channels;
mod config;
mod history;
mod media;
mod model;
mod mpc;
mod openfile;
mod options;
mod rules;
mod surround;
mod update;
mod upmix;
mod video;
mod vlc;
mod vlc_module;

#[cfg(windows)]
mod win;

#[cfg(windows)]
fn main() {
    win::app::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("AudioPulse Tray ne fonctionne que sous Windows 10/11.");
    std::process::exit(1);
}
