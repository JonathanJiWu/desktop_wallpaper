use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Deserializer, Serialize};

use crate::hash::hash;

/// Decides what to show next.
///
/// In each round, every image gets its turn once, in random order. Images added or removed at any
/// time simply take part or don't. Several monitors share the round, so what one of them has shown
/// doesn't come again on another. But not every image suits each of them, and one that has nothing
/// new to show before the round is over repeats what has been shown the least.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rotation {
    #[serde(deserialize_with = "read_history")]
    history: Vec<Scene>,
    cursor: usize,
    /// How many turns the images have had in this round.
    turns: BTreeMap<u32, u32>,
    /// How often Windows has refused images in this round.
    refused: BTreeMap<u32, u32>,
}

/// What is shown at one time: the monitors, by a number of their own, and an image for each. The
/// number is 0 if one image is for all of them.
pub type Scene = Vec<(u32, String)>;

/// The images that suit a monitor.
pub struct Choice<'a> {
    pub monitor: u32,
    pub images: Vec<&'a str>,
}

/// How far back "Previous" can go.
const HISTORY: usize = 50;

impl Rotation {
    pub fn current(&self) -> &[(u32, String)] {
        self.history.get(self.cursor).map_or(&[], Vec::as_slice)
    }

    /// Begins a new round if there is something to pick, but everything that these monitors can show
    /// has had its turn. The rest is for others, which may come back. Returns whether it did, for
    /// then there may be more to choose from.
    pub fn renew_round(&mut self, choices: &[Choice], scene: &[Option<String>]) -> bool {
        let mut open = choices.iter().zip(scene).filter(|(_, image)| image.is_none());
        let images = || choices.iter().flat_map(|choice| &choice.images);
        let is_over =
            open.any(|(choice, _)| !choice.images.is_empty()) && images().all(|image| self.turns_of(image) > 0);
        if is_over {
            let over: HashSet<_> = images().map(|image| id(image)).collect();
            let refused = std::mem::take(&mut self.refused);
            self.turns.retain(|id, _| !over.contains(id) && !refused.contains_key(id));
        }
        is_over
    }

    /// Picks an image for one of the monitors that have none in `scene` yet, the one with the
    /// least choice first. Returns its position and the image, or None if there is nothing to do.
    pub fn pick(
        &mut self,
        choices: &[Choice],
        scene: &[Option<String>],
        random: &mut dyn FnMut() -> u64,
    ) -> Option<(usize, String)> {
        let open = (0..choices.len()).filter(|&index| scene[index].is_none() && !choices[index].images.is_empty());
        let index = open.min_by_key(|&index| choices[index].images.len())?;
        let Choice { monitor, images } = &choices[index];
        let recent = self.recent(images);
        let free = |image: &&str| !scene.iter().flatten().any(|taken| taken == image);
        let there_now = self.current().iter().find(|(other, _)| other == monitor).map(|(_, image)| image.as_str());
        // With few images, something has to come again right away. At best, it changes places.
        let acceptable: [&dyn Fn(&&str) -> bool; 4] = [
            &|image| free(image) && !recent.contains(image),
            &|image| free(image) && Some(*image) != there_now,
            &free,
            &|_| true,
        ];
        let options = acceptable.iter().map(|accept| images.iter().copied().filter(accept).collect::<Vec<_>>());
        let mut options = options.into_iter().find(|options| !options.is_empty())?;
        let fewest = options.iter().map(|image| self.turns_of(image)).min();
        options.retain(|image| Some(self.turns_of(image)) == fewest);
        let image = options[(random() % options.len() as u64) as usize].to_string();
        self.take_turn(&image, choices);
        Some((index, image))
    }

    /// Notes that Windows couldn't show an image.
    pub fn refuse(&mut self, image: &str) {
        *self.refused.entry(id(image)).or_default() += 1;
    }

    /// Whether there is no point in trying an image again in this round. Once may have been bad luck.
    pub fn is_refused(&self, image: &str) -> bool {
        self.refused.get(&id(image)).is_some_and(|times| *times > 1)
    }

    /// Whether an image has been shown lately, which means that it can be.
    pub fn has_shown(&self, image: &str) -> bool {
        self.history.iter().flatten().any(|(_, other)| other == image)
    }

    /// Goes back in time, to the last scene that `usable` can make something of. None if there is
    /// no such scene.
    pub fn earlier<T>(&mut self, usable: impl Fn(&Scene) -> Option<T>) -> Option<T> {
        self.go_to_first((0..self.cursor.min(self.history.len())).rev(), usable)
    }

    /// Retraces the steps after going back.
    pub fn later<T>(&mut self, usable: impl Fn(&Scene) -> Option<T>) -> Option<T> {
        self.go_to_first(self.cursor + 1..self.history.len(), usable)
    }

    fn go_to_first<T>(
        &mut self,
        mut indexes: impl Iterator<Item = usize>,
        usable: impl Fn(&Scene) -> Option<T>,
    ) -> Option<T> {
        let (index, found) = indexes.find_map(|index| Some((index, usable(&self.history[index])?)))?;
        self.cursor = index;
        Some(found)
    }

    /// Records what is shown now.
    pub fn push(&mut self, scene: Scene) {
        self.history.truncate(self.cursor + 1);
        self.history.push(scene);
        if self.history.len() > HISTORY {
            self.history.remove(0);
        }
        self.cursor = self.history.len() - 1;
    }

    /// Records that the user picked an image themselves. It counts as if it had been shown as often
    /// as any other, so that it doesn't come again soon.
    pub fn show(&mut self, scene: Scene, picked: &str) {
        let most = self.turns.values().max().copied();
        self.turns.insert(id(picked), most.unwrap_or(1));
        if self.current() != scene {
            self.push(scene);
        }
    }

    /// Corrects what is shown now, because the monitors aren't the same as before.
    pub fn replace(&mut self, scene: Scene) {
        match self.history.get_mut(self.cursor) {
            Some(current) => *current = scene,
            None => self.push(scene),
        }
    }

    /// Counts a turn. An image that is new in the middle of a round joins the others where they are.
    /// Otherwise it would come again and again until it has caught up.
    fn take_turn(&mut self, image: &str, choices: &[Choice]) {
        let least =
            |choice: &Choice| choice.images.iter().map(|other| self.turns_of(other)).filter(|turns| *turns > 0).min();
        let turns = match self.turns_of(image) {
            0 => {
                let its_choices = choices.iter().filter(|choice| choice.images.contains(&image));
                its_choices.filter_map(least).max().unwrap_or(1)
            }
            turns => turns + 1,
        };
        self.turns.insert(id(image), turns);
    }

    fn turns_of(&self, image: &str) -> u32 {
        self.turns.get(&id(image)).copied().unwrap_or(0)
    }

    /// What shouldn't come back yet: the images on the monitors now and the last few that would
    /// also suit this one. How many depends on how much choice there is.
    fn recent(&self, images: &[&str]) -> Vec<&str> {
        let spacing = if images.len() < 2 { 0 } else { (images.len() / 2).min(10) };
        let shown = self.history.iter().take(self.cursor + 1).rev().flatten().map(|(_, image)| image.as_str());
        let mut recent: Vec<_> =
            shown.filter(|image| images.iter().any(|other| other == image)).take(spacing).collect();
        recent.extend(self.current().iter().map(|(_, image)| image.as_str()));
        recent
    }
}

/// Short, because there can be thousands of images. If two of them ever have the same one, each
/// counts as the other's turn, which nobody will notice.
fn id(image: &str) -> u32 {
    hash(0, image) as u32
}

/// Version 0.1.0 had one image for all monitors and saved just that.
fn read_history<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Scene>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Entry {
        Scene(Scene),
        Image(String),
    }
    let to_scene = |entry| match entry {
        Entry::Scene(scene) => scene,
        Entry::Image(image) => vec![(0, image)],
    };
    Ok(Vec::deserialize(deserializer)?.into_iter().map(to_scene).collect())
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use super::*;

    fn images(count: usize) -> Vec<String> {
        (0..count).map(|n| format!("octo__walls/{n}.jpg")).collect()
    }

    /// A small deterministic generator so failures reproduce.
    fn random(mut state: u64) -> impl FnMut() -> u64 {
        move || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            state ^ (state >> 29)
        }
    }

    fn choice(monitor: u32, images: &[String]) -> Choice<'_> {
        Choice { monitor, images: images.iter().map(String::as_str).collect() }
    }

    /// Changes several monitors at once, given what suits each of them.
    fn change(rotation: &mut Rotation, suitable: &[&[String]], random: &mut dyn FnMut() -> u64) -> Vec<String> {
        let choices: Vec<_> = (1..).zip(suitable).map(|(monitor, images)| choice(monitor, images)).collect();
        let mut scene = vec![None; choices.len()];
        loop {
            rotation.renew_round(&choices, &scene);
            let Some((index, image)) = rotation.pick(&choices, &scene, random) else { break };
            scene[index] = Some(image);
        }
        let scene: Vec<_> = scene.into_iter().flatten().collect();
        rotation.push((1..).zip(scene.clone()).collect());
        scene
    }

    /// The same with a single monitor.
    fn advance(rotation: &mut Rotation, images: &[String], random: &mut dyn FnMut() -> u64) -> String {
        change(rotation, &[images], random).remove(0)
    }

    fn current(rotation: &Rotation) -> &str {
        &rotation.current()[0].1
    }

    fn any(scene: &Scene) -> Option<String> {
        Some(scene[0].1.clone())
    }

    #[test]
    fn shows_every_image_once_before_repeating_any() {
        for count in [1, 2, 3, 10, 200] {
            let (images, mut rng, mut rotation) = (images(count), random(count as u64), Rotation::default());
            for round in 0..3 {
                let shown: HashSet<_> = (0..count).map(|_| advance(&mut rotation, &images, &mut rng)).collect();
                assert_eq!(shown.len(), count, "round {round} of {count} images");
            }
        }
    }

    #[test]
    fn never_shows_the_same_image_twice_in_a_row() {
        for count in 2..12 {
            let (images, mut rng, mut rotation) = (images(count), random(7), Rotation::default());
            let mut last = String::new();
            for _ in 0..count * 30 {
                let shown = advance(&mut rotation, &images, &mut rng);
                assert_ne!(shown, last, "{count} images");
                last = shown;
            }
        }
    }

    #[test]
    fn each_round_has_a_new_order() {
        let (images, mut rng, mut rotation) = (images(20), random(1), Rotation::default());
        let mut round = || (0..20).map(|_| advance(&mut rotation, &images, &mut rng)).collect::<Vec<_>>();
        assert_ne!(round(), round());
    }

    #[test]
    fn a_single_image_is_shown_again_and_without_images_there_is_nothing_to_pick() {
        let mut rotation = Rotation::default();
        assert_eq!(rotation.pick(&[Choice { monitor: 1, images: vec![] }], &[None], &mut random(1)), None);
        for _ in 0..3 {
            assert_eq!(advance(&mut rotation, &images(1), &mut random(1)), images(1)[0]);
        }
    }

    #[test]
    fn previous_and_next_retrace_what_was_shown() {
        let (images, mut rng, mut rotation) = (images(10), random(3), Rotation::default());
        let shown: Vec<_> = (0..4).map(|_| advance(&mut rotation, &images, &mut rng)).collect();
        assert_eq!(rotation.earlier(any).as_ref(), Some(&shown[2]));
        assert_eq!(rotation.earlier(any).as_ref(), Some(&shown[1]));
        assert_eq!(rotation.later(any).as_ref(), Some(&shown[2]));
        assert_eq!(current(&rotation), shown[2]);
        assert_eq!(rotation.later(any).as_ref(), Some(&shown[3]));
        assert_eq!(rotation.later(any), None, "then it is time for something new");
        assert_eq!(current(&rotation), shown[3]);
    }

    #[test]
    fn previous_at_the_beginning_is_none_and_changes_nothing() {
        let mut rotation = Rotation::default();
        assert_eq!(rotation.earlier(any), None);
        let first = advance(&mut rotation, &images(5), &mut random(3));
        assert_eq!(rotation.earlier(any), None);
        assert_eq!(current(&rotation), first);
    }

    #[test]
    fn previous_and_next_skip_what_cannot_be_shown() {
        let (images, mut rng, mut rotation) = (images(6), random(3), Rotation::default());
        let shown: Vec<_> = (0..3).map(|_| advance(&mut rotation, &images, &mut rng)).collect();
        let usable = |scene: &Scene| any(scene).filter(|image| *image != shown[1]);
        assert_eq!(rotation.earlier(usable).as_ref(), Some(&shown[0]));
        assert_eq!(rotation.later(usable).as_ref(), Some(&shown[2]));
    }

    #[test]
    fn the_scheduled_change_after_previous_shows_something_new() {
        let (images, mut rng, mut rotation) = (images(10), random(3), Rotation::default());
        let shown: Vec<_> = (0..3).map(|_| advance(&mut rotation, &images, &mut rng)).collect();
        rotation.earlier(any);
        assert!(!shown.contains(&advance(&mut rotation, &images, &mut rng)));
        assert_eq!(rotation.later(any), None);
        assert_eq!(rotation.earlier(any).as_ref(), Some(&shown[1]));
    }

    #[test]
    fn a_picked_image_is_current_and_has_had_its_turn() {
        for pick in 0..5 {
            let (images, mut rng, mut rotation) = (images(5), random(9), Rotation::default());
            let first = advance(&mut rotation, &images, &mut rng);
            rotation.show(vec![(1, images[pick].clone())], &images[pick]);
            assert_eq!(current(&rotation), images[pick]);
            let left = if first == images[pick] { 4 } else { 3 };
            let next: Vec<_> = (0..left).map(|_| advance(&mut rotation, &images, &mut rng)).collect();
            assert!(!next.contains(&images[pick]) && !next.contains(&first), "{pick}: {next:?}");
        }
    }

    #[test]
    fn picking_what_is_there_already_does_not_count_as_a_change() {
        let mut rotation = Rotation::default();
        for image in ["a", "b", "b"] {
            rotation.show(vec![(1, image.into())], image);
        }
        assert_eq!(rotation.earlier(any).as_deref(), Some("a"));
    }

    #[test]
    fn images_added_and_removed_in_the_middle_of_a_round_are_respected() {
        let (mut rng, mut rotation) = (random(5), Rotation::default());
        let first: Vec<_> = (0..3).map(|_| advance(&mut rotation, &images(4), &mut rng)).collect();
        let all = images(20).split_off(2);
        let round: HashSet<_> = all.iter().filter(|image| !first.contains(image)).cloned().collect();
        let shown: HashSet<_> = round.iter().map(|_| advance(&mut rotation, &all, &mut rng)).collect();
        assert_eq!(shown, round, "the new ones take part at once, and the ones that are gone never come");
    }

    #[test]
    fn survives_a_restart_in_the_middle_of_a_round() {
        let (images, mut rng, mut rotation) = (images(30), random(11), Rotation::default());
        let mut shown: HashSet<_> = (0..13).map(|_| advance(&mut rotation, &images, &mut rng)).collect();
        let saved = serde_json::to_string(&rotation).unwrap();
        let mut rotation: Rotation = serde_json::from_str(&saved).unwrap();
        shown.extend((0..17).map(|_| advance(&mut rotation, &images, &mut rng)));
        assert_eq!(shown.len(), 30);
        assert!(saved.len() < 2000, "state stays small: {} bytes", saved.len());
    }

    #[test]
    fn history_is_bounded() {
        let (images, mut rng, mut rotation) = (images(300), random(2), Rotation::default());
        for _ in 0..700 {
            advance(&mut rotation, &images, &mut rng);
        }
        assert_eq!(rotation.history.len(), HISTORY);
        assert!(rotation.turns.len() <= 300);
    }

    #[test]
    fn reads_what_version_0_1_0_has_saved() {
        let saved =
            r#"{ "seed": 9, "position": 17, "history": ["walls/a.jpg", "walls/b.jpg", "walls/c.jpg"], "cursor": 1 }"#;
        let mut rotation: Rotation = serde_json::from_str(saved).unwrap();
        assert_eq!(rotation.current(), [(0, "walls/b.jpg".to_string())]);
        assert_eq!(rotation.earlier(any).as_deref(), Some("walls/a.jpg"));
    }

    #[test]
    fn two_monitors_never_show_the_same_image_and_never_keep_one() {
        for count in 2..12 {
            let (images, mut rng, mut rotation) = (images(count), random(4), Rotation::default());
            let mut last = vec![String::new(); 2];
            for _ in 0..count * 30 {
                let shown = change(&mut rotation, &[&images, &images], &mut rng);
                assert_ne!(shown[0], shown[1], "{count} images");
                assert!(shown[0] != last[0] && shown[1] != last[1], "{count} images: {last:?}, then {shown:?}");
                last = shown;
            }
        }
    }

    #[test]
    fn several_monitors_share_the_round() {
        for (count, monitors) in [(10, 2), (11, 2), (200, 2), (30, 3), (50, 3)] {
            let (images, mut rng, mut rotation) = (images(count), random(count as u64), Rotation::default());
            let suitable = vec![images.as_slice(); monitors];
            let mut shown: Vec<String> = Vec::new();
            while shown.len() < count * 4 {
                shown.extend(change(&mut rotation, &suitable, &mut rng));
            }
            for (number, round) in shown.chunks(count).enumerate() {
                let different: HashSet<_> = round.iter().collect();
                assert_eq!(different.len(), round.len(), "round {number} of {count} images on {monitors} monitors");
            }
        }
    }

    #[test]
    fn with_a_single_image_every_monitor_shows_it() {
        let (images, mut rotation) = (images(1), Rotation::default());
        for _ in 0..3 {
            let shown = change(&mut rotation, &[&images, &images], &mut random(1));
            assert_eq!(shown, [images[0].clone(), images[0].clone()]);
        }
    }

    #[test]
    fn the_monitor_with_the_least_choice_goes_first() {
        let (images, mut rng, mut rotation) = (images(4), random(6), Rotation::default());
        for _ in 0..20 {
            let shown = change(&mut rotation, &[&images, &images[2..3]], &mut rng);
            assert_eq!(shown[1], images[2]);
            assert_ne!(shown[0], images[2], "the only one for the other monitor");
        }
    }

    #[test]
    fn a_monitor_with_little_choice_repeats_it_evenly_without_disturbing_the_others() {
        let all = images(105);
        let (upright, wide) = all.split_at(5);
        let (mut rng, mut rotation) = (random(8), Rotation::default());
        let shown: Vec<_> = (0..200).map(|_| change(&mut rotation, &[wide, upright], &mut rng)).collect();
        for round in shown.chunks(100) {
            assert_eq!(round.iter().map(|scene| &scene[0]).collect::<HashSet<_>>().len(), 100);
        }
        let on_the_second: Vec<_> = shown.iter().map(|scene| &scene[1]).collect();
        for scenes in on_the_second.windows(10) {
            assert_eq!(scenes.iter().collect::<HashSet<_>>().len(), 5, "all of them within ten changes: {scenes:?}");
        }
        for scenes in on_the_second.windows(3) {
            assert_eq!(scenes.iter().collect::<HashSet<_>>().len(), 3, "and none again right away: {scenes:?}");
        }
    }

    /// If some images suit both monitors and are shown more often for that reason, the rest must
    /// still come round again.
    #[test]
    fn no_image_is_forgotten_when_monitors_have_only_some_in_common() {
        let all = images(90);
        let (mut rng, mut rotation) = (random(12), Rotation::default());
        let mut last_seen: HashMap<String, usize> = all.iter().map(|image| (image.clone(), 0)).collect();
        for time in 1..2000 {
            for image in change(&mut rotation, &[&all[..35], &all], &mut rng) {
                last_seen.insert(image, time);
            }
            let (image, since) =
                last_seen.iter().map(|(image, seen)| (image, time - seen)).max_by_key(|x| x.1).unwrap();
            assert!(since <= 180, "{image} hasn't been shown for {since} changes");
        }
    }

    #[test]
    fn a_new_monitor_gets_something_else_than_the_others_show() {
        for seed in 0..50 {
            let (images, mut rng, mut rotation) = (images(5), random(seed), Rotation::default());
            let first = advance(&mut rotation, &images, &mut rng);
            let scene = [Some(first.clone()), None];
            let (index, second) = rotation.pick(&[choice(1, &images), choice(2, &images)], &scene, &mut rng).unwrap();
            assert_eq!(index, 1);
            assert_ne!(second, first);
            rotation.replace(vec![(1, first), (2, second)]);
            assert_eq!(rotation.current().len(), 2);
            assert_eq!(rotation.earlier(any), None, "that wasn't another change");
        }
    }

    #[test]
    fn images_that_are_new_in_the_middle_of_a_round_do_not_crowd_out_the_others() {
        let (wide, upright) = (images(1000).split_off(100), images(40));
        let (mut rng, mut rotation) = (random(3), Rotation::default());
        for _ in 0..200 {
            change(&mut rotation, &[&wide, &upright[..10]], &mut rng);
        }
        let shown: Vec<_> = (0..80).map(|_| change(&mut rotation, &[&wide, &upright], &mut rng).remove(1)).collect();
        assert_eq!(shown[..30].iter().collect::<HashSet<_>>().len(), 30, "first the new ones");
        assert_eq!(shown[30..70].iter().collect::<HashSet<_>>().len(), 40, "then all of them: {:?}", &shown[30..]);
    }

    #[test]
    fn a_picked_image_does_not_come_again_and_again_to_catch_up() {
        let (wide, upright) = (images(1000).split_off(100), images(10));
        let (mut rng, mut rotation) = (random(3), Rotation::default());
        for _ in 0..100 {
            change(&mut rotation, &[&wide, &upright[..9]], &mut rng);
        }
        let now = rotation.current()[0].clone();
        rotation.show(vec![now, (2, upright[9].clone())], &upright[9]);
        let shown: Vec<_> = (0..40).map(|_| change(&mut rotation, &[&wide, &upright], &mut rng).remove(1)).collect();
        assert!(shown.iter().filter(|image| **image == upright[9]).count() <= 5, "{shown:?}");
    }

    #[test]
    fn picking_for_one_monitor_is_no_turn_for_what_is_on_the_others() {
        let (wide, upright) = (images(100).split_off(50), images(5));
        let (mut rng, mut rotation) = (random(3), Rotation::default());
        let stays = change(&mut rotation, &[&wide, &upright], &mut rng).remove(1);
        for image in &wide[..20] {
            rotation.show(vec![(1, image.clone()), (2, stays.clone())], image);
        }
        let shown: Vec<_> = (0..12).map(|_| change(&mut rotation, &[&wide, &upright], &mut rng).remove(1)).collect();
        assert!(shown.contains(&stays), "{stays}: {shown:?}");
    }

    #[test]
    fn a_damaged_cursor_does_no_harm() {
        let saved = r#"{ "history": ["walls/a.jpg"], "cursor": 17 }"#;
        let mut rotation: Rotation = serde_json::from_str(saved).unwrap();
        assert_eq!(rotation.current(), []);
        assert_eq!(rotation.earlier(any).as_deref(), Some("walls/a.jpg"));
        let mut rotation: Rotation = serde_json::from_str(saved).unwrap();
        advance(&mut rotation, &images(3), &mut random(1));
        assert_eq!(rotation.current().len(), 1);
    }

    #[test]
    fn a_refused_image_takes_part_again_in_the_next_round() {
        let (all, mut rng, mut rotation) = (images(10), random(5), Rotation::default());
        let (refused, others) = all.split_first().unwrap();
        for _ in 0..2 {
            assert!(!rotation.is_refused(refused), "once may have been bad luck");
            rotation.take_turn(refused, &[choice(1, &all)]);
            rotation.refuse(refused);
        }
        assert!(rotation.is_refused(refused));
        for _ in others {
            advance(&mut rotation, others, &mut rng);
        }
        assert!(rotation.renew_round(&[choice(1, others)], &[None]));
        assert!(!rotation.is_refused(refused));
        let round: HashSet<_> = all.iter().map(|_| advance(&mut rotation, &all, &mut rng)).collect();
        assert_eq!(round.len(), 10, "each of them once");
    }
}
