//! Core of Wallpaper Manager, shared by the `wallpaper` command, the tray and the window.

pub mod app;
pub mod cli;
pub mod error;
mod files;
pub mod github;
mod hash;
pub mod names;
pub mod rotation;
pub mod source;
pub mod store;
pub mod sync;
#[cfg(test)]
mod testing;
pub mod text;
pub mod url;
#[cfg(windows)]
pub mod win;

pub use error::{Error, Result};
