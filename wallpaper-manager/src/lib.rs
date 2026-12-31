//! Core of Wallpaper Manager, shared by the `wallpaper` command, the tray and the window.

pub mod app;
mod base64;
pub mod cli;
pub mod desktop;
pub mod error;
mod files;
pub mod github;
mod hash;
pub mod monitor;
pub mod names;
pub mod own;
pub mod picture;
pub mod preview;
pub mod rotation;
pub mod source;
pub mod store;
pub mod sync;
#[cfg(test)]
mod testing;
pub mod text;
pub mod upload;
pub mod url;
#[cfg(windows)]
pub mod win;

pub use error::{Error, Result};

#[cfg(test)]
mod tests {
    /// The workflow turns them into the text of the release.
    #[test]
    fn this_version_has_release_notes() {
        let heading = format!("## {}", env!("CARGO_PKG_VERSION"));
        assert!(include_str!("../CHANGELOG.md").lines().any(|line| line == heading), "{heading} is missing");
    }
}
