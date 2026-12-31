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
    /// Its repository is one with wallpapers, and some people have it as a collection.
    #[test]
    fn nothing_in_this_folder_is_taken_for_a_wallpaper() {
        let mut folders = vec![std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap().map(|entry| entry.unwrap()) {
                let name = entry.file_name().into_string().unwrap();
                if entry.file_type().unwrap().is_dir() {
                    folders.extend((name != "target" && !name.starts_with('.')).then(|| entry.path()));
                } else {
                    assert!(!crate::github::is_wallpaper(&name), "{}", entry.path().display());
                }
            }
        }
    }

    /// The workflow turns them into the text of the release.
    #[test]
    fn this_version_has_release_notes() {
        let heading = format!("## {}", env!("CARGO_PKG_VERSION"));
        assert!(include_str!("../CHANGELOG.md").lines().any(|line| line == heading), "{heading} is missing");
    }
}
