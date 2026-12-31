//! The tray icon that runs the slideshow (`--tray`) and the window (without arguments).
//!
//! They are separate processes on purpose: the tray stays tiny because everything the window
//! needs, thumbnails above all, is gone as soon as the window is closed.

#![windows_subsystem = "windows"]
#![allow(non_snake_case)] // The program is called WallpaperManager.exe.

#[cfg(windows)]
mod browse;
#[cfg(windows)]
mod connect;
#[cfg(windows)]
mod decode;
#[cfg(windows)]
mod gallery;
#[cfg(windows)]
mod thumbnails;
#[cfg(windows)]
mod tray;
#[cfg(windows)]
mod ui;
#[cfg(windows)]
mod window;

#[cfg(windows)]
fn main() {
    // Otherwise the folder it was started from, or the USB stick, would be in use all the time. It
    // isn't the program's own folder either, because whatever Preview opens takes this over, and
    // would then be in the way of uninstalling.
    if let Some(home) = std::env::home_dir() {
        let _ = std::env::set_current_dir(home);
    }
    let app = wallpaper_manager::win::app();
    let result = if std::env::args().any(|arg| arg == "--tray") { tray::run(app) } else { window::run(app) };
    if let Err(error) = result {
        ui::show_error(None, &error.message());
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Wallpaper Manager is for Windows.");
}
