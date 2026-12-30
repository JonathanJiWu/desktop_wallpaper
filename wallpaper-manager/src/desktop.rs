//! What is on the monitors, and how it changes.

use std::hash::{BuildHasher, RandomState};
use std::path::PathBuf;

use crate::app::App;
use crate::monitor::{Image, Monitor};
use crate::picture::{Size, Sizes};
use crate::rotation::{Choice, Rotation, Scene};
use crate::store::{Collection, Mode, Settings, State};
use crate::{Error, Result, sync};

/// Seconds to wait after no wallpaper could be shown, unless the interval is shorter.
const RETRY_AFTER: u64 = 5 * 60;

/// Images that Windows can't show shouldn't hold up the slideshow. After so many of them, a monitor
/// gets something that has been shown before.
const MANY_FAILURES: usize = 5;

/// With so many of them, it is probably not because of the images.
const MOST_FAILURES: usize = 20;

/// Where one wallpaper goes: to a monitor, or to all of them.
struct Place {
    /// Stands for the monitor in the rotation. 0 for all of several.
    key: u32,
    /// None if there is no need to tell Windows which one.
    monitor: Option<Monitor>,
    /// The files that Windows shows on its monitors.
    shows: Vec<PathBuf>,
}

fn places(monitors: &[Monitor], mode: Mode) -> Vec<Place> {
    let several = monitors.len() > 1;
    if monitors.is_empty() || (several && mode == Mode::Span) {
        let shows = monitors.iter().map(|monitor| monitor.shows.clone()).collect();
        return vec![Place { key: 0, monitor: None, shows }];
    }
    let place_of = |monitor: &Monitor| Place {
        key: monitor.key(),
        monitor: several.then(|| monitor.clone()),
        shows: vec![monitor.shows.clone()],
    };
    monitors.iter().map(place_of).collect()
}

/// What a scene has for a place. If there is only one place, anything will do.
fn find_in<'a>(scene: &'a [(u32, String)], place: &Place) -> Option<&'a str> {
    let own = scene.iter().find(|(key, _)| *key == place.key);
    own.or_else(|| scene.first().filter(|_| place.monitor.is_none())).map(|(_, image)| image.as_str())
}

/// What a scene has for monitors that another scene has nothing for.
fn without(scene: &[(u32, String)], other: &[(u32, String)]) -> Scene {
    let is_missing = |(key, _): &&(u32, String)| *key != 0 && other.iter().all(|(known, _)| known != key);
    scene.iter().filter(is_missing).cloned().collect()
}

/// A wallpaper that is on the desktop.
pub struct Shown {
    /// The monitor and its number, counted from the left. None if there is no need to say which.
    pub monitor: Option<(usize, Monitor)>,
    /// Named as in the slideshow.
    pub image: String,
}

/// Which wallpapers may be used for monitors that have none.
#[derive(Clone, Copy, PartialEq)]
enum New {
    None,
    /// Those that suit the monitor and aren't on another one.
    Suitable,
    Any,
}

/// Whether to show wallpapers that should be there already.
#[derive(Clone, Copy, PartialEq)]
enum Again {
    Never,
    IfWrong,
    Always,
}

impl App<'_> {
    /// The scheduled change to other wallpapers.
    pub fn advance(&self) -> Result<()> {
        self.change_and_tell(|change| change.renew())
    }

    /// Retraces the steps after going back, or else shows something new.
    pub fn next(&self) -> Result<()> {
        self.change_and_tell(|change| if change.retrace(false).is_ok() { Ok(()) } else { change.renew() })
    }

    pub fn previous(&self) -> Result<()> {
        self.change_and_tell(|change| change.retrace(true))
    }

    /// Shows one particular image, named as in the slideshow, on the monitor with this number.
    /// Otherwise on the one at this point of the desktop, unless it suits another one better.
    pub fn show(&self, image: &str, on: Option<usize>, near: (i32, i32)) -> Result<()> {
        self.change_and_tell(|change| change.show(image, on, near))
    }

    /// Applies to the current wallpapers at once and to every later one.
    pub fn set_mode(&self, mode: Mode) -> Result<()> {
        self.change_and_tell(|change| {
            change.settings.mode = mode;
            change.places = places(&change.monitors, mode);
            if change.state.rotation.current().is_empty() {
                return Ok(());
            }
            change.settle(Again::Always, if change.settings.slideshow { New::Any } else { New::None })
        })
    }

    /// Gives monitors wallpapers of their own that have been plugged in or turned.
    ///
    /// Windows may forget what was on a monitor while that is off, and then shows something older or
    /// what another one has. If it has just been `disturbed` like that, wallpapers of ours that are
    /// in the wrong place are put right. Otherwise someone has put them there and wants them.
    pub fn arrange(&self, disturbed: bool) {
        let Ok((settings, state)) = self.store.load() else { return };
        let (current, monitors) = (state.rotation.current(), self.system.monitors());
        // Without knowing the monitors, better leave everything as it is.
        if !settings.slideshow || current.is_empty() || monitors.is_empty() {
            return;
        }
        let places = places(&monitors, settings.mode);
        let is_settled = |place: &Place| {
            // An only monitor may well have what was meant for all of them.
            let is_for = |key: u32| key == place.key || (key == 0 && place.monitor.is_none());
            let own = current.iter().find(|(key, _)| is_for(*key));
            own.is_some_and(|(_, image)| !disturbed || self.is_right(&settings, image, place))
        };
        if places.len() != current.len() || !places.iter().all(is_settled) {
            // While wallpapers are being downloaded, something that suits a monitor may still come.
            // Whoever downloads them will see to it that none stays empty.
            let is_busy =
                |collection: &Collection| sync::check_idle(&self.folder(&settings).join(&collection.dir)).is_err();
            let new = if settings.collections.iter().any(is_busy) { New::Suitable } else { New::Any };
            self.settle(new, disturbed);
        }
    }

    /// Whether a place shows this image, or something that isn't from a collection at all.
    fn is_right(&self, settings: &Settings, image: &str, place: &Place) -> bool {
        let folder = self.folder(settings);
        let is_ours =
            |shown: &PathBuf| settings.collections.iter().any(|other| shown.starts_with(folder.join(&other.dir)));
        place.shows.iter().all(|shown| *shown == self.file(settings, image) || !is_ours(shown))
    }

    /// Whether a monitor has no wallpaper of ours, or one that no longer exists.
    pub(crate) fn has_gaps(&self) -> bool {
        let Ok((settings, state)) = self.store.load() else { return false };
        let exists = |image: &str| self.file(&settings, image).is_file();
        let current = state.rotation.current();
        places(&self.system.monitors(), settings.mode).iter().any(|place| !find_in(current, place).is_some_and(exists))
    }

    /// Fills those gaps with whatever there is.
    pub(crate) fn fill_gaps(&self) {
        self.settle(New::Any, false);
    }

    /// Fills them only with what suits the monitors, while more is still being downloaded.
    pub(crate) fn begin_to_fill_gaps(&self) {
        self.settle(New::Suitable, false);
    }

    /// Finds out how large new images are, if that matters, so that the next change doesn't have to.
    pub(crate) fn measure(&self) {
        if self.system.monitors().len() > 1 {
            let _ = self.change(|_| Ok(()));
        }
    }

    fn settle(&self, new: New, disturbed: bool) {
        let before = self.state().rotation.current().to_vec();
        // If this fails, nothing has changed, and there will be another opportunity.
        let again = if disturbed { Again::IfWrong } else { Again::Never };
        let _ = self.change(|change| if change.settings.slideshow { change.settle(again, new) } else { Ok(()) });
        // To announce something every time would make the tray try again at once, and forever.
        if self.state().rotation.current() != before {
            self.system.announce();
        }
    }

    fn change_and_tell(&self, action: impl FnOnce(&mut Change) -> Result<()>) -> Result<()> {
        let result = self.change(action);
        self.system.announce();
        result
    }

    fn change(&self, action: impl FnOnce(&mut Change) -> Result<()>) -> Result<()> {
        let monitors = self.system.monitors();
        // With one monitor, it doesn't matter how large the images are.
        let mut sizes = (monitors.len() > 1).then(|| self.store.sizes());
        if sizes.is_some() {
            // The first time, thousands of files may have to be opened. The others shouldn't have
            // to wait for the settings during that time.
            self.images_with_sizes(&self.settings(), &mut sizes);
        }
        self.store.update(|settings, state| {
            let images = self.images_with_sizes(settings, &mut sizes);
            if let Some(sizes) = &mut sizes {
                self.store.save_sizes(sizes, &images);
            }
            let places = places(&monitors, settings.mode);
            action(&mut Change { app: self, settings, state, monitors, places, images })
        })
    }

    /// The images the slideshow chooses from.
    fn images_with_sizes(&self, settings: &Settings, sizes: &mut Option<Sizes>) -> Vec<Image> {
        let mut images = Vec::new();
        for (name, image) in self.enabled_images(settings) {
            let file = || self.file(settings, &name);
            let size = sizes.as_mut().and_then(|sizes| sizes.of(&name, &file(), image.size, image.modified));
            images.push(Image { name, size });
        }
        images
    }

    /// What is on the desktop, monitor by monitor.
    pub fn shown(&self, settings: &Settings, state: &State) -> Vec<Shown> {
        let current = state.rotation.current();
        let place_of = |(number, place): (usize, Place)| {
            let image = find_in(current, &place)?.to_string();
            Some(Shown { monitor: place.monitor.map(|monitor| (number, monitor)), image })
        };
        let shown: Vec<_> = (1..).zip(places(&self.system.monitors(), settings.mode)).filter_map(place_of).collect();
        // After an update or while the slideshow is paused, all of them may still have the same.
        let same = || current.first().map(|(_, image)| Shown { monitor: None, image: image.clone() });
        if shown.is_empty() { same().into_iter().collect() } else { shown }
    }
}

/// What the places can show, given what the others show in `scene`.
fn options<'a>(
    places: &[Place],
    images: &'a [Image],
    rotation: &Rotation,
    scene: &[Option<String>],
    new: New,
) -> Vec<Choice<'a>> {
    let accepted: Vec<_> = images.iter().filter(|image| !rotation.is_refused(&image.name)).collect();
    let images = if accepted.is_empty() { images.iter().collect() } else { accepted };
    let of_place = |(index, place): (usize, &Place)| {
        let others = scene.iter().enumerate().filter(|(other, _)| *other != index);
        let taken: Vec<_> = others.filter_map(|(_, image)| image.as_deref()).collect();
        let choice = match &place.monitor {
            None => images.iter().map(|image| image.name.as_str()).collect(),
            Some(monitor) => {
                let choice = monitor.choose_from(&images);
                let is_enough = choice.iter().any(|image| !taken.contains(image));
                if new == New::Suitable {
                    if is_enough && monitor.is_suited_by_any(&images) { choice } else { Vec::new() }
                } else if is_enough {
                    choice
                } else {
                    // To be different matters most. Only if there is nothing else, two show the same.
                    let rest: Vec<_> =
                        images.iter().copied().filter(|image| !taken.contains(&image.name.as_str())).collect();
                    if rest.is_empty() { choice } else { monitor.choose_from(&rest) }
                }
            }
        };
        Choice { monitor: place.key, images: choice }
    };
    places.iter().enumerate().map(of_place).collect()
}

/// One change of what is on the desktop, during which no other process can interfere.
struct Change<'a> {
    app: &'a App<'a>,
    settings: &'a mut Settings,
    state: &'a mut State,
    monitors: Vec<Monitor>,
    places: Vec<Place>,
    images: Vec<Image>,
}

impl Change<'_> {
    /// Shows something new everywhere.
    fn renew(&mut self) -> Result<()> {
        self.need_images()?;
        let mut images = vec![None; self.places.len()];
        let problem = self.fill(&mut images, New::Any);
        let scene = self.to_scene(images);
        if scene.is_empty() {
            let problem = problem.unwrap_or_else(|| Error::new("No wallpaper could be shown."));
            self.state.problem = Some(problem.to_string());
            // Makes the next attempt due in a few minutes.
            let interval = u64::from(self.settings.interval_minutes) * 60;
            self.state.changed = self.app.system.now().saturating_sub(interval.saturating_sub(RETRY_AFTER));
            return Err(problem);
        }
        self.state.rotation.push(scene);
        self.state.away.clear();
        self.restart_countdown();
        Ok(())
    }

    /// Goes one step back in the history, or forward again.
    fn retrace(&mut self, back: bool) -> Result<()> {
        self.need_images()?;
        let mut problem = Error::new("There is no earlier wallpaper.");
        let mut rotation = self.state.rotation.clone();
        let is_enabled = |image: &str| self.images.iter().any(|other| other.name == image);
        let usable = |scene: &Scene| -> Option<Vec<String>> {
            let images = self.places.iter().map(|place| find_in(scene, place).filter(|image| is_enabled(image)));
            images.map(|image| image.map(String::from)).collect()
        };
        let mut changed = 0;
        while let Some(images) = if back { rotation.earlier(usable) } else { rotation.later(usable) } {
            let mut shows =
                |(index, image): (usize, &String)| self.put(index, image).map_err(|error| problem = error).is_ok();
            let count = images.iter().enumerate().take_while(|image| shows(*image)).count();
            if count == images.len() {
                let scene = self.to_scene(images.into_iter().map(Some).collect());
                self.state.away = without(rotation.current(), &scene);
                rotation.replace(scene);
                self.state.rotation = rotation;
                self.restart_countdown();
                return Ok(());
            }
            changed = changed.max(count);
        }
        // Monitors that have already gone back return to what the others still show.
        for (index, place) in self.places.iter().enumerate().take(changed) {
            if let Some(image) = find_in(self.state.rotation.current(), place) {
                let _ = self.put(index, image);
            }
        }
        Err(problem)
    }

    fn show(&mut self, image: &str, on: Option<usize>, near: (i32, i32)) -> Result<()> {
        let index = match on {
            Some(number) => self.index_of(number)?,
            None => {
                let is_near = |place: &Place| place.monitor.as_ref().is_some_and(|monitor| monitor.contains(near));
                let near = self.places.iter().position(is_near).unwrap_or(0);
                let mut indexes = [near].into_iter().chain(0..self.places.len());
                indexes.find(|index| self.suits(*index, image)).unwrap_or(near)
            }
        };
        self.put(index, image)?;
        let current = self.state.rotation.current();
        let of_place = |(other, place): (usize, &Place)| {
            // What was on all monitors is still on this one.
            let mut old =
                current.iter().filter(|(key, _)| [place.key, 0].contains(key)).map(|(_, image)| image.as_str());
            Some((place.key, if other == index { image } else { old.next()? }.to_string()))
        };
        let scene = self.places.iter().enumerate().filter_map(of_place).collect();
        self.state.rotation.show(scene, image);
        self.state.away.clear();
        self.restart_countdown();
        Ok(())
    }

    /// The place of the monitor with this number.
    fn index_of(&self, number: usize) -> Result<usize> {
        if (1..=self.places.len()).contains(&number) {
            return Ok(number - 1);
        }
        Err(Error::new(match self.monitors.len() {
            0 | 1 => format!("There is no monitor {number}, there is only one."),
            count if count > self.places.len() => {
                "In the display mode Span, one wallpaper covers all monitors.".to_string()
            }
            count => format!("There is no monitor {number}. There are {count}, counted from the left."),
        }))
    }

    /// Makes sure that every place has a wallpaper.
    fn settle(&mut self, again: Again, new: New) -> Result<()> {
        let before = self.state.rotation.current().to_vec();
        let own = |scene: &[(u32, String)], place: &Place| {
            let entry = scene.iter().find(|(key, _)| *key == place.key);
            entry.map(|(_, image)| image.clone()).filter(|image| self.exists(image))
        };
        // Places that have a wallpaper keep it.
        let mut plan: Vec<_> = self.places.iter().map(|place| own(&before, place)).collect();
        let is_done = |(place, image): (&Place, &Option<String>)| match (image, again) {
            (None, _) | (_, Again::Always) => false,
            (Some(_), Again::Never) => true,
            (Some(image), Again::IfWrong) => self.app.is_right(self.settings, image, place),
        };
        let done: Vec<_> = self.places.iter().zip(&plan).map(is_done).collect();
        // Monitors that come back get back what they had, unless another one has that by now.
        for (index, place) in self.places.iter().enumerate() {
            let image = own(&self.state.away, place).filter(|image| !plan.contains(&Some(image.clone())));
            if plan[index].is_none() {
                plan[index] = image;
            }
        }
        // What was for all monitors stays on the first that it suits, or simply on the first.
        let for_all = before.first().filter(|(key, _)| *key == 0 || self.places[0].monitor.is_none());
        let spare = for_all.map(|(_, image)| image).filter(|image| self.exists(image));
        if let Some(image) = spare.filter(|image| !plan.contains(&Some(image.to_string()))) {
            let open = || (0..plan.len()).filter(|index| plan[*index].is_none());
            if let Some(index) = open().find(|index| self.suits(*index, image)).or_else(|| open().next()) {
                plan[index] = Some(image.clone());
            }
        }

        let (mut images, mut problem) = (vec![None; self.places.len()], None);
        for (index, image) in plan.into_iter().enumerate() {
            let Some(image) = image else { continue };
            let result = if done[index] { Ok(()) } else { self.put(index, &image) };
            match result {
                Ok(()) => images[index] = Some(image),
                Err(error) => problem = Some(error),
            }
        }
        let anything_kept = images.iter().any(Option::is_some);
        if new != New::None {
            problem = self.fill(&mut images, new).or(problem);
        }
        let scene = self.to_scene(images);
        if scene.is_empty() {
            return problem.map_or(Ok(()), Err);
        }
        self.state.away.extend(before);
        self.state.away = without(&self.state.away, &scene);
        if anything_kept {
            self.state.rotation.replace(scene);
        } else {
            self.state.rotation.push(scene);
            self.restart_countdown();
        }
        Ok(())
    }

    /// Finds wallpapers for the places that have none. Returns the last thing that went wrong.
    fn fill(&mut self, images: &mut [Option<String>], new: New) -> Option<Error> {
        let (mut failures, mut problem) = (vec![0; self.places.len()], None);
        loop {
            let rotation = &mut self.state.rotation;
            let mut choices = options(&self.places, &self.images, rotation, images, new);
            if rotation.renew_round(&choices, images) {
                choices = options(&self.places, &self.images, rotation, images, new);
            }
            for ((choice, place), failures) in choices.iter_mut().zip(&self.places).zip(&failures) {
                if *failures < MANY_FAILURES {
                    continue;
                }
                let is_known =
                    |image: &&str| rotation.has_shown(image) && !images.iter().flatten().any(|taken| taken == image);
                let there_now = find_in(rotation.current(), place);
                let known: Vec<_> = choice.images.iter().copied().filter(is_known).collect();
                let others: Vec<_> = known.iter().copied().filter(|image| Some(*image) != there_now).collect();
                if !others.is_empty() {
                    choice.images = others;
                } else if known.is_empty() {
                    let all = self.images.iter().map(|image| image.name.as_str());
                    let known: Vec<_> = all.filter(is_known).collect();
                    if !known.is_empty() || *failures >= MOST_FAILURES {
                        choice.images = known;
                    }
                } else if *failures >= MOST_FAILURES {
                    // Even what is there now is better than an error.
                    choice.images = known;
                }
            }
            let picked = rotation.pick(&choices, images, &mut || RandomState::new().hash_one(0));
            let Some((index, image)) = picked else { return problem };
            match self.put(index, &image) {
                Ok(()) => images[index] = Some(image),
                Err(error) => {
                    problem = Some(error);
                    failures[index] += 1;
                    self.state.rotation.refuse(&image);
                    self.images.retain(|other| other.name != image);
                }
            }
        }
    }

    fn exists(&self, image: &str) -> bool {
        self.app.file(self.settings, image).is_file()
    }

    fn put(&self, index: usize, image: &str) -> Result<()> {
        let file = self.app.file(self.settings, image);
        self.app.system.set_wallpaper(&file, self.settings.mode, self.places[index].monitor.as_ref())
    }

    fn suits(&self, index: usize, image: &str) -> bool {
        let size = || Size::of(&self.app.file(self.settings, image)).ok().flatten();
        self.places[index].monitor.as_ref().is_none_or(|monitor| size().is_none_or(|size| monitor.suits(size)))
    }

    fn to_scene(&self, images: Vec<Option<String>>) -> Scene {
        self.places.iter().zip(images).filter_map(|(place, image)| Some((place.key, image?))).collect()
    }

    fn need_images(&self) -> Result<()> {
        if self.images.is_empty() {
            return Err(Error::new("There are no wallpapers to show. Add a collection or enable one."));
        }
        Ok(())
    }

    fn restart_countdown(&mut self) {
        self.state.changed = self.app.system.now();
        self.state.problem = None;
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::HashSet;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use crate::hash::hash;
    use crate::testing::World;

    const WIDE: (&str, u32, u32) = ("first", 1920, 1080);
    const WIDE_TOO: (&str, u32, u32) = ("second", 1920, 1080);
    const UPRIGHT: (&str, u32, u32) = ("second", 1080, 1920);

    /// As many wide and as many tall pictures as told, large enough for the monitors above.
    fn world(monitors: &[(&str, u32, u32)], wide: usize, tall: usize) -> World {
        let world = World::new();
        world.connect(monitors);
        world.add_pictures("octo/walls", &[(wide, "wide", 3840, 2160), (tall, "tall", 2160, 3840)]);
        world
    }

    fn change_count(world: &World) -> usize {
        world.system.shown.lock().unwrap().len()
    }

    #[test]
    fn two_monitors_get_two_different_wallpapers_and_share_the_round() {
        let world = world(&[WIDE, WIDE_TOO], 10, 0);
        for _ in 0..3 {
            let mut round: HashSet<_> = world.screens().into_iter().collect();
            for _ in 0..4 {
                world.app().advance().unwrap();
                assert_ne!(world.screens()[0], world.screens()[1]);
                round.extend(world.screens());
            }
            assert_eq!(round.len(), 10, "each of them once before any comes again");
            world.app().advance().unwrap();
        }
        assert_eq!(world.current().len(), 2);
    }

    #[test]
    fn wallpapers_suit_the_way_a_monitor_is_turned() {
        for monitors in [[WIDE, UPRIGHT], [UPRIGHT, WIDE]] {
            let world = world(&monitors, 6, 4);
            for _ in 0..20 {
                for ((_, width, height), image) in monitors.iter().zip(world.screens()) {
                    assert_eq!(image.starts_with("tall"), width < height, "{image} on {width} x {height}");
                }
                world.app().advance().unwrap();
            }
        }
    }

    #[test]
    fn without_a_suitable_wallpaper_a_monitor_shows_what_there_is() {
        let world = world(&[WIDE, UPRIGHT], 5, 0);
        for _ in 0..10 {
            let screens = world.screens();
            assert!(screens.iter().all(|image| image.starts_with("wide")) && screens[0] != screens[1], "{screens:?}");
            world.app().advance().unwrap();
        }
    }

    #[test]
    fn a_large_monitor_gets_large_wallpapers_and_a_small_one_all_of_them() {
        let world = World::new();
        world.connect(&[("large", 3840, 2160), ("small", 1280, 720)]);
        world.add_pictures("octo/walls", &[(12, "large", 3840, 2160), (12, "small", 1920, 1080)]);
        let mut on_the_small_one = HashSet::new();
        for _ in 0..60 {
            // The very first ones are just the first that were downloaded.
            world.app().advance().unwrap();
            let screens = world.screens();
            assert!(screens[0].starts_with("large"), "{screens:?}");
            on_the_small_one.insert(screens[1].clone());
        }
        assert!((0..12).all(|n| on_the_small_one.contains(&format!("small-{n}.png"))), "{on_the_small_one:?}");
    }

    #[test]
    fn two_monitors_show_different_wallpapers_even_if_only_one_suits_them() {
        for monitors in [[WIDE, WIDE_TOO], [UPRIGHT, ("third", 1080, 1920)]] {
            let world =
                world(&monitors, if monitors[0] == WIDE { 1 } else { 5 }, if monitors[0] == WIDE { 5 } else { 1 });
            for _ in 0..10 {
                let screens = world.screens();
                let suited = screens.iter().filter(|image| ["wide-0.png", "tall-0.png"].contains(&image.as_str()));
                assert!(screens[0] != screens[1] && suited.count() > 0, "{screens:?}");
                world.app().advance().unwrap();
            }
        }
    }

    #[test]
    fn with_a_single_wallpaper_both_monitors_show_it() {
        let world = world(&[WIDE, WIDE_TOO], 1, 0);
        for _ in 0..3 {
            assert_eq!(world.screens(), ["wide-0.png", "wide-0.png"]);
            world.app().advance().unwrap();
        }
    }

    #[test]
    fn span_shows_one_wallpaper_on_all_monitors() {
        let world = world(&[WIDE, UPRIGHT], 6, 6);
        let before = world.screens();
        world.app().set_mode(Mode::Span).unwrap();
        assert_eq!(world.screens(), [before[0].clone(), before[0].clone()]);
        assert_eq!(world.app().shown(&world.app().settings(), &world.app().state()).len(), 1);
        world.app().set_mode(Mode::Fit).unwrap();
        assert_eq!(world.screens(), before, "as if nothing had happened");
        world.app().set_mode(Mode::Span).unwrap();
        world.app().advance().unwrap();
        let spanned = world.screens();
        assert_eq!(spanned[0], spanned[1]);
        world.app().set_mode(Mode::Fill).unwrap();
        let screens = world.screens();
        assert!(screens[0].starts_with("wide") && screens[1].starts_with("tall"), "{screens:?}");
        assert!(screens.contains(&spanned[0]), "it stays on the monitor it suits: {spanned:?}, then {screens:?}");
        assert!(world.system.shown.lock().unwrap().iter().rev().take(2).all(|(_, mode)| *mode == Mode::Fill));
    }

    #[test]
    fn a_monitor_that_is_plugged_in_gets_a_wallpaper_of_its_own() {
        let world = world(&[WIDE], 6, 6);
        let before = world.screens();
        world.pass_time(100);
        world.connect(&[UPRIGHT, WIDE]);
        world.app().arrange(true);
        let screens = world.screens();
        assert_eq!(screens[1], before[0], "the first one keeps what it has, although it is the right one now");
        assert!(screens[0].starts_with("tall"), "{screens:?}");
        assert_eq!(world.app().state().changed, 1_000_000, "the next change is due at the same time as before");
        assert!(world.app().previous().unwrap_err().to_string().contains("earlier"), "that wasn't another change");

        let count = change_count(&world);
        world.app().arrange(true);
        assert_eq!((world.screens(), change_count(&world)), (screens, count), "once is enough");
    }

    #[test]
    fn a_monitor_that_comes_back_gets_its_wallpaper_back() {
        let world = world(&[WIDE, WIDE_TOO], 20, 0);
        let before = world.screens();
        world.connect(&[WIDE]);
        world.app().arrange(true);
        assert_eq!((world.screens(), world.current().len()), (vec![before[0].clone()], 1));
        world.connect(&[WIDE, WIDE_TOO]);
        assert_ne!(world.screens(), before, "this Windows has forgotten it");
        world.app().arrange(true);
        assert_eq!(world.screens(), before);

        // But not after the wallpaper has changed.
        world.connect(&[WIDE_TOO]);
        world.app().arrange(true);
        assert_eq!(world.screens(), [before[1].clone()]);
        world.app().advance().unwrap();
        let alone = world.screens();
        world.connect(&[WIDE, WIDE_TOO]);
        world.app().arrange(true);
        let screens = world.screens();
        assert_eq!(screens[1], alone[0]);
        assert!(screens[0] != before[0] && screens[0] != screens[1], "{before:?}, then {screens:?}");
    }

    #[test]
    fn what_windows_has_forgotten_is_put_right() {
        // A laptop is connected to a monitor, and then both are off for a while.
        let world = world(&[WIDE], 20, 0);
        let alone = world.screens().remove(0);
        world.connect(&[WIDE, WIDE_TOO]);
        world.app().arrange(true);
        world.app().advance().unwrap();
        let (before, count) = (world.screens(), change_count(&world));
        world.connect(&[]);
        world.connect(&[WIDE, WIDE_TOO]);
        assert_eq!(world.screens(), [alone.clone(), alone]);
        world.app().arrange(true);
        assert_eq!((world.screens(), change_count(&world)), (before.clone(), count + 2));
        world.app().arrange(true);
        assert_eq!((world.screens(), change_count(&world)), (before, count + 2));
    }

    #[test]
    fn what_someone_has_chosen_in_windows_stays_until_the_next_change() {
        for monitors in [&[WIDE][..], &[WIDE, WIDE_TOO]] {
            let world = world(monitors, 20, 0);
            let count = change_count(&world);
            let choose = |picture: PathBuf| _ = world.system.screens.lock().unwrap().insert("first".into(), picture);
            choose("my own picture.jpg".into());
            world.app().arrange(true);
            choose(world.app().file(&world.app().settings(), "octo__walls/wide-3.png"));
            // From a collection, that is, and with the monitors as they were.
            world.app().arrange(false);
            assert_eq!(change_count(&world), count);
            world.app().advance().unwrap();
            assert_eq!(world.current()[0], format!("octo__walls/{}", world.screens()[0]));
        }
    }

    #[test]
    fn an_only_monitor_does_not_go_on_with_something_older() {
        let world = world(&[WIDE], 20, 0);
        let older = world.app().system.monitors()[0].shows.clone();
        world.connect(&[]);
        world.app().advance().unwrap();
        world.connect(&[WIDE]);
        world.system.screens.lock().unwrap().insert("first".into(), older);
        let new = world.current();
        assert_ne!(new, [format!("octo__walls/{}", world.screens()[0])]);
        world.app().arrange(true);
        assert_eq!(new, [format!("octo__walls/{}", world.screens()[0])]);
    }

    #[test]
    fn a_monitor_that_is_turned_gets_a_wallpaper_that_suits_it() {
        let world = world(&[WIDE, WIDE_TOO], 6, 6);
        let before = world.screens();
        world.connect(&[WIDE, UPRIGHT]);
        world.app().arrange(true);
        let screens = world.screens();
        assert_eq!(screens[0], before[0]);
        assert!(screens[1].starts_with("tall"), "{screens:?}");
        world.connect(&[WIDE, WIDE_TOO]);
        world.app().arrange(true);
        assert_eq!(world.screens(), before);
    }

    #[test]
    fn while_paused_new_monitors_are_left_alone() {
        let world = world(&[WIDE], 6, 6);
        world.app().stop().unwrap();
        world.connect(&[WIDE, UPRIGHT]);
        let count = change_count(&world);
        world.app().arrange(true);
        world.app().set_mode(Mode::Fit).unwrap();
        assert_eq!(change_count(&world), count + 1, "only what is there gets the new mode");
        world.app().start().unwrap();
        assert!(world.screens()[1].starts_with("tall"));
    }

    #[test]
    fn previous_and_next_go_through_what_was_on_all_monitors() {
        let world = world(&[WIDE, UPRIGHT], 10, 10);
        let mut seen = vec![world.screens()];
        for _ in 0..2 {
            world.app().next().unwrap();
            seen.push(world.screens());
        }
        for index in [1, 0] {
            world.app().previous().unwrap();
            assert_eq!(world.screens(), seen[index]);
        }
        assert!(world.app().previous().is_err());
        for index in [1, 2] {
            world.app().next().unwrap();
            assert_eq!(world.screens(), seen[index]);
        }
    }

    #[test]
    fn previous_skips_what_was_there_before_a_monitor_was_plugged_in() {
        let world = world(&[WIDE], 10, 0);
        let first = world.screens();
        world.app().advance().unwrap();
        world.connect(&[WIDE, WIDE_TOO]);
        world.app().arrange(true);
        assert!(world.app().previous().is_err());
        world.app().advance().unwrap();
        world.app().previous().unwrap();
        world.connect(&[WIDE]);
        world.app().arrange(true);
        world.app().previous().unwrap();
        assert_eq!(world.screens(), first, "without the monitor, it is of use again");
    }

    #[test]
    fn going_back_without_a_monitor_keeps_its_wallpaper_for_later() {
        let world = world(&[WIDE, WIDE_TOO], 10, 0);
        let before = world.screens();
        world.app().advance().unwrap();
        world.connect(&[WIDE]);
        world.app().arrange(true);
        world.app().previous().unwrap();
        assert_eq!((world.screens(), world.current().len()), (vec![before[0].clone()], 1));
        world.connect(&[WIDE, WIDE_TOO]);
        world.app().arrange(true);
        assert_eq!(world.screens(), before);
    }

    #[test]
    fn a_picked_wallpaper_goes_to_one_monitor() {
        let world = world(&[WIDE, UPRIGHT], 10, 10);
        let before = world.screens();
        let new = (0..).map(|n| format!("octo__walls/wide-{n}.png")).find(|name| !name.ends_with(&before[0])).unwrap();
        let file = new.rsplit('/').next().unwrap();
        world.pass_time(100);
        world.app().show(&new, Some(2), (0, 0)).unwrap();
        assert_eq!(world.screens(), [before[0].as_str(), file]);
        assert_eq!(world.app().state().changed, 1_000_100);
        world.app().previous().unwrap();
        assert_eq!(world.screens(), before);
        for (number, part) in [(0, "There are 2"), (3, "There are 2")] {
            let error = world.app().show(&new, Some(number), (0, 0)).unwrap_err().to_string();
            assert!(error.contains(part), "{error}");
        }
        world.app().set_mode(Mode::Span).unwrap();
        assert!(world.app().show(&new, Some(2), (0, 0)).unwrap_err().to_string().contains("Span"));
        world.connect(&[WIDE]);
        assert!(world.app().show(&new, Some(2), (0, 0)).unwrap_err().to_string().contains("only one"));
        world.app().show(&new, Some(1), (0, 0)).unwrap();
        assert_eq!(world.screens(), [file]);
    }

    #[test]
    fn without_saying_where_a_picked_wallpaper_goes_where_it_suits() {
        let world = world(&[WIDE, UPRIGHT, ("third", 1920, 1080)], 10, 10);
        let show = |kind: &str, near: (i32, i32)| {
            let before = world.screens();
            let new = (0..).map(|n| format!("{kind}-{n}.png")).find(|name| !before.contains(name)).unwrap();
            world.app().show(&format!("octo__walls/{new}"), None, near).unwrap();
            let changed: Vec<_> = (1..).zip(before.iter().zip(world.screens())).filter(|(_, (a, b))| *a != b).collect();
            assert_eq!((changed.len(), changed[0].1.1.clone()), (1, new));
            changed[0].0
        };
        assert_eq!(show("wide", (0, 0)), 1);
        assert_eq!(show("wide", (3100, 500)), 3, "where the window is");
        assert_eq!(show("wide", (2000, 500)), 1, "the window is on the upright one");
        assert_eq!(show("tall", (0, 0)), 2);
        assert_eq!(show("wide", (-5000, 0)), 1, "nowhere");
    }

    #[test]
    fn a_picked_wallpaper_leaves_the_users_own_on_the_other_monitor() {
        let world = World::new();
        world.connect(&[WIDE, UPRIGHT]);
        world.app().stop().unwrap();
        world.add_pictures("octo/walls", &[(5, "wide", 3840, 2160), (5, "tall", 2160, 3840)]);
        world.app().show("octo__walls/wide-1.png", None, (0, 0)).unwrap();
        assert_eq!(world.screens(), ["wide-1.png", "none"]);
        assert_eq!(world.current(), ["octo__walls/wide-1.png"]);
        world.app().start().unwrap();
        assert_eq!(world.screens()[0], "wide-1.png");
        assert!(world.screens()[1].starts_with("tall"));
    }

    #[test]
    fn an_image_that_cannot_be_shown_is_replaced_on_its_monitor_only() {
        let world = world(&[WIDE, UPRIGHT], 6, 6);
        *world.system.broken.lock().unwrap() = (0..5).map(|n| format!("tall-{n}.")).collect();
        for _ in 0..12 {
            let count = change_count(&world);
            world.app().advance().unwrap();
            assert_eq!(change_count(&world), count + 2, "nothing changes twice");
            assert_eq!(world.screens()[1], "tall-5.png");
        }
        *world.system.broken.lock().unwrap() = vec!["tall".into()];
        world.app().advance().unwrap();
        assert!(world.screens()[1].starts_with("wide"), "better than nothing");
        assert_eq!(world.app().state().problem, None);
    }

    #[test]
    fn after_an_update_the_wallpaper_stays_on_the_monitor_it_suits() {
        for monitors in [[WIDE, UPRIGHT], [UPRIGHT, WIDE], [WIDE, WIDE_TOO]] {
            let world = world(&[], 6, 6);
            let state = r#"{ "rotation": { "seed": 5, "position": 7, "history": ["octo__walls/wide-3.png"], "cursor": 0 }, "changed": 999000 }"#;
            std::fs::write(world.dir.path().join("settings/state.json"), state).unwrap();
            world.connect(&monitors);
            let shown = world.app().shown(&world.app().settings(), &world.app().state());
            assert!(shown.len() == 1 && shown[0].monitor.is_none() && shown[0].image.ends_with("wide-3.png"));
            world.app().arrange(true);
            let screens = world.screens();
            let keeps = monitors.iter().position(|monitor| monitor.1 > monitor.2).unwrap();
            assert_eq!(screens[keeps], "wide-3.png");
            assert_eq!(screens[1 - keeps].starts_with("tall"), monitors[1 - keeps] == UPRIGHT, "{screens:?}");
            assert_ne!(screens[0], screens[1]);
            assert_eq!(world.app().state().changed, 999_000);
        }
    }

    #[test]
    fn after_an_update_an_only_monitor_is_left_alone() {
        let world = world(&[], 6, 0);
        let count = change_count(&world);
        assert_eq!(world.app().state().rotation.current()[0].0, 0);
        world.connect(&[WIDE]);
        world.app().arrange(true);
        assert_eq!(change_count(&world), count);
    }

    #[test]
    fn during_the_first_download_each_monitor_waits_for_something_that_suits_it() {
        let world = World::new();
        world.connect(&[WIDE, WIDE_TOO, ("third", 1080, 1920)]);
        world.publish_pictures("octo/walls", &[(1, "tall", 2160, 3840), (30, "wide", 3840, 2160)]);
        let (seen, last_attempt) = (Mutex::new(Vec::new()), Mutex::new(Cell::new(0)));
        let watch = |_| {
            world.pass_time(2);
            // The tray hears about every change and also takes care of the monitors.
            world.app().keep_time(&last_attempt.lock().unwrap(), false);
            seen.lock().unwrap().push(world.screens());
        };
        world.app().add("octo/walls", None, &watch, &AtomicBool::new(false)).unwrap();
        for screens in seen.into_inner().unwrap() {
            assert!(screens[..2].iter().all(|image| image == "none" || image.starts_with("wide")), "{screens:?}");
            assert!(screens[2] == "none" || screens[2].starts_with("tall"), "{screens:?}");
        }
        let screens: HashSet<_> = world.screens().into_iter().collect();
        assert!(screens.len() == 3 && !screens.contains("none"), "{screens:?}");
        assert!(change_count(&world) <= 3, "and nothing changes twice");
    }

    #[test]
    fn after_the_first_download_nobody_is_left_without_a_wallpaper() {
        let world = world(&[WIDE, UPRIGHT], 5, 0);
        assert!(world.screens().iter().all(|image| image.starts_with("wide")), "{:?}", world.screens());
        assert_eq!(change_count(&world), 2);
    }

    #[test]
    fn a_wallpaper_that_is_removed_makes_room_on_either_monitor() {
        for removed in [0, 1] {
            let world = World::new();
            world.connect(&[WIDE, UPRIGHT]);
            world.add_pictures("wide/walls", &[(3, "wide", 3840, 2160)]);
            world.add_pictures("tall/walls", &[(3, "tall", 2160, 3840)]);
            world.app().advance().unwrap();
            let name = ["wide/walls", "tall/walls"][removed];
            world.app().remove(&world.app().find(name).unwrap()).unwrap();
            let left = ["tall", "wide"][removed];
            assert!(world.screens().iter().all(|image| image.starts_with(left)), "{name}: {:?}", world.screens());
        }
    }

    #[test]
    fn the_tray_arranges_wallpapers_without_running_wild() {
        let (world, last_attempt) = (world(&[WIDE], 6, 6), Cell::new(0));
        assert_eq!(world.app().keep_time(&last_attempt, true), Some(600));
        world.connect(&[WIDE, UPRIGHT]);
        let announcements = || world.system.announcements.load(Ordering::Relaxed);
        let before = announcements();
        world.app().keep_time(&last_attempt, true);
        assert!(world.screens()[1].starts_with("tall"));
        assert_eq!(announcements(), before + 1, "the window has to know");

        // Nothing can be shown on the next monitor. That must not lead to another attempt at once.
        *world.system.broken.lock().unwrap() = vec!["octo".into(), "wide".into(), "tall".into()];
        world.connect(&[WIDE, UPRIGHT, ("third", 1920, 1080)]);
        let before = announcements();
        world.app().keep_time(&last_attempt, true);
        assert_eq!(announcements(), before);
        world.system.broken.lock().unwrap().clear();
        world.app().keep_time(&last_attempt, true);
        assert!(world.screens()[2].starts_with("wide"));
    }

    #[test]
    fn while_the_wallpapers_are_out_of_reach_everything_stays_as_it_is() {
        let world = world(&[WIDE, UPRIGHT], 6, 6);
        let (folder, away) = (world.dir.path().join("wallpapers"), world.dir.path().join("away"));
        std::fs::rename(&folder, &away).unwrap();
        world.connect(&[WIDE, UPRIGHT, ("third", 1920, 1080)]);
        let (before, count) = (world.current(), change_count(&world));
        world.app().arrange(true);
        world.app().set_mode(Mode::Fit).unwrap();
        assert_eq!((world.current(), change_count(&world)), (before.clone(), count));
        std::fs::rename(&away, &folder).unwrap();
        world.app().arrange(true);
        assert_eq!(world.current()[..2], before);
        assert!(world.screens()[2].starts_with("wide"));
    }

    #[test]
    fn monitors_that_cannot_be_seen_at_the_moment_change_nothing() {
        let world = world(&[WIDE, UPRIGHT], 6, 6);
        let before = world.current();
        world.connect(&[]);
        world.app().arrange(true);
        assert_eq!(world.current(), before);
        world.connect(&[WIDE, UPRIGHT]);
        world.app().arrange(true);
        assert_eq!(world.current(), before);
    }

    #[test]
    fn files_are_measured_once_and_only_if_there_are_several_monitors() {
        let world = world(&[WIDE], 5, 5);
        let sizes = world.dir.path().join("settings/sizes.json");
        world.app().advance().unwrap();
        assert!(!sizes.exists());
        world.connect(&[WIDE, UPRIGHT]);
        world.app().advance().unwrap();
        let saved = std::fs::read_to_string(&sizes).unwrap();
        assert_eq!(saved.matches("\"width\": 3840").count(), 5, "{saved}");
        // Only a mark shows whether the file is written again.
        std::fs::write(&sizes, saved.clone() + " ").unwrap();
        world.app().advance().unwrap();
        assert_eq!(std::fs::read_to_string(&sizes).unwrap(), saved.clone() + " ");
        world.add_pictures("cat/pics", &[(2, "more", 3840, 2160)]);
        assert!(std::fs::read_to_string(&sizes).unwrap().contains("cat__pics/"), "right after the download");
        world.app().remove(&world.app().find("octo/walls").unwrap()).unwrap();
        world.add_pictures("dog/art", &[(1, "last", 3840, 2160)]);
        world.app().advance().unwrap();
        let saved = std::fs::read_to_string(&sizes).unwrap();
        assert!(
            saved.contains("cat__pics/") && saved.contains("dog__art/") && !saved.contains("octo__walls/"),
            "{saved}"
        );
    }

    fn refuse(world: &World, kinds: &[&str]) {
        *world.system.broken.lock().unwrap() = kinds.iter().map(|kind| kind.to_string()).collect();
    }

    #[test]
    fn images_that_windows_refuses_do_not_slow_down_the_slideshow() {
        let world = World::new();
        world.connect(&[WIDE]);
        world.app().stop().unwrap();
        world.add_pictures("octo/walls", &[(30, "bad", 3840, 2160), (8, "good", 3840, 2160)]);
        refuse(&world, &["bad"]);
        world.app().start().unwrap();
        let mut seen = HashSet::new();
        for number in 0..100 {
            let before = world.screens();
            world.app().advance().unwrap();
            // At first, only one may be known to work.
            assert!(world.screens() != before || number < 10, "{before:?} twice, change {number}");
            seen.extend(world.screens());
        }
        assert_eq!(seen.len(), 8, "{seen:?}");
        // What Windows accepts in the end takes part again.
        refuse(&world, &[]);
        for _ in 0..2 * 38 {
            world.app().advance().unwrap();
            seen.extend(world.screens());
        }
        assert_eq!(seen.len(), 38, "{seen:?}");
    }

    #[test]
    fn a_moment_of_trouble_has_no_lasting_effect() {
        let world = world(&[WIDE, UPRIGHT], 50, 3);
        refuse(&world, &["tall"]);
        world.app().advance().unwrap();
        refuse(&world, &[]);
        for _ in 0..10 {
            world.app().advance().unwrap();
            assert!(world.screens()[1].starts_with("tall"), "{:?}", world.screens());
        }
    }

    #[test]
    fn a_change_does_not_try_every_image_that_windows_refuses() {
        let world = World::new();
        world.connect(&[WIDE]);
        world.add_pictures("octo/walls", &[(8, "good", 3840, 2160)]);
        for _ in 0..8 {
            world.app().advance().unwrap();
        }
        refuse(&world, &["bad"]);
        world.add_pictures("cat/pics", &[(90, "bad", 3840, 2160)]);
        for _ in 0..30 {
            let before = world.system.attempts.load(Ordering::Relaxed);
            world.app().advance().unwrap();
            let attempts = world.system.attempts.load(Ordering::Relaxed) - before;
            assert!(attempts <= 10, "{attempts} attempts");
        }
    }

    #[test]
    fn with_a_single_wallpaper_that_works_there_is_no_error() {
        let world = World::new();
        world.connect(&[WIDE]);
        world.app().stop().unwrap();
        world.add_pictures("octo/walls", &[(50, "bad", 3840, 2160), (1, "good", 3840, 2160)]);
        world.app().show("octo__walls/good-0.png", None, (0, 0)).unwrap();
        refuse(&world, &["bad"]);
        for _ in 0..20 {
            world.app().advance().unwrap();
            assert_eq!((world.screens(), world.app().state().problem), (vec!["good-0.png".to_string()], None));
        }
    }

    #[test]
    fn if_going_back_fails_everything_stays_as_it_was() {
        let world = world(&[WIDE, UPRIGHT], 6, 6);
        world.app().advance().unwrap();
        let (before, state) = (world.screens(), world.app().state());
        refuse(&world, &["tall"]);
        assert!(world.app().previous().is_err());
        assert_eq!((world.screens(), world.app().state()), (before, state));
    }

    #[test]
    fn a_monitor_for_which_everything_is_refused_does_not_hold_up_the_other() {
        let world = World::new();
        world.connect(&[WIDE, UPRIGHT]);
        world.app().stop().unwrap();
        world.add_pictures("octo/walls", &[(60, "wide", 3840, 2160), (25, "tall", 2160, 3840)]);
        refuse(&world, &["tall"]);
        world.app().start().unwrap();
        world.app().arrange(false);
        for _ in 0..100 {
            let before = world.screens();
            world.app().advance().unwrap();
            let screens = world.screens();
            assert!(
                screens[0] != before[0] && screens[1] != before[1] && screens[0] != screens[1],
                "{before:?}, {screens:?}"
            );
        }
    }

    #[test]
    fn monitors_do_not_end_up_with_the_same_wallpaper_when_they_come_and_go() {
        for _ in 0..10 {
            let world = world(&[WIDE], 50, 0);
            // A laptop is closed when it is connected to a monitor, and opened later.
            world.connect(&[WIDE_TOO]);
            world.app().arrange(true);
            let alone = world.screens();
            world.connect(&[WIDE, WIDE_TOO]);
            world.app().arrange(true);
            let screens = world.screens();
            assert_eq!(screens[1], alone[0]);
            assert_ne!(screens[0], screens[1]);
        }
    }

    #[test]
    fn a_picked_wallpaper_is_not_replaced_by_what_was_there_before() {
        let pick = |world: &World| {
            world.app().show("octo__walls/tall-7.png", None, (0, 0)).unwrap();
            assert!(world.screens().contains(&"tall-7.png".to_string()));
        };
        // A tablet is turned back.
        let tablet = world(&[WIDE], 8, 8);
        tablet.connect(&[("first", 1080, 1920)]);
        tablet.app().arrange(true);
        pick(&tablet);
        tablet.connect(&[WIDE]);
        tablet.app().arrange(true);
        assert_eq!(tablet.screens(), ["tall-7.png"]);

        // A laptop is taken away from its monitor.
        let laptop = world(&[WIDE], 8, 8);
        laptop.connect(&[UPRIGHT]);
        laptop.app().arrange(true);
        pick(&laptop);
        laptop.connect(&[WIDE]);
        laptop.app().arrange(true);
        assert_eq!(laptop.screens(), ["tall-7.png"]);

        let spanned = world(&[WIDE, UPRIGHT], 8, 8);
        spanned.app().set_mode(Mode::Span).unwrap();
        pick(&spanned);
        spanned.app().set_mode(Mode::Fill).unwrap();
        assert_eq!(spanned.screens()[1], "tall-7.png");
    }

    #[test]
    fn a_pause_during_a_download_ends_all_changes() {
        let world = World::new();
        world.connect(&[WIDE, UPRIGHT]);
        world.publish_pictures("octo/walls", &[(30, "wide", 3840, 2160)]);
        let count = Mutex::new(0);
        let watch = |_| {
            world.pass_time(2);
            let mut count = count.lock().unwrap();
            *count += 1;
            if *count == 10 {
                world.app().stop().unwrap();
            }
        };
        world.app().add("octo/walls", None, &watch, &AtomicBool::new(false)).unwrap();
        assert_eq!(world.screens()[1], "none");
        world.app().start().unwrap();
        assert!(world.screens()[1].starts_with("wide"));
    }

    #[test]
    fn large_monitors_share_what_is_just_enough_for_one() {
        const HUGE: [(&str, u32, u32); 3] = [("first", 3840, 2160), ("second", 3840, 2160), ("third", 3840, 2160)];
        for monitors in [&HUGE[..2], &HUGE] {
            let world = World::new();
            world.connect(monitors);
            world.add_pictures("octo/walls", &[(10, "large", 3840, 2160), (30, "small", 1920, 1080)]);
            for _ in 0..20 {
                world.app().advance().unwrap();
                assert!(world.screens().iter().all(|image| image.starts_with("large")), "{:?}", world.screens());
            }
        }
    }

    #[test]
    fn with_one_suitable_wallpaper_for_two_monitors_the_others_still_take_turns() {
        let world = world(&[WIDE, WIDE_TOO], 1, 60);
        let mut seen = HashSet::new();
        for _ in 0..60 {
            world.app().advance().unwrap();
            seen.extend(world.screens());
        }
        assert!(seen.len() >= 60, "only {} different ones", seen.len());
    }

    #[test]
    fn a_round_goes_on_after_a_time_with_other_monitors() {
        let world = World::new();
        world.connect(&[WIDE]);
        world.add_pictures("octo/walls", &[(12, "large", 3840, 2160), (88, "small", 1920, 1080)]);
        let (mut seen, desk) = (HashSet::new(), [("third", 3840, 2160), ("fourth", 3840, 2160)]);
        for _ in 0..8 {
            world.connect(&[WIDE]);
            world.app().arrange(true);
            for _ in 0..10 {
                world.app().advance().unwrap();
                seen.extend(world.screens());
            }
            world.connect(&desk);
            world.app().arrange(true);
            for _ in 0..10 {
                world.app().advance().unwrap();
            }
        }
        // The large ones may well come more often.
        assert!(
            seen.iter().filter(|image| image.starts_with("small")).count() >= 65,
            "only {} different ones",
            seen.len()
        );
    }

    #[test]
    fn after_an_update_a_wallpaper_that_suits_no_monitor_stays_on_the_first() {
        let world = world(&[], 6, 6);
        let state = r#"{ "rotation": { "history": ["octo__walls/tall-3.png"], "cursor": 0 }, "changed": 999000 }"#;
        std::fs::write(world.dir.path().join("settings/state.json"), state).unwrap();
        world.connect(&[WIDE, WIDE_TOO]);
        world.app().arrange(true);
        let screens = world.screens();
        assert!(screens[0] == "tall-3.png" && screens[1].starts_with("wide"), "{screens:?}");
        assert_eq!(world.app().state().changed, 999_000);
    }

    #[test]
    fn pictures_next_to_the_collections_are_not_ours() {
        let world = world(&[WIDE], 6, 0);
        let count = change_count(&world);
        let own = world.dir.path().join("wallpapers/holiday.jpg");
        world.system.screens.lock().unwrap().insert("first".into(), own);
        world.app().arrange(true);
        assert_eq!((world.screens(), change_count(&world)), (vec!["holiday.jpg".to_string()], count));
    }

    #[test]
    fn a_large_monitor_gets_something_large_even_during_a_refresh() {
        let world = World::new();
        world.connect(&[WIDE]);
        let kinds = [(20, "large", 3840, 2160), (40, "small", 1920, 1080)];
        world.add_pictures("octo/walls", &kinds);
        let found = Mutex::new(Vec::new());
        let watch = |_| {
            for id in ["a", "b", "c", "d", "e", "f"] {
                world.connect(&[WIDE, (id, 3840, 2160)]);
                world.app().arrange(true);
                found.lock().unwrap().push(world.screens()[1].clone());
            }
        };
        let collection = world.app().find("octo/walls").unwrap();
        world.http.forget();
        world.publish_pictures("octo/walls", &[kinds[0], kinds[1], (4, "new", 1920, 1080)]);
        world.app().refresh(&collection, &watch, &AtomicBool::new(false)).unwrap();
        let found = found.into_inner().unwrap();
        assert!(found.len() > 6 && found.iter().all(|image| image.starts_with("large")), "{found:?}");
    }

    /// Monitors that come and go and are turned, and a user who does everything there is to do, in
    /// any order. What the slideshow believes must be what is there.
    #[test]
    fn whatever_happens_the_slideshow_knows_what_is_on_the_monitors() {
        let histories = std::env::var("HISTORIES").map_or(40, |count| count.parse().unwrap());
        for seed in 0..histories {
            let mut drawn = 0;
            let mut random = |below: usize| {
                drawn += 1;
                hash(seed, &format!("{drawn}")) as usize % below
            };
            let world = World::new();
            world.connect(&[WIDE]);
            world.add_pictures("octo/walls", &[(random(6), "wide", 3840, 2160), (1 + random(6), "tall", 2160, 3840)]);
            world.add_pictures("cat/pics", &[(random(20), "small", 1280, 720), (1, "square", 500, 500)]);
            let all: Vec<_> =
                world.app().enabled_images(&world.app().settings()).into_iter().map(|(name, _)| name).collect();
            let (last_attempt, mut steps) = (Cell::new(0), Vec::new());
            // In every other history, the user picks no wallpapers and Windows refuses none. If there
            // were always enough, no two may ever be the same.
            let (is_simple, mut always_enough) = (seed % 2 == 1, true);
            for _ in 0..40 {
                let (step, before) = (random(13), world.app().state().rotation);
                let mut fresh = false;
                match step {
                    0..=2 => {
                        let mut monitors = vec!["first", "second", "third"];
                        monitors.rotate_left(random(3));
                        monitors.truncate(random(4));
                        let turned = |id| if random(2) == 0 { (id, 1920, 1080) } else { (id, 1080, 1920) };
                        world.connect(&monitors.into_iter().map(turned).collect::<Vec<_>>());
                    }
                    3 | 4 => {
                        world.app().advance().unwrap();
                        fresh = true;
                    }
                    5 => world.app().next().unwrap(),
                    6 => _ = world.app().previous(),
                    7 => {
                        let (image, on) = (&all[random(all.len())], Some(random(4)).filter(|number| *number > 0));
                        let _ = if is_simple { Ok(()) } else { world.app().show(image, on, (0, 0)) };
                    }
                    8 => world.app().set_mode([Mode::Fill, Mode::Fit, Mode::Span][random(3)]).unwrap(),
                    9 => {
                        world.app().stop().unwrap();
                        world.app().start().unwrap();
                    }
                    10 => world.app().set_enabled(&world.app().find("cat").unwrap(), random(2) == 0).unwrap(),
                    11 => {
                        world.app().stop().unwrap();
                        let count = change_count(&world);
                        world.connect(&[WIDE, UPRIGHT]);
                        world.app().keep_time(&last_attempt, true);
                        assert_eq!(change_count(&world), count, "history {seed}: it is paused");
                        world.app().start().unwrap();
                    }
                    _ if is_simple => {}
                    _ => {
                        // For a moment, many images can't be shown.
                        *world.system.broken.lock().unwrap() = vec![format!("-{}.png", random(3)), "tall".into()];
                        let _ = world.app().advance();
                        world.system.broken.lock().unwrap().clear();
                    }
                }
                world.app().keep_time(&last_attempt, step <= 2 || step == 11);
                steps.push(step);

                let (settings, state) = (world.app().settings(), world.app().state());
                let (monitors, screens) = (world.app().system.monitors(), world.screens());
                let shown = world.app().shown(&settings, &state);
                let context = format!("history {seed}, steps {steps:?}, {screens:?}, {:?}", world.current());
                let keys: Vec<_> = state.rotation.current().iter().chain(&state.away).map(|(key, _)| key).collect();
                assert_eq!(keys.iter().collect::<HashSet<_>>().len(), keys.len(), "{context}, away: {:?}", state.away);
                if monitors.is_empty() {
                    continue;
                }
                let one_for_all = monitors.len() == 1 || settings.mode == Mode::Span;
                assert_eq!(shown.len(), if one_for_all { 1 } else { monitors.len() }, "{context}");
                for (index, screen) in screens.iter().enumerate() {
                    let of_this =
                        |shown: &&Shown| shown.monitor.as_ref().is_none_or(|(number, _)| *number == index + 1);
                    let image = &shown.iter().find(of_this).expect(&context).image;
                    assert_eq!(image.rsplit('/').next().unwrap(), screen, "{context}");
                }
                let images = world.app().enabled_images(&settings);
                always_enough &= images.len() >= monitors.len();
                if (fresh || is_simple && always_enough) && !one_for_all {
                    let different: HashSet<_> = screens.iter().collect();
                    assert_eq!(different.len(), monitors.len().min(images.len()), "{context}");
                }
                if fresh && !one_for_all {
                    for (monitor, screen) in monitors.iter().zip(&screens) {
                        let size = |name: &str| Size::of(&world.app().file(&settings, name)).unwrap().unwrap();
                        let suits = |name: &str| monitor.suits(size(name));
                        let is_on = |name: &str, screen: &String| name.ends_with(&format!("/{screen}"));
                        let (found, _) = images.iter().find(|(name, _)| is_on(name, screen)).expect(&context);
                        let is_free = |name: &str| !screens.iter().any(|screen| is_on(name, screen));
                        // In the middle of the change, a new round may have given some another chance.
                        let refused = |name: &str| before.is_refused(name) || state.rotation.is_refused(name);
                        let better = images.iter().find(|(name, _)| suits(name) && is_free(name) && !refused(name));
                        assert!(suits(found) || better.is_none(), "{screen}, not {better:?}: {context}");
                    }
                }
            }
        }
    }
}
