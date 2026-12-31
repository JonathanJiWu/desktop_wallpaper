//! Settings and slideshow progress, shared by every running part of the app.

use std::fs::{self, File};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::monitor::Image;
use crate::picture::Sizes;
use crate::rotation::{Rotation, Scene};
use crate::source::Source;
use crate::{Result, files};

/// A week, in minutes.
pub const MAX_INTERVAL: u32 = 7 * 24 * 60;

/// How Windows fits a wallpaper to the screen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Fill,
    Fit,
    Stretch,
    Center,
    Tile,
    Span,
}

impl Mode {
    pub const ALL: [Mode; 6] = [Mode::Fill, Mode::Fit, Mode::Stretch, Mode::Center, Mode::Tile, Mode::Span];

    pub fn name(self) -> &'static str {
        ["Fill", "Fit", "Stretch", "Center", "Tile", "Span"][self as usize]
    }

    pub fn parse(text: &str) -> Option<Mode> {
        Self::ALL.into_iter().find(|mode| mode.name().eq_ignore_ascii_case(text))
    }
}

/// Where wallpapers go that are picked one by one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Destination {
    #[default]
    Both,
    Pc,
    Repository,
}

impl Destination {
    pub const ALL: [Destination; 3] = [Destination::Both, Destination::Pc, Destination::Repository];

    pub fn is_on_pc(self) -> bool {
        self != Destination::Repository
    }

    pub fn is_in_repository(self) -> bool {
        self != Destination::Pc
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub slideshow: bool,
    pub interval_minutes: u32,
    pub mode: Mode,
    /// Most megabytes to download per collection; null for no limit.
    pub limit_mb: Option<u32>,
    /// Where wallpapers are kept; null for the default.
    pub folder: Option<PathBuf>,
    /// The user's own repository, or a folder in it, where wallpapers can be added; null if there
    /// is none.
    pub repository: Option<Source>,
    pub add_to: Destination,
    pub collections: Vec<Collection>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            slideshow: true,
            interval_minutes: 30,
            mode: Mode::Fill,
            limit_mb: Some(2048),
            folder: None,
            repository: None,
            add_to: Destination::Both,
            collections: Vec::new(),
        }
    }
}

/// The collection of the wallpapers that are only on this PC.
pub const MY_WALLPAPERS: &str = "My wallpapers";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Collection {
    /// Null for the user's own wallpapers, which have been picked one by one.
    #[serde(default)]
    pub source: Option<Source>,
    /// Name of its folder within the download folder.
    pub dir: String,
    pub enabled: bool,
    /// How many images the repository had at the last refresh.
    #[serde(default)]
    pub total: usize,
}

impl Collection {
    pub fn name(&self) -> String {
        self.source.as_ref().map_or(MY_WALLPAPERS.into(), Source::name)
    }
}

/// How far the slideshow has got.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub rotation: Rotation,
    /// Monitors that have gone since the last change and what was on them, in case they come back.
    pub away: Scene,
    /// When the wallpaper last changed, in seconds since 1970.
    pub changed: u64,
    /// Why the last change failed, if it did.
    pub problem: Option<String>,
}

const SIZES: &str = "sizes.json";

pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn new(dir: PathBuf) -> Self {
        Store { dir }
    }

    /// Fails rather than pretend that there are no collections if the settings can't be read.
    pub fn load(&self) -> Result<(Settings, State)> {
        let mut settings: Settings = files::read_json(&self.settings())?.unwrap_or_default();
        settings.interval_minutes = settings.interval_minutes.clamp(1, MAX_INTERVAL);
        // The state, on the other hand, isn't worth bothering anyone: without it, the slideshow
        // just begins anew.
        Ok((settings, files::read_json_or_default(&self.state())?))
    }

    /// Changes settings or state while no other process can, then saves what changed, even if
    /// `change` fails after changing something.
    pub fn update<T>(&self, change: impl FnOnce(&mut Settings, &mut State) -> Result<T>) -> Result<T> {
        let failed = |error| files::cannot_save(&self.dir, error);
        fs::create_dir_all(&self.dir).map_err(failed)?;
        let lock =
            File::options().create(true).write(true).truncate(false).open(self.dir.join(".lock")).map_err(failed)?;
        lock.lock().map_err(failed)?;

        let before = self.load()?;
        let (mut settings, mut state) = before.clone();
        let result = change(&mut settings, &mut state);
        if settings != before.0 {
            files::write_json(&self.settings(), &settings)?;
        }
        if state != before.1 {
            files::write_json(&self.state(), &state)?;
        }
        result
    }

    /// What is known about the sizes of images. If that can't be read, they are measured again.
    pub fn sizes(&self) -> Sizes {
        files::read_json_or_default(&self.dir.join(SIZES)).unwrap_or_default()
    }

    /// Only to be called during an update. Of images that no longer exist, nothing is kept.
    pub fn save_sizes(&self, sizes: &mut Sizes, images: &[Image]) {
        if std::mem::take(&mut sizes.news) {
            sizes.keep_only(&images.iter().map(|image| image.name.as_str()).collect());
            let _ = files::write_json(&self.dir.join(SIZES), sizes);
        }
    }

    fn settings(&self) -> PathBuf {
        self.dir.join("settings.json")
    }

    fn state(&self) -> PathBuf {
        self.dir.join("state.json")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;

    fn store(dir: &TempDir) -> Store {
        Store::new(dir.path().join("settings"))
    }

    fn collection() -> Collection {
        let source = Source::parse("https://github.com/octo/walls/tree/main/nature").unwrap();
        Collection { source: Some(source), dir: "octo__walls__nature".into(), enabled: true, total: 12 }
    }

    #[test]
    fn the_defaults_are_a_running_30_minute_slideshow_in_fill_mode() {
        let (settings, state) = store(&TempDir::new()).load().unwrap();
        assert!(settings.slideshow);
        assert_eq!(settings.interval_minutes, 30);
        assert_eq!(settings.mode, Mode::Fill);
        assert_eq!(settings.limit_mb, Some(2048));
        assert_eq!((settings.folder, settings.collections), (None, vec![]));
        assert_eq!((settings.repository, settings.add_to), (None, Destination::Both));
        assert_eq!(state, State::default());
    }

    #[test]
    fn changes_survive_a_restart() {
        let dir = TempDir::new();
        let change = |settings: &mut Settings, state: &mut State| {
            settings.mode = Mode::Span;
            settings.limit_mb = None;
            settings.collections.push(collection());
            state.changed = 1234;
            Ok(())
        };
        store(&dir).update(change).unwrap();
        let (settings, state) = store(&dir).load().unwrap();
        assert_eq!((settings.mode, settings.limit_mb, state.changed), (Mode::Span, None, 1234));
        assert_eq!(settings.collections, [collection()]);
        assert_eq!(settings.interval_minutes, 30);
    }

    #[test]
    fn the_settings_file_is_easy_to_read_and_edit() {
        let dir = TempDir::new();
        let add = |settings: &mut Settings, _: &mut State| {
            settings.collections.push(collection());
            Ok(())
        };
        store(&dir).update(add).unwrap();
        let text = std::fs::read_to_string(dir.path().join("settings/settings.json")).unwrap();
        assert!(text.contains(r#""source": "https://github.com/octo/walls/tree/main/nature""#), "{text}");
        assert!(text.contains(r#""mode": "fill""#), "{text}");
    }

    #[test]
    fn the_own_wallpapers_and_repository_are_saved_like_everything_else() {
        let dir = TempDir::new();
        let own = Collection { source: None, dir: MY_WALLPAPERS.into(), enabled: true, total: 0 };
        let repository = Source::parse("octocat/walls/tree/main/best").ok();
        let change = |settings: &mut Settings, _: &mut State| {
            settings.collections.push(own.clone());
            settings.repository = repository.clone();
            settings.add_to = Destination::Pc;
            Ok(())
        };
        store(&dir).update(change).unwrap();
        let (settings, _) = store(&dir).load().unwrap();
        assert_eq!((settings.repository, settings.add_to), (repository, Destination::Pc));
        assert_eq!((settings.collections[0].name().as_str(), &settings.collections[0]), ("My wallpapers", &own));
    }

    #[test]
    fn settings_from_other_versions_are_understood() {
        let dir = TempDir::new();
        std::fs::create_dir_all(dir.path().join("settings")).unwrap();
        std::fs::write(
            dir.path().join("settings/settings.json"),
            r#"{ "interval_minutes": 5, "from_the_future": [1] }"#,
        )
        .unwrap();
        let (settings, _) = store(&dir).load().unwrap();
        assert_eq!(settings, Settings { interval_minutes: 5, ..Settings::default() });
    }

    fn write_settings(dir: &TempDir, content: &[u8]) {
        std::fs::create_dir_all(dir.path().join("settings")).unwrap();
        std::fs::write(dir.path().join("settings/settings.json"), content).unwrap();
    }

    #[test]
    fn a_mistake_in_the_settings_is_reported_and_nothing_is_overwritten() {
        let dir = TempDir::new();
        write_settings(&dir, b"{\n  oops");
        for message in [store(&dir).load().unwrap_err(), store(&dir).update(|_, _| Ok(())).unwrap_err()] {
            let message = message.to_string();
            assert!(message.contains("settings.json") && message.contains("line 2"), "{message}");
        }
        assert_eq!(std::fs::read(dir.path().join("settings/settings.json")).unwrap(), b"{\n  oops");
    }

    #[test]
    fn settings_saved_by_an_editor_with_a_byte_order_mark_are_fine() {
        let dir = TempDir::new();
        write_settings(&dir, b"\xEF\xBB\xBF{ \"interval_minutes\": 7 }");
        assert_eq!(store(&dir).load().unwrap().0.interval_minutes, 7);
    }

    #[test]
    fn an_impossible_interval_is_corrected() {
        let dir = TempDir::new();
        write_settings(&dir, b"{ \"interval_minutes\": 0 }");
        assert_eq!(store(&dir).load().unwrap().0.interval_minutes, 1);
    }

    #[test]
    fn a_damaged_state_only_restarts_the_slideshow() {
        let dir = TempDir::new();
        write_settings(&dir, b"{}");
        std::fs::write(dir.path().join("settings/state.json"), "\0\0\0\0").unwrap();
        assert_eq!(store(&dir).load().unwrap().1, State::default());
    }

    #[test]
    fn simultaneous_changes_are_not_lost() {
        let dir = TempDir::new();
        let count_up = |_: &mut Settings, state: &mut State| {
            state.changed += 1;
            Ok(())
        };
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| (0..25).for_each(|_| store(&dir).update(count_up).unwrap()));
            }
        });
        assert_eq!(store(&dir).load().unwrap().1.changed, 200);
    }

    #[test]
    fn modes_have_names() {
        for mode in Mode::ALL {
            assert_eq!(Mode::parse(&mode.name().to_uppercase()), Some(mode));
        }
        assert_eq!(Mode::parse("zoom"), None);
    }
}
