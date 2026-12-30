//! The parts that talk to Windows.

mod http;
mod system;

use std::env;
use std::path::PathBuf;

pub use http::WinHttp;
pub use system::{CHANGED, Com, TRAY_CLASS, WINDOW_CLASS, WinSystem};

use crate::app::App;
use crate::github::GitHub;
use crate::store::Store;

/// The app as it is set up for the current user. It lasts as long as the program runs.
pub fn app() -> &'static App<'static> {
    // Not the Pictures folder: OneDrive likes to upload that one.
    let home = env::var_os("LOCALAPPDATA").map_or_else(env::temp_dir, PathBuf::from).join("WallpaperManager");
    let mut github = GitHub::new(Box::leak(Box::<WinHttp>::default()));
    github.token = env::var("WALLPAPER_GITHUB_TOKEN").ok().filter(|token| !token.is_empty());
    // Lets the end-to-end tests stand in for GitHub.
    if let Ok(server) = env::var("WALLPAPER_GITHUB_SERVER") {
        (github.api, github.raw) = (format!("{server}/api"), format!("{server}/raw"));
        github.media = format!("{server}/media");
    }
    let default_folder = home.join("Wallpapers");
    Box::leak(Box::new(App { store: Store::new(home), github, system: &WinSystem, default_folder }))
}
