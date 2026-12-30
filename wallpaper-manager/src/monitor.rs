//! The monitors, and which images suit them.

use std::path::PathBuf;

use crate::hash::hash;
use crate::picture::Size;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Monitor {
    /// What Windows calls it. This stays the same when the monitor is unplugged and comes back.
    pub id: String,
    /// Where its upper left corner is on the desktop.
    pub left: i32,
    pub top: i32,
    pub size: Size,
    /// The file that Windows shows there.
    pub shows: PathBuf,
}

/// An image of the slideshow.
pub struct Image {
    /// The folder of its collection, a slash, and its path within the collection.
    pub name: String,
    /// None if nobody has asked for it or if it is unknown.
    pub size: Option<Size>,
}

/// With at least this many images that are large enough for a monitor, it can do without others.
const ENOUGH: usize = 10;

impl Monitor {
    /// Stands for this monitor in what is saved. A monitor that has been turned counts as another
    /// one, because it needs other images. Never 0.
    pub fn key(&self) -> u32 {
        let turned = if self.size.width < self.size.height { "upright" } else { "" };
        (hash(0, &format!("{}{turned}", self.id)) as u32).max(1)
    }

    pub fn contains(&self, (x, y): (i32, i32)) -> bool {
        let within = |position: i32, start: i32, length: u32| {
            position >= start && i64::from(position) < i64::from(start) + i64::from(length)
        };
        within(x, self.left, self.size.width) && within(y, self.top, self.size.height)
    }

    /// Whether an image of this size is as upright as the monitor, or as wide. Squares go with both.
    pub fn suits(&self, size: Size) -> bool {
        let upright = |size: Size| size.width.cmp(&size.height);
        upright(size).is_eq() || upright(self.size).is_eq() || upright(size) == upright(self.size)
    }

    pub fn is_suited_by_any(&self, images: &[&Image]) -> bool {
        images.iter().any(|image| image.size.is_some_and(|size| self.suits(size)))
    }

    /// The images to choose from for this monitor: those that suit it, or all if there are none.
    /// If there are enough of them that are large enough, only those.
    pub fn choose_from<'a>(&self, images: &[&'a Image]) -> Vec<&'a str> {
        let may_suit = |image: &&Image| image.size.is_none_or(|size| self.suits(size));
        let suited: Vec<_> = images.iter().copied().filter(may_suit).collect();
        // Images of unknown size may suit it, but they are no reason to do without all others.
        let suited = if self.is_suited_by_any(images) { suited } else { images.to_vec() };
        let covers = |size: Size| size.width >= self.size.width && size.height >= self.size.height;
        let large: Vec<_> = suited.iter().copied().filter(|image| image.size.is_some_and(covers)).collect();
        let choice = if large.len() >= ENOUGH { large } else { suited };
        choice.into_iter().map(|image| image.name.as_str()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(width: u32, height: u32) -> Monitor {
        Monitor { id: "x".into(), left: 0, top: 0, size: Size { width, height }, shows: PathBuf::new() }
    }

    /// What such images are called, how many there are, and their width and height.
    type Kind<'a> = (&'a str, usize, Option<(u32, u32)>);

    /// Images called `wide 1`, `wide 2` and so on, for each kind that is given.
    fn images(kinds: &[Kind]) -> Vec<Image> {
        let of_kind = |(name, count, size): &Kind| {
            let size = size.map(|(width, height)| Size { width, height });
            (1..=*count).map(move |number| Image { name: format!("{name} {number}"), size }).collect::<Vec<_>>()
        };
        kinds.iter().flat_map(of_kind).collect()
    }

    /// The kinds of images a monitor chooses from, each with their number.
    fn choice(monitor: Monitor, kinds: &[Kind]) -> Vec<(String, usize)> {
        let images = images(kinds);
        let mut found: Vec<(String, usize)> = Vec::new();
        for name in monitor.choose_from(&images.iter().collect::<Vec<_>>()) {
            let kind = name.split(' ').next().unwrap();
            match found.last_mut().filter(|(last, _)| last == kind) {
                Some((_, count)) => *count += 1,
                None => found.push((kind.into(), 1)),
            }
        }
        found
    }

    fn found(kinds: &[(&str, usize)]) -> Vec<(String, usize)> {
        kinds.iter().map(|(name, count)| (name.to_string(), *count)).collect()
    }

    const WIDE: Option<(u32, u32)> = Some((1920, 1080));
    const TALL: Option<(u32, u32)> = Some((1080, 1920));

    #[test]
    fn images_match_the_way_the_monitor_is_turned() {
        let kinds = [("wide", 3, WIDE), ("tall", 2, TALL), ("square", 1, Some((1000, 1000)))];
        assert_eq!(choice(monitor(1920, 1080), &kinds), found(&[("wide", 3), ("square", 1)]));
        assert_eq!(choice(monitor(1080, 1920), &kinds), found(&[("tall", 2), ("square", 1)]));
        assert_eq!(choice(monitor(1000, 1000), &kinds), found(&[("wide", 3), ("tall", 2), ("square", 1)]));
    }

    #[test]
    fn a_single_suitable_image_is_enough_and_without_any_all_will_do() {
        assert_eq!(choice(monitor(1080, 1920), &[("wide", 50, WIDE), ("tall", 1, TALL)]), found(&[("tall", 1)]));
        assert_eq!(choice(monitor(1080, 1920), &[("wide", 5, WIDE)]), found(&[("wide", 5)]));
        assert_eq!(choice(monitor(1080, 1920), &[]), []);
    }

    #[test]
    fn images_that_are_large_enough_are_preferred_if_there_are_enough_of_them() {
        let large = Some((3840, 2160));
        let choice = |count| choice(monitor(3840, 2160), &[("small", 20, WIDE), ("large", count, large)]);
        assert_eq!(choice(9), found(&[("small", 20), ("large", 9)]));
        assert_eq!(choice(10), found(&[("large", 10)]));
    }

    #[test]
    fn both_width_and_height_have_to_be_large_enough() {
        let kinds = [("wide", 10, Some((3840, 1080))), ("large", 10, Some((2560, 1440)))];
        assert_eq!(choice(monitor(2560, 1440), &kinds), found(&[("large", 10)]));
        // An upright monitor that has to make do with wide images still wants enough pixels.
        let kinds = [("low", 10, WIDE), ("high", 10, Some((3840, 2160)))];
        assert_eq!(choice(monitor(1080, 1920), &kinds), found(&[("high", 10)]));
    }

    #[test]
    fn images_of_unknown_size_may_be_shown_but_decide_nothing() {
        let kinds = [("wide", 3, WIDE), ("unknown", 2, None)];
        assert_eq!(choice(monitor(1920, 1080), &kinds), found(&[("wide", 3), ("unknown", 2)]));
        assert_eq!(choice(monitor(1080, 1920), &kinds), found(&[("wide", 3), ("unknown", 2)]));
        assert_eq!(choice(monitor(1080, 1920), &[("unknown", 2, None)]), found(&[("unknown", 2)]));
    }

    #[test]
    fn a_turned_monitor_counts_as_another_one_but_not_a_moved_one() {
        let first = monitor(1920, 1080);
        assert_eq!(first.key(), Monitor { left: -1920, ..first.clone() }.key());
        assert_eq!(first.key(), monitor(2560, 1440).key());
        assert_ne!(first.key(), monitor(1080, 1920).key());
        assert_ne!(first.key(), Monitor { id: "y".into(), ..first.clone() }.key());
    }

    #[test]
    fn a_monitor_contains_the_points_within_its_edges() {
        let left = Monitor { left: -1080, top: -200, ..monitor(1080, 1920) };
        for (point, expected) in [((-1080, -200), true), ((-1, 1719), true), ((0, 0), false), ((-1, 1720), false)] {
            assert_eq!(left.contains(point), expected, "{point:?}");
        }
    }
}
