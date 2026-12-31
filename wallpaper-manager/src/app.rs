//! Everything the app can do. The command line, the tray and the window all go through here.

use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::github::{GitHub, Listing, Repo};
use crate::monitor::Monitor;
use crate::names::safe_component;
use crate::source::Source;
use crate::store::{Collection, MAX_INTERVAL, Mode, Settings, State, Store};
use crate::sync::{self, Event, Job, LocalImage, Report};
use crate::{Error, Result, files};

/// What the app needs from Windows.
pub trait System: Sync {
    /// The monitors that are on, from left to right. Empty if there is no way to know.
    fn monitors(&self) -> Vec<Monitor>;
    /// Shows an image on all monitors or on only one of them.
    fn set_wallpaper(&self, image: &Path, mode: Mode, only: Option<&Monitor>) -> Result<()>;
    /// Tells the tray and the window that something changed.
    fn announce(&self);
    fn background_running(&self) -> bool;
    fn start_background(&self) -> Result<()>;
    fn stop_background(&self);
    fn starts_with_windows(&self) -> bool;
    fn set_starts_with_windows(&self, on: bool) -> Result<()>;
    fn open_window(&self) -> Result<()>;
    /// The key for the user's repository, which is kept where Windows keeps passwords.
    fn key(&self) -> Option<String>;
    fn set_key(&self, key: Option<&str>) -> Result<()>;
    /// Seconds since 1970.
    fn now(&self) -> u64;
    /// A time of day the way the user writes it.
    fn time_text(&self, time: u64) -> String;
}

pub struct App<'a> {
    pub store: Store,
    pub github: GitHub<'a>,
    pub system: &'a dyn System,
    /// Where wallpapers go unless the user chose another folder.
    pub default_folder: PathBuf,
}

pub(crate) type OnEvent<'a> = &'a (dyn Fn(Event) + Sync);

impl App<'_> {
    /// For showing them. What changes something must not go on without the real settings and uses
    /// `store` instead.
    pub fn settings(&self) -> Settings {
        self.store.load().map(|(settings, _)| settings).unwrap_or_default()
    }

    pub fn state(&self) -> State {
        self.store.load().map(|(_, state)| state).unwrap_or_default()
    }

    pub fn folder(&self, settings: &Settings) -> PathBuf {
        settings.folder.clone().unwrap_or_else(|| self.default_folder.clone())
    }

    /// The downloaded images of a collection.
    pub fn images(&self, settings: &Settings, collection: &Collection) -> Vec<LocalImage> {
        sync::scan(&self.folder(settings).join(&collection.dir))
    }

    /// Finds a collection by its number in the list, its name, its link, or a part of its name.
    pub fn find(&self, text: &str) -> Result<Collection> {
        let collections = self.store.load()?.0.collections;
        if let Ok(number) = text.parse::<usize>() {
            let found = number.checked_sub(1).and_then(|index| collections.into_iter().nth(index));
            return found.ok_or_else(|| Error::new(format!("There is no collection number {number}.")));
        }
        let matches = |test: &dyn Fn(&str) -> bool| {
            collections.iter().filter(|collection| test(&collection.name().to_lowercase())).cloned().collect::<Vec<_>>()
        };
        let typed = text.trim().to_lowercase();
        let mut found = matches(&|name| name == typed);
        if let (true, Ok(source)) = (found.is_empty(), Source::parse(text)) {
            found = matches(&|name| name == source.name().to_lowercase());
        }
        if found.is_empty() && !typed.is_empty() {
            found = matches(&|name| name.contains(&typed));
        }
        match found.len() {
            0 => Err(Error::new(format!("There is no collection called \"{text}\"."))),
            1 => Ok(found.remove(0)),
            _ => {
                let names: Vec<_> = found.iter().map(Collection::name).collect();
                Err(Error::new(format!("\"{text}\" could be any of these: {}.", names.join(", "))))
            }
        }
    }

    /// Adds a repository and downloads its images. Nothing is saved if it can't be read. If someone
    /// has looked at it before, `known` saves asking GitHub again.
    pub fn add(
        &self,
        link: &str,
        known: Option<Listing>,
        on_event: OnEvent,
        cancel: &AtomicBool,
    ) -> Result<(Collection, Report)> {
        let source = Source::parse(link)?;
        let check_new = |settings: &Settings| {
            let name = source.name();
            if settings.collections.iter().any(|collection| collection.name().eq_ignore_ascii_case(&name)) {
                return Err(Error::new(format!(
                    "{name} is already one of your collections. Refresh it to get new images."
                )));
            }
            Ok(())
        };
        check_new(&self.store.load()?.0)?;
        let listing = known.map_or_else(|| self.github.list_images(&source), Ok)?;
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let mut collection = self.store.update(|settings, _| {
            check_new(settings)?;
            let dir = new_dir(&source.name(), &settings.collections);
            let collection = Collection { source: Some(source.clone()), dir, enabled: true, total: 0 };
            settings.collections.push(collection.clone());
            Ok(collection)
        })?;
        self.system.announce();
        let report = self.sync(&collection, &source, Some(listing), on_event, cancel)?;
        collection.total = report.total;
        Ok((collection, report))
    }

    /// Downloads what is new or missing and deletes what the repository no longer has.
    pub fn refresh(&self, collection: &Collection, on_event: OnEvent, cancel: &AtomicBool) -> Result<Report> {
        let Some(source) = &collection.source else {
            // Nobody but the user adds or removes anything here.
            let total = self.images(&self.store.load()?.0, collection).len();
            return Ok(Report { total, ..Report::default() });
        };
        self.sync(collection, source, None, on_event, cancel)
    }

    fn sync(
        &self,
        collection: &Collection,
        source: &Source,
        listing: Option<Listing>,
        on_event: OnEvent,
        cancel: &AtomicBool,
    ) -> Result<Report> {
        let settings = self.store.load()?.0;
        // Don't leave people waiting for the whole download, or for half an hour after it, to see
        // their first wallpaper.
        let waiting = AtomicBool::new(settings.slideshow && self.has_gaps());
        let next_look = AtomicU64::new(0);
        let show_first = || {
            let now = self.system.now();
            if waiting.load(Ordering::Relaxed) && now >= next_look.load(Ordering::Relaxed) {
                next_look.store(now + 2, Ordering::Relaxed);
                self.begin_to_fill_gaps();
                waiting.store(self.has_gaps(), Ordering::Relaxed);
            }
        };
        let report = Job {
            github: &self.github,
            source,
            dir: &self.folder(&settings).join(&collection.dir),
            limit: settings.limit_mb.map(|megabytes| u64::from(megabytes) << 20),
            on_event: &|event| {
                if matches!(event, Event::Progress { .. }) {
                    show_first();
                }
                on_event(event);
            },
            cancel,
        }
        .run(listing)?;
        // If the refresh has to choose, it may choose others next time, and then this would be the only
        // copy.
        if report.left_out == 0 {
            self.leave_no_doubles(collection, source);
        }
        if waiting.load(Ordering::Relaxed) {
            self.fill_gaps();
        }
        self.measure();
        self.change_collection(collection, |collection| collection.total = report.total)?;
        Ok(report)
    }

    /// Removes a collection together with its downloaded images.
    pub fn remove(&self, collection: &Collection) -> Result<()> {
        sync::remove(&self.folder(&self.store.load()?.0).join(&collection.dir))?;
        let on_screen = self.store.update(|settings, state| {
            settings.collections.retain(|other| other.dir != collection.dir);
            let (current, folder) = (state.rotation.current(), format!("{}/", collection.dir));
            Ok(settings.slideshow && current.iter().any(|(_, image)| image.starts_with(&folder)))
        })?;
        self.system.announce();
        if on_screen {
            // Fails only if there is nothing left to show, and then the picture can stay.
            let _ = self.advance();
        }
        Ok(())
    }

    pub fn set_enabled(&self, collection: &Collection, on: bool) -> Result<()> {
        self.change_collection(collection, |collection| collection.enabled = on)
    }

    pub(crate) fn change_collection(
        &self,
        collection: &Collection,
        change: impl FnOnce(&mut Collection),
    ) -> Result<()> {
        self.change_settings(|settings| {
            // It may have been removed in the meantime.
            if let Some(found) = settings.collections.iter_mut().find(|other| other.dir == collection.dir) {
                change(found);
            }
        })
    }

    pub(crate) fn change_settings(&self, change: impl FnOnce(&mut Settings)) -> Result<()> {
        self.store.update(|settings, _| {
            change(settings);
            Ok(())
        })?;
        self.system.announce();
        Ok(())
    }

    pub fn set_interval(&self, minutes: u32) -> Result<()> {
        if !(1..=MAX_INTERVAL).contains(&minutes) {
            return Err(Error::new("The interval can be anything from 1 minute to 7 days."));
        }
        self.change_settings(|settings| settings.interval_minutes = minutes)
    }

    /// Takes effect with the next refresh. None means no limit.
    pub fn set_limit(&self, megabytes: Option<u32>) -> Result<()> {
        if megabytes == Some(0) {
            return Err(Error::new("The limit must be at least 1 MB."));
        }
        self.change_settings(|settings| settings.limit_mb = megabytes)
    }

    /// Moves the downloaded wallpapers to another folder and keeps them there from now on.
    pub fn set_folder(&self, folder: &Path, cancel: &AtomicBool) -> Result<()> {
        if !folder.is_absolute() {
            return Err(Error::new("Give the full path of the folder, for example D:\\Wallpapers."));
        }
        // Among other things, this gives a path like D:/Wallpapers the slashes Windows expects.
        let folder = &std::path::absolute(folder).map_err(|error| files::cannot_save(folder, error))?;
        let settings = self.store.load()?.0;
        let old = self.folder(&settings);
        let inside = |dir: PathBuf| {
            let existing = folder.ancestors().find_map(|part| fs::canonicalize(part).ok());
            existing.zip(fs::canonicalize(dir).ok()).is_some_and(|(existing, dir)| existing.starts_with(dir))
        };
        if settings.collections.iter().any(|collection| inside(old.join(&collection.dir))) {
            return Err(Error::new("That folder is inside one of your collections. Choose another one."));
        }
        let failed = |error| files::cannot_save(folder, error);
        fs::create_dir_all(folder).map_err(failed)?;
        // The same folder can be written in many ways, and moving files onto themselves would
        // destroy them.
        if fs::canonicalize(folder).ok() == fs::canonicalize(&old).ok() {
            return self.change_settings(|settings| settings.folder = Some(folder.into()));
        }
        // Whatever is there already is the user's. It must neither be replaced nor go along if everything
        // has to go back.
        let is_in_the_way = |collection: &&Collection| {
            let there = folder.join(&collection.dir);
            old.join(&collection.dir).exists()
                && fs::read_dir(&there).map_or(there.exists(), |mut entries| entries.next().is_some())
        };
        if let Some(Collection { dir, .. }) = settings.collections.iter().find(is_in_the_way) {
            let folder = folder.display();
            return Err(Error::new(format!("There is a \"{dir}\" in {folder} already. Choose another folder.")));
        }
        for (index, collection) in settings.collections.iter().enumerate() {
            let go_on = if cancel.load(Ordering::Relaxed) { Err(Error::Cancelled) } else { Ok(()) };
            let result = go_on.and_then(|()| sync::check_idle(&old.join(&collection.dir))).and_then(|()| {
                files::move_tree(&old.join(&collection.dir), &folder.join(&collection.dir)).map_err(failed)
            });
            if result.is_err() {
                for collection in &settings.collections[..=index] {
                    let _ = files::move_tree(&folder.join(&collection.dir), &old.join(&collection.dir));
                }
                return result;
            }
        }
        self.change_settings(|settings| settings.folder = Some(folder.into()))
    }

    /// Turns the slideshow on. Its countdown starts afresh if it was paused.
    pub fn start(&self) -> Result<()> {
        self.store.update(|settings, state| {
            if !settings.slideshow {
                settings.slideshow = true;
                state.changed = self.system.now();
            }
            Ok(())
        })?;
        if self.has_gaps() {
            // If there are no wallpapers yet, adding a collection will show the first ones.
            self.fill_gaps();
        }
        self.system.announce();
        if self.system.background_running() { Ok(()) } else { self.system.start_background() }
    }

    pub fn stop(&self) -> Result<()> {
        self.change_settings(|settings| settings.slideshow = false)
    }

    /// When the wallpaper should change next. None while paused or without wallpapers.
    pub fn due(&self) -> Option<u64> {
        let (settings, mut state) = self.store.load().ok()?;
        if !settings.slideshow || self.enabled_images(&settings).is_empty() {
            return None;
        }
        let now = self.system.now();
        if state.changed > now {
            // The clock was set back. Count from now, or this could take years.
            state.changed = now;
            let _ = self.store.update(|_, state| {
                state.changed = now;
                Ok(())
            });
        }
        Some(state.changed + u64::from(settings.interval_minutes) * 60)
    }

    /// Changes the wallpaper if it is time, and takes care of new monitors. `disturbed` means that
    /// monitors have come or gone since the last call. Returns for how many seconds the tray can
    /// rest before it should ask again, or None if nothing will happen until the user does
    /// something.
    pub fn keep_time(&self, last_attempt: &Cell<u64>, disturbed: bool) -> Option<u64> {
        // Someone may be about to correct the settings, so keep looking.
        let Ok((settings, _)) = self.store.load() else { return Some(SHORTEST_REST) };
        if !settings.slideshow || settings.collections.is_empty() {
            return None;
        }
        let now = self.system.now();
        // If the clock was set back, the last attempt seems to be in the future.
        let mut rested = now.checked_sub(last_attempt.get()).unwrap_or(SHORTEST_REST);
        let mut due = self.due();
        if due.is_some_and(|due| due <= now) && rested >= SHORTEST_REST {
            last_attempt.set(now);
            rested = 0;
            // If Windows can't show it, the next attempt is due in a few minutes.
            let _ = self.advance();
            due = self.due();
        }
        self.arrange(disturbed);
        // Without any wallpapers: they may be on a drive that isn't connected yet.
        let Some(due) = due else { return Some(LONGEST_REST) };
        let rest = due.saturating_sub(now);
        let rest = if rest == 0 { SHORTEST_REST.saturating_sub(rested) } else { rest };
        Some(rest.clamp(1, LONGEST_REST))
    }

    /// The images the slideshow chooses from, with the names they have there: the folder of the
    /// collection, a slash, and the path.
    pub(crate) fn enabled_images(&self, settings: &Settings) -> Vec<(String, LocalImage)> {
        let enabled = settings.collections.iter().filter(|collection| collection.enabled);
        let with_name =
            |collection: &Collection, image: LocalImage| (format!("{}/{}", collection.dir, image.path), image);
        enabled
            .flat_map(|collection| {
                self.images(settings, collection).into_iter().map(|image| with_name(collection, image))
            })
            .collect()
    }

    /// The file of an image of the slideshow.
    pub fn file(&self, settings: &Settings, image: &str) -> PathBuf {
        files::join(&self.folder(settings), image)
    }

    /// How to refer to an image of the slideshow: `path (collection)`.
    pub fn describe(&self, settings: &Settings, image: &str) -> String {
        let within = |collection: &&Collection| image.strip_prefix(&collection.dir)?.strip_prefix('/');
        match settings.collections.iter().find(|collection| within(collection).is_some()) {
            Some(collection) => format!("{} ({})", within(&collection).unwrap_or_default(), collection.name()),
            None => image.into(),
        }
    }

    /// Finds public wallpaper repositories on GitHub.
    pub fn search(&self, words: &str) -> Result<Vec<Repo>> {
        self.github.search(words)
    }
}

/// The computer may sleep through the end of a timer, so the tray looks at the clock at least
/// this often, in seconds.
const LONGEST_REST: u64 = 10 * 60;

/// How long the tray rests after changing the wallpaper, whatever happens. If the change can't be
/// saved, because the disk is full for example, it would seem due again at once.
const SHORTEST_REST: u64 = 60;

/// A folder name for a new collection that no other collection uses.
pub(crate) fn new_dir(name: &str, collections: &[Collection]) -> String {
    let name: String = name.replace('/', "__").chars().take(50).collect();
    let name = safe_component(&name);
    let mut dir = name.clone();
    let mut number = 2;
    while collections.iter().any(|collection| collection.dir.to_lowercase() == dir.to_lowercase()) {
        dir = format!("{name}-{number}");
        number += 1;
    }
    dir
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::atomic::Ordering;

    use super::*;
    use crate::testing::World;

    /// Never cancels.
    static NO: AtomicBool = AtomicBool::new(false);
    const HALF_HOUR: u64 = 30 * 60;

    fn add(world: &World, link: &str) -> Result<(Collection, Report)> {
        world.app().add(link, None, &|_| {}, &NO)
    }

    #[test]
    fn adding_a_repository_downloads_it_and_shows_a_wallpaper_in_fill_mode() {
        let world = World::new();
        world.publish("octo/walls", 3);
        let (collection, report) = add(&world, "https://github.com/octo/walls").unwrap();
        assert_eq!((collection.name().as_str(), collection.enabled, collection.total), ("octo/walls", true, 3));
        assert_eq!((report.downloaded, report.failed), (3, 0));
        let settings = world.app().settings();
        assert_eq!(settings.collections, std::slice::from_ref(&collection));
        assert_eq!(world.app().images(&settings, &collection).len(), 3);
        assert_eq!(world.dir.files().iter().filter(|file| file.starts_with("wallpapers/octo__walls/")).count() - 2, 3);
        assert_eq!(world.desktop().unwrap().1, Mode::Fill);
        assert_eq!(world.app().state().changed, 1_000_000);
        assert!(world.system.announcements.load(Ordering::Relaxed) > 0);
    }

    #[test]
    fn what_is_known_from_a_preview_need_not_be_asked_again() {
        let world = World::new();
        world.publish("octo/walls", 3);
        let preview = world.app().preview(&Source::parse("octo/walls").unwrap()).unwrap();
        let (_, report) = world.app().add("octo/walls", preview.listing, &|_| {}, &NO).unwrap();
        assert_eq!((report.downloaded, world.http.requests_containing("git/trees")), (3, 1));
    }

    #[test]
    fn a_second_collection_does_not_disturb_the_current_wallpaper() {
        let world = World::new();
        world.add("octo/walls", 3);
        world.add("cat/pics", 3);
        assert_eq!(world.system.shown.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_paused_slideshow_stays_quiet_when_adding() {
        let world = World::new();
        world.app().stop().unwrap();
        world.add("octo/walls", 3);
        assert_eq!(world.desktop(), None);
    }

    #[test]
    fn the_same_repository_cannot_be_added_twice() {
        let world = World::new();
        world.add("octo/walls", 2);
        for link in ["octo/walls", "https://github.com/Octo/Walls/", "https://github.com/octo/walls/tree/main"] {
            assert!(add(&world, link).unwrap_err().to_string().contains("already"), "{link}");
        }
        assert_eq!(world.app().settings().collections.len(), 1);
    }

    #[test]
    fn a_repository_that_cannot_be_read_is_not_added() {
        let world = World::new();
        assert!(add(&world, "octo/missing").is_err());
        assert!(add(&world, "gibberish").is_err());
        assert_eq!(world.app().settings().collections, []);
        assert_eq!(world.desktop(), None);
    }

    #[test]
    fn collections_never_share_a_folder() {
        let world = World::new();
        world.http.repo("a/b__c", &[("1.png", &crate::testing::image(1, 2000))]);
        world.http.repo("a/b", &[("c/2.png", &crate::testing::image(2, 2000))]);
        let tree =
            r#"{"sha":"c0ffee","tree":[{"path":"c/2.png","mode":"100644","type":"blob","sha":"x","size":2000}]}"#;
        world.http.reply("api/repos/a/b/git/trees/main?recursive=1", 200, &[], tree);
        let (first, _) = add(&world, "a/b__c").unwrap();
        let (second, _) = add(&world, "https://github.com/a/b/tree/main/c").unwrap();
        assert_eq!(first.dir, "a__b__c");
        assert_ne!(first.dir.to_lowercase(), second.dir.to_lowercase());
    }

    #[test]
    fn the_wallpaper_is_due_30_minutes_after_the_last_change() {
        let world = World::new();
        assert_eq!(world.app().due(), None, "nothing to show yet");
        world.add("octo/walls", 3);
        assert_eq!(world.app().due(), Some(1_000_000 + HALF_HOUR));
        world.pass_time(HALF_HOUR);
        world.app().advance().unwrap();
        assert_eq!(world.app().due(), Some(1_000_000 + 2 * HALF_HOUR));
        world.app().set_interval(5).unwrap();
        assert_eq!(world.app().due(), Some(1_000_000 + HALF_HOUR + 300));
        world.app().stop().unwrap();
        assert_eq!(world.app().due(), None);
    }

    #[test]
    fn a_clock_that_was_set_back_does_not_stall_the_slideshow() {
        let world = World::new();
        world.add("octo/walls", 3);
        world.system.clock.store(500_000, Ordering::Relaxed);
        assert_eq!(world.app().due(), Some(500_000 + HALF_HOUR));
        world.pass_time(HALF_HOUR);
        assert_eq!(world.app().due(), Some(500_000 + HALF_HOUR), "must arrive, not move on forever");
    }

    #[test]
    fn the_slideshow_covers_all_enabled_collections_and_only_those() {
        let world = World::new();
        world.add("octo/walls", 4);
        world.add("cat/pics", 3);
        world.add("dog/art", 5);
        world.app().set_enabled(&world.app().find("dog/art").unwrap(), false).unwrap();
        world.system.shown.lock().unwrap().clear();
        // Enough to finish the round that was under way and to complete another one.
        for _ in 0..2 * 7 {
            world.app().advance().unwrap();
        }
        let shown: HashSet<_> = world.system.shown.lock().unwrap().iter().map(|(path, _)| path.clone()).collect();
        let from = |name: &str| shown.iter().filter(|path| path.to_string_lossy().contains(name)).count();
        assert_eq!((from("octo-walls-"), from("cat-pics-"), from("dog-art-")), (4, 3, 0));

        world.app().set_enabled(&world.app().find("dog/art").unwrap(), true).unwrap();
        world.system.shown.lock().unwrap().clear();
        for _ in 0..24 {
            world.app().advance().unwrap();
        }
        assert!(world.system.shown.lock().unwrap().iter().any(|(path, _)| path.to_string_lossy().contains("dog-art-")));
    }

    #[test]
    fn next_and_previous_walk_through_the_slideshow() {
        let world = World::new();
        world.add("octo/walls", 5);
        let first = world.desktop();
        assert!(world.app().previous().unwrap_err().to_string().contains("earlier"));
        let remember_problem = |_: &mut Settings, state: &mut State| {
            state.problem = Some("An old problem".into());
            Ok(())
        };
        world.app().store.update(remember_problem).unwrap();
        assert!(world.app().previous().unwrap_err().to_string().contains("earlier"));
        world.app().next().unwrap();
        let second = world.desktop();
        assert_ne!(first, second);
        world.app().previous().unwrap();
        assert_eq!(world.desktop(), first);
        world.app().next().unwrap();
        assert_eq!(world.desktop(), second);
    }

    #[test]
    fn changing_by_hand_restarts_the_countdown_and_works_while_paused() {
        let world = World::new();
        world.add("octo/walls", 5);
        world.pass_time(1000);
        world.app().next().unwrap();
        assert_eq!(world.app().due(), Some(1_001_000 + HALF_HOUR));
        world.app().stop().unwrap();
        let before = world.desktop();
        world.app().next().unwrap();
        assert_ne!(world.desktop(), before);
        assert!(!world.app().settings().slideshow, "still paused");
    }

    #[test]
    fn a_wallpaper_can_be_picked() {
        let world = World::new();
        world.add("octo/walls", 5);
        world.app().show("octo__walls/octo-walls-3.png", None, (0, 0)).unwrap();
        assert_eq!(world.desktop().unwrap().0, "octo-walls-3.png");
        assert_eq!(world.current(), ["octo__walls/octo-walls-3.png"]);
        assert!(world.app().show("octo__walls/missing.png", None, (0, 0)).is_err());
        assert_eq!(world.current(), ["octo__walls/octo-walls-3.png"]);
    }

    #[test]
    fn images_windows_cannot_show_are_skipped() {
        let world = World::new();
        world.add("octo/walls", 6);
        *world.system.broken.lock().unwrap() = vec!["-1.png".into(), "-2.png".into(), "-3.png".into()];
        for _ in 0..12 {
            world.app().advance().unwrap();
        }
        assert_eq!(world.app().state().problem, None);
    }

    #[test]
    fn a_failing_slideshow_remembers_why_and_recovers() {
        let world = World::new();
        world.add("octo/walls", 4);
        *world.system.broken.lock().unwrap() = vec!["octo".into()];
        assert!(world.app().advance().is_err());
        assert_eq!(world.app().state().problem.as_deref(), Some("Windows can't show this image."));
        assert_eq!(world.app().due(), Some(1_000_000 + 5 * 60), "tries again soon, but not over and over");
        world.app().set_interval(1).unwrap();
        assert!(world.app().advance().is_err());
        assert_eq!(world.app().due(), Some(1_000_000 + 60));
        world.system.broken.lock().unwrap().clear();
        world.app().advance().unwrap();
        assert_eq!(world.app().state().problem, None);
    }

    #[test]
    fn with_nothing_enabled_there_is_nothing_to_show() {
        let world = World::new();
        assert!(world.app().next().unwrap_err().to_string().contains("no wallpapers"));
        world.add("octo/walls", 2);
        world.app().set_enabled(&world.app().find("octo").unwrap(), false).unwrap();
        assert!(world.app().next().is_err());
        assert_eq!(world.app().due(), None);
    }

    #[test]
    fn the_display_mode_applies_at_once_and_to_every_later_wallpaper() {
        let world = World::new();
        world.app().set_mode(Mode::Center).unwrap();
        assert_eq!(world.desktop(), None, "the user's own wallpaper is left alone");
        world.add("octo/walls", 4);
        let (image, mode) = world.desktop().unwrap();
        assert_eq!(mode, Mode::Center);
        for mode in Mode::ALL {
            world.app().set_mode(mode).unwrap();
            assert_eq!(world.desktop(), Some((image.clone(), mode)));
        }
        world.app().advance().unwrap();
        assert_eq!(world.desktop().unwrap().1, Mode::Span);
    }

    #[test]
    fn everything_is_remembered_after_a_restart() {
        let world = World::new();
        world.add("octo/walls", 5);
        world.app().set_interval(90).unwrap();
        world.app().set_mode(Mode::Fit).unwrap();
        world.app().next().unwrap();
        let (settings, state) = (world.app().settings(), world.app().state());
        // `World::app` builds a new App from the files on disk each time.
        assert_eq!((settings.interval_minutes, settings.mode, settings.slideshow), (90, Mode::Fit, true));
        assert_eq!(state.rotation.current()[0].1.rsplit('/').next().unwrap(), world.desktop().unwrap().0);
        assert_eq!(world.app().images(&settings, &settings.collections[0]).len(), 5);
    }

    #[test]
    fn starting_runs_the_background_process_and_restarts_the_countdown() {
        let world = World::new();
        world.add("octo/walls", 3);
        world.app().stop().unwrap();
        world.pass_time(100_000);
        let before = world.desktop();
        world.app().start().unwrap();
        assert!(world.system.background_running());
        assert_eq!(world.app().due(), Some(1_100_000 + HALF_HOUR));
        assert_eq!(world.desktop(), before, "resuming doesn't change the wallpaper right away");
        world.pass_time(60);
        world.app().start().unwrap();
        assert_eq!(world.app().due(), Some(1_100_000 + HALF_HOUR), "starting twice changes nothing");
    }

    #[test]
    fn starting_for_the_first_time_shows_a_wallpaper() {
        let world = World::new();
        world.app().stop().unwrap();
        world.add("octo/walls", 3);
        world.app().start().unwrap();
        assert!(world.desktop().is_some());
    }

    #[test]
    fn the_interval_has_sensible_bounds() {
        let world = World::new();
        assert!(world.app().set_interval(0).is_err());
        assert!(world.app().set_interval(7 * 24 * 60 + 1).is_err());
        world.app().set_interval(7 * 24 * 60).unwrap();
        world.app().set_interval(1).unwrap();
        assert_eq!(world.app().settings().interval_minutes, 1);
    }

    #[test]
    fn removing_a_collection_deletes_its_files_and_moves_on() {
        let world = World::new();
        world.add("octo/walls", 3);
        world.add("cat/pics", 3);
        assert!(world.desktop().unwrap().0.starts_with("octo"));
        world.app().remove(&world.app().find("octo/walls").unwrap()).unwrap();
        assert!(world.desktop().unwrap().0.starts_with("cat"), "its wallpaper is replaced");
        assert_eq!(world.app().settings().collections.len(), 1);
        assert!(!world.dir.path().join("wallpapers/octo__walls").exists());
        world.app().remove(&world.app().find("cat/pics").unwrap()).unwrap();
        assert_eq!(world.app().due(), None);
        world.add("octo/walls", 3);
    }

    #[test]
    fn refreshing_brings_in_new_images() {
        let world = World::new();
        world.add("octo/walls", 2);
        world.http.forget();
        world.publish("octo/walls", 5);
        let collection = world.app().find("octo/walls").unwrap();
        assert_eq!(world.app().refresh(&collection, &|_| {}, &NO).unwrap().downloaded, 3);
        assert_eq!(world.app().find("octo/walls").unwrap().total, 5);
    }

    #[test]
    fn a_folder_of_the_user_is_not_mixed_with_a_collection_of_the_same_name() {
        let world = World::new();
        world.add("octo/walls", 2);
        world.add("cat/pics", 1);
        let (app, before) = (world.app(), world.dir.files());
        let settings = app.settings();
        let pictures = world.dir.path().join("Pictures");
        let same = pictures.join(&settings.collections[1].dir);
        std::fs::create_dir_all(&same).unwrap();
        std::fs::write(same.join("holiday.png"), "mine").unwrap();
        let error = app.set_folder(&pictures, &NO).unwrap_err().to_string();
        assert!(error.contains("cat__pics") && error.contains("Choose another folder"), "{error}");
        assert_eq!(std::fs::read(same.join("holiday.png")).unwrap(), b"mine");
        std::fs::remove_dir_all(&pictures).unwrap();
        assert_eq!((world.dir.files(), app.settings()), (before, settings), "nothing has been moved");

        // One that is empty is no obstacle.
        std::fs::create_dir_all(&same).unwrap();
        app.set_folder(&pictures, &NO).unwrap();
        assert_eq!(std::fs::read_dir(same).unwrap().count(), 3, "a picture, the manifest and the lock");
    }

    #[test]
    fn everything_is_back_in_its_place_if_moving_does_not_work_out() {
        let world = World::new();
        world.add("octo/walls", 2);
        world.add("cat/pics", 1);
        let (app, before) = (world.app(), world.dir.files());
        let settings = app.settings();
        let busy = app.folder(&settings).join(&settings.collections[1].dir).join(".lock");
        let busy = files::try_lock(&busy).unwrap();
        let elsewhere = world.dir.path().join("elsewhere");
        assert!(app.set_folder(&elsewhere, &NO).unwrap_err().to_string().contains("already being updated"));
        drop(busy);
        assert_eq!((world.dir.files(), app.settings()), (before, settings));
    }

    #[test]
    fn the_size_limit_applies_to_each_collection() {
        let world = World::new();
        world.app().set_limit(Some(300)).unwrap();
        assert_eq!(world.app().settings().limit_mb, Some(300));
        world.app().set_limit(None).unwrap();
        assert_eq!(world.app().settings().limit_mb, None);
        assert!(world.app().set_limit(Some(0)).is_err());
    }

    #[test]
    fn collections_are_found_by_number_name_or_part_of_it() {
        let world = World::new();
        for name in ["octo/walls", "octo/walls-dark", "cat/pics"] {
            world.add(name, 1);
        }
        let found = |text: &str| world.app().find(text).map(|collection| collection.name());
        assert_eq!(found("3"), Ok("cat/pics".into()));
        assert_eq!(found("OCTO/walls"), Ok("octo/walls".into()), "an exact name wins over a partial match");
        assert_eq!(found("https://github.com/octo/walls-dark"), Ok("octo/walls-dark".into()));
        assert_eq!(found("dark"), Ok("octo/walls-dark".into()));
        assert!(found("octo").unwrap_err().to_string().contains("octo/walls-dark"), "lists the candidates");
        for missing in ["4", "0", "dogs", ""] {
            assert!(found(missing).is_err(), "{missing}");
        }
    }

    #[test]
    fn collections_of_folders_go_by_the_names_they_are_listed_with() {
        let world = World::new();
        world.publish_folders("octo/walls");
        for link in ["octo/walls", "https://github.com/octo/walls/tree/main/nature", "octo/walls/city"] {
            add(&world, link).unwrap();
        }
        for name in ["octo/walls/nature", "octo/walls/city", "octo/walls"] {
            assert_eq!(world.app().find(name).unwrap().name(), name);
        }
        world.app().remove(&world.app().find("octo/walls/nature").unwrap()).unwrap();
        let left: Vec<_> = world.app().settings().collections.iter().map(Collection::name).collect();
        assert_eq!(left, ["octo/walls", "octo/walls/city"]);
        let settings = world.app().settings();
        assert_eq!(world.app().images(&settings, &settings.collections[1]).len(), 1, "only what is in the folder");
    }

    /// Does what the tray does: every announcement makes it look at the clock again. Returns how
    /// often it changed the wallpaper.
    fn run_tray(world: &World, last_attempt: &Cell<u64>) -> usize {
        let before = world.system.shown.lock().unwrap().len();
        let mut looks = 1;
        for _ in 0..1000 {
            if looks == 0 {
                break;
            }
            looks -= 1;
            let announced = world.system.announcements.load(Ordering::Relaxed);
            world.app().keep_time(last_attempt, false);
            looks += world.system.announcements.load(Ordering::Relaxed) - announced;
        }
        world.system.shown.lock().unwrap().len() - before
    }

    #[test]
    fn the_tray_changes_the_wallpaper_when_it_is_time_and_rests_in_between() {
        let (world, last_attempt) = (World::new(), Cell::new(0));
        assert_eq!(world.app().keep_time(&last_attempt, false), None, "nothing to do without collections");
        world.add("octo/walls", 10);
        assert_eq!(world.app().keep_time(&last_attempt, false), Some(600), "looks at the clock every now and then");
        world.pass_time(HALF_HOUR - 100);
        assert_eq!((run_tray(&world, &last_attempt), world.app().keep_time(&last_attempt, false)), (0, Some(100)));
        world.pass_time(100);
        assert_eq!((run_tray(&world, &last_attempt), world.app().keep_time(&last_attempt, false)), (1, Some(600)));
        world.app().set_interval(1).unwrap();
        for _ in 0..5 {
            world.pass_time(60);
            assert_eq!(run_tray(&world, &last_attempt), 1, "every minute");
        }
        world.app().stop().unwrap();
        assert_eq!(world.app().keep_time(&last_attempt, false), None);
    }

    #[test]
    fn the_tray_waits_for_wallpapers_on_a_drive_that_is_not_connected() {
        let (world, last_attempt) = (World::new(), Cell::new(0));
        world.add("octo/walls", 3);
        let (folder, away) = (world.dir.path().join("wallpapers"), world.dir.path().join("away"));
        std::fs::rename(&folder, &away).unwrap();
        world.pass_time(HALF_HOUR);
        assert_eq!((run_tray(&world, &last_attempt), world.app().keep_time(&last_attempt, false)), (0, Some(600)));
        std::fs::rename(&away, &folder).unwrap();
        assert_eq!(run_tray(&world, &last_attempt), 1);
    }

    #[test]
    fn the_tray_does_not_run_wild_when_the_state_cannot_be_saved() {
        let (world, last_attempt) = (World::new(), Cell::new(0));
        world.add("octo/walls", 10);
        world.pass_time(HALF_HOUR);
        // Like a full disk: the temporary file can't be written.
        let obstacle = world.dir.path().join("settings/state.tmp");
        std::fs::create_dir(&obstacle).unwrap();
        assert_eq!(run_tray(&world, &last_attempt), 1);
        assert_eq!(world.app().keep_time(&last_attempt, false), Some(60));
        world.pass_time(60);
        std::fs::remove_dir(&obstacle).unwrap();
        assert_eq!((run_tray(&world, &last_attempt), world.app().keep_time(&last_attempt, false)), (1, Some(600)));
    }

    #[test]
    fn a_clock_set_back_does_not_stop_the_tray() {
        let (world, last_attempt) = (World::new(), Cell::new(0));
        world.add("octo/walls", 10);
        world.pass_time(HALF_HOUR);
        assert_eq!(run_tray(&world, &last_attempt), 1);
        world.system.clock.store(500_000, Ordering::Relaxed);
        assert_eq!(run_tray(&world, &last_attempt), 0);
        world.pass_time(HALF_HOUR);
        assert_eq!(run_tray(&world, &last_attempt), 1);
    }

    fn edit_settings(world: &World, edit: impl Fn(String) -> String) {
        let path = world.dir.path().join("settings/settings.json");
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, edit(text)).unwrap();
    }

    #[test]
    fn a_mistake_in_the_settings_stops_every_change_but_not_the_tray() {
        let (world, last_attempt) = (World::new(), Cell::new(0));
        world.add("octo/walls", 3);
        // What people write who don't know about JSON.
        edit_settings(&world, |text| text.replace(r#""folder": null"#, r#""folder": "D:\Wallpapers""#));
        let broken = std::fs::read_to_string(world.dir.path().join("settings/settings.json")).unwrap();
        let app = world.app();
        for result in [app.set_interval(5), app.stop(), app.advance(), app.find("octo").map(drop)] {
            let message = result.unwrap_err().to_string();
            assert!(message.contains("settings.json") && message.contains("line"), "{message}");
        }
        assert!(add(&world, "octo/walls").is_err());
        assert_eq!(std::fs::read_to_string(world.dir.path().join("settings/settings.json")).unwrap(), broken);
        assert_eq!(world.app().keep_time(&last_attempt, false), Some(60), "it looks again, for it may be corrected");
        edit_settings(&world, |text| text.replace(r#""D:\Wallpapers""#, "null"));
        assert_eq!(world.app().settings().collections.len(), 1);
    }

    #[test]
    fn changing_the_download_folder_moves_the_wallpapers() {
        let world = World::new();
        world.add("octo/walls", 3);
        world.add("cat/pics", 2);
        let current = world.current();
        let elsewhere = world.dir.path().join("else/where");
        let before = world.app().settings();
        assert_eq!(world.app().set_folder(&elsewhere, &AtomicBool::new(true)), Err(Error::Cancelled));
        assert_eq!(world.app().settings(), before, "stopped before anything was moved");
        world.app().set_folder(&elsewhere, &NO).unwrap();
        let settings = world.app().settings();
        assert_eq!(world.app().folder(&settings), elsewhere);
        assert_eq!(settings.collections.iter().map(|c| world.app().images(&settings, c).len()).sum::<usize>(), 5);
        assert!(!world.dir.path().join("wallpapers/octo__walls").exists());
        assert_eq!(world.current(), current);
        world.app().next().unwrap();
        assert!(world.system.shown.lock().unwrap().last().unwrap().0.starts_with(&elsewhere));
        world.app().set_folder(&elsewhere, &NO).unwrap();
        assert!(world.app().set_folder(Path::new("relative"), &NO).is_err());
    }

    #[test]
    fn choosing_the_same_folder_again_keeps_the_wallpapers() {
        let world = World::new();
        world.add("octo/walls", 3);
        let same = world.dir.path().join("wallpapers/../wallpapers/.");
        #[cfg(windows)]
        let same = PathBuf::from(same.to_string_lossy().to_uppercase());
        world.app().set_folder(&same, &NO).unwrap();
        let settings = world.app().settings();
        let images = world.app().images(&settings, &settings.collections[0]);
        assert_eq!(images.iter().map(|image| image.size).collect::<Vec<_>>(), [2000, 2000, 2000]);
    }

    #[test]
    fn wallpapers_cannot_be_moved_into_themselves() {
        let world = World::new();
        world.add("octo/walls", 3);
        for inside in ["wallpapers/octo__walls", "wallpapers/octo__walls/deep/er"] {
            assert!(world.app().set_folder(&world.dir.path().join(inside), &NO).is_err(), "{inside}");
        }
        let settings = world.app().settings();
        assert_eq!((world.app().images(&settings, &settings.collections[0]).len(), settings.folder), (3, None));
    }

    #[test]
    fn a_failed_move_leaves_everything_where_it_was() {
        let world = World::new();
        world.add("octo/walls", 3);
        world.add("cat/pics", 2);
        let target = world.dir.path().join("target");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("cat__pics"), "a file where a folder should go").unwrap();
        assert!(world.app().set_folder(&target, &NO).is_err());
        let settings = world.app().settings();
        assert_eq!(settings.folder, None);
        assert_eq!(settings.collections.iter().map(|c| world.app().images(&settings, c).len()).sum::<usize>(), 5);
    }
}
