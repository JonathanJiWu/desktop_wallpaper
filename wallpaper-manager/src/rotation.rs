use serde::{Deserialize, Serialize};

use crate::hash::hash;

/// Decides what to show next.
///
/// Every image gets a pseudo-random rank from `seed`; a cycle walks the ranks upwards, so each
/// image is shown once per cycle, in random order, without storing the order. Images added or
/// removed at any time simply join or leave the walk.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rotation {
    seed: u64,
    position: u64,
    history: Vec<String>,
    cursor: usize,
}

/// How far back "Previous" can go.
const HISTORY: usize = 50;

impl Rotation {
    pub fn current(&self) -> Option<&str> {
        self.history.get(self.cursor).map(String::as_str)
    }

    /// The scheduled change: always something not shown recently.
    pub fn advance(&mut self, images: &[String], random: &mut dyn FnMut() -> u64) -> Option<String> {
        self.history.truncate(self.cursor + 1);
        let recent = self.recent(images.len());
        let mut pick = None;
        if self.seed != 0 {
            pick = lowest_rank(images, self.seed, |rank, image| rank > self.position && !recent.contains(image));
        }
        if pick.is_none() {
            // Everything has been shown: start a new cycle in a new order.
            self.seed = new_seed(images, &recent, random);
            pick = lowest_rank(images, self.seed, |_, image| !recent.contains(image));
        }
        let (rank, image) = pick?;
        self.position = rank;
        self.push(&image);
        Some(image)
    }

    /// The Next button: retraces steps after Previous, otherwise advances.
    pub fn next(&mut self, images: &[String], random: &mut dyn FnMut() -> u64) -> Option<String> {
        let later = (self.cursor + 1..self.history.len()).find(|&i| images.contains(&self.history[i]));
        self.go_to(later).or_else(|| self.advance(images, random))
    }

    /// The Previous button. None when there is nothing earlier.
    pub fn previous(&mut self, images: &[String]) -> Option<String> {
        let earlier = (0..self.cursor).rev().find(|&i| images.contains(&self.history[i]));
        self.go_to(earlier)
    }

    /// Records an image the user picked themselves.
    pub fn show(&mut self, image: &str) {
        self.history.truncate(self.cursor + 1);
        if self.current() != Some(image) {
            self.push(image);
        }
    }

    fn go_to(&mut self, index: Option<usize>) -> Option<String> {
        self.cursor = index?;
        self.current().map(Into::into)
    }

    fn push(&mut self, image: &str) {
        self.history.push(image.into());
        if self.history.len() > HISTORY {
            self.history.remove(0);
        }
        self.cursor = self.history.len() - 1;
    }

    /// The last few images shown, which shouldn't come back yet. How many depends on how much
    /// choice there is; with a single image there is none.
    fn recent(&self, image_count: usize) -> Vec<String> {
        let spacing = if image_count < 2 { 0 } else { (image_count / 4).clamp(1, 5) };
        self.history.iter().rev().take(spacing).cloned().collect()
    }
}

fn lowest_rank(images: &[String], seed: u64, accept: impl Fn(u64, &String) -> bool) -> Option<(u64, String)> {
    let ranked = images.iter().map(|image| (hash(seed, image), image));
    ranked.filter(|(rank, image)| accept(*rank, image)).min().map(|(rank, image)| (rank, image.clone()))
}

/// Picks an order that doesn't begin with the images the last one ended with.
fn new_seed(images: &[String], recent: &[String], random: &mut dyn FnMut() -> u64) -> u64 {
    let mut seed = 1;
    for _ in 0..64 {
        seed = random().max(1);
        let mut ranks: Vec<_> = images.iter().map(|image| (hash(seed, image), image)).collect();
        ranks.sort_unstable();
        if !ranks.iter().take(recent.len()).any(|(_, image)| recent.contains(image)) {
            break;
        }
    }
    seed
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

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

    #[test]
    fn shows_every_image_once_before_repeating_any() {
        for count in [1, 2, 3, 10, 200] {
            let (images, mut rng, mut rotation) = (images(count), random(count as u64), Rotation::default());
            for cycle in 0..3 {
                let shown: HashSet<_> = (0..count).map(|_| rotation.advance(&images, &mut rng).unwrap()).collect();
                assert_eq!(shown.len(), count, "cycle {cycle} of {count} images");
            }
        }
    }

    #[test]
    fn never_shows_the_same_image_twice_in_a_row() {
        for count in 2..12 {
            let (images, mut rng, mut rotation) = (images(count), random(7), Rotation::default());
            let mut last = None;
            for _ in 0..count * 30 {
                let shown = rotation.advance(&images, &mut rng);
                assert_ne!(shown, last, "{count} images");
                last = shown;
            }
        }
    }

    #[test]
    fn each_cycle_has_a_new_order() {
        let (images, mut rng, mut rotation) = (images(20), random(1), Rotation::default());
        let mut cycle = || (0..20).map(|_| rotation.advance(&images, &mut rng).unwrap()).collect::<Vec<_>>();
        assert_ne!(cycle(), cycle());
    }

    #[test]
    fn a_single_image_is_shown_again_and_no_images_is_none() {
        let mut rotation = Rotation::default();
        assert_eq!(rotation.advance(&[], &mut random(1)), None);
        assert_eq!(rotation.advance(&images(1), &mut random(1)), Some(images(1)[0].clone()));
        assert_eq!(rotation.advance(&images(1), &mut random(1)), Some(images(1)[0].clone()));
    }

    #[test]
    fn previous_and_next_retrace_what_was_shown() {
        let (images, mut rng, mut rotation) = (images(10), random(3), Rotation::default());
        let shown: Vec<_> = (0..4).map(|_| rotation.advance(&images, &mut rng).unwrap()).collect();
        assert_eq!(rotation.previous(&images).as_ref(), Some(&shown[2]));
        assert_eq!(rotation.previous(&images).as_ref(), Some(&shown[1]));
        assert_eq!(rotation.next(&images, &mut rng).as_ref(), Some(&shown[2]));
        assert_eq!(rotation.current(), Some(shown[2].as_str()));
        assert_eq!(rotation.next(&images, &mut rng).as_ref(), Some(&shown[3]));
        assert!(!shown.contains(&rotation.next(&images, &mut rng).unwrap()), "then something new");
    }

    #[test]
    fn previous_at_the_beginning_is_none_and_changes_nothing() {
        let (images, mut rng, mut rotation) = (images(5), random(3), Rotation::default());
        assert_eq!(rotation.previous(&images), None);
        let first = rotation.advance(&images, &mut rng);
        assert_eq!(rotation.previous(&images), None);
        assert_eq!(rotation.current(), first.as_deref());
    }

    #[test]
    fn previous_skips_images_that_are_gone() {
        let (all, mut rng, mut rotation) = (images(6), random(3), Rotation::default());
        let shown: Vec<_> = (0..3).map(|_| rotation.advance(&all, &mut rng).unwrap()).collect();
        let left: Vec<_> = all.into_iter().filter(|image| *image != shown[1]).collect();
        assert_eq!(rotation.previous(&left).as_ref(), Some(&shown[0]));
    }

    #[test]
    fn the_scheduled_change_after_previous_shows_something_new() {
        let (images, mut rng, mut rotation) = (images(10), random(3), Rotation::default());
        let shown: Vec<_> = (0..3).map(|_| rotation.advance(&images, &mut rng).unwrap()).collect();
        rotation.previous(&images);
        assert!(!shown.contains(&rotation.advance(&images, &mut rng).unwrap()));
    }

    #[test]
    fn a_picked_image_is_current_and_not_repeated_right_after() {
        for pick in 0..5 {
            let (images, mut rng, mut rotation) = (images(5), random(9), Rotation::default());
            let first = rotation.advance(&images, &mut rng).unwrap();
            rotation.show(&images[pick]);
            assert_eq!(rotation.current(), Some(images[pick].as_str()));
            assert_ne!(rotation.advance(&images, &mut rng).as_ref(), Some(&images[pick]));
            if first != images[pick] {
                rotation.previous(&images);
                assert_eq!(rotation.previous(&images), Some(first));
            }
        }
    }

    #[test]
    fn images_added_and_removed_mid_cycle_are_respected() {
        let (mut all, mut rng, mut rotation) = (images(4), random(5), Rotation::default());
        rotation.advance(&all, &mut rng);
        all = images(40).split_off(20);
        for _ in 0..60 {
            assert!(all.contains(&rotation.advance(&all, &mut rng).unwrap()));
        }
    }

    #[test]
    fn survives_a_restart_mid_cycle() {
        let (images, mut rng, mut rotation) = (images(30), random(11), Rotation::default());
        let mut shown: HashSet<_> = (0..13).map(|_| rotation.advance(&images, &mut rng).unwrap()).collect();
        let saved = serde_json::to_string(&rotation).unwrap();
        let mut rotation: Rotation = serde_json::from_str(&saved).unwrap();
        shown.extend((0..17).map(|_| rotation.advance(&images, &mut rng).unwrap()));
        assert_eq!(shown.len(), 30);
        assert!(saved.len() < 2000, "state stays small: {} bytes", saved.len());
    }

    #[test]
    fn history_is_bounded() {
        let (images, mut rng, mut rotation) = (images(300), random(2), Rotation::default());
        for _ in 0..300 {
            rotation.advance(&images, &mut rng);
        }
        assert_eq!(rotation.history.len(), HISTORY);
    }
}
