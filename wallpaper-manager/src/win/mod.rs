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

/// Gives `action` the app as it is set up for the current user.
pub fn with_app<T>(action: impl FnOnce(&App) -> T) -> T {
    // Not the Pictures folder: OneDrive likes to upload that one.
    let home = env::var_os("LOCALAPPDATA").map_or_else(env::temp_dir, PathBuf::from).join("WallpaperManager");
    let http = WinHttp::default();
    let mut github = GitHub::new(&http);
    github.token = env::var("WALLPAPER_GITHUB_TOKEN").ok().filter(|token| !token.is_empty());
    // Lets the end-to-end tests stand in for GitHub.
    if let Ok(server) = env::var("WALLPAPER_GITHUB_SERVER") {
        (github.api, github.raw) = (format!("{server}/api"), format!("{server}/raw"));
        github.media = format!("{server}/media");
    }
    action(&App {
        store: Store::new(home.clone()),
        github,
        system: &WinSystem,
        default_folder: home.join("Wallpapers"),
    })
}
