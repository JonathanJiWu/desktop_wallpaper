//! A look at the wallpapers of a repository before it is added.

use std::collections::HashSet;
use std::io::Read;

use crate::app::App;
use crate::github::{Download, Listing, MAX_LFS_POINTER, RemoteImage, looks_like_image};
use crate::hash::hash;
use crate::source::Source;
use crate::{Error, Result, text};

/// Larger images come last, because it takes long until they can be seen.
const QUICK: u64 = 3 << 20;

/// For one small picture, nobody wants to wait for more than that.
const LARGEST: u64 = 40 << 20;

pub struct Preview {
    pub source: Source,
    pub commit: String,
    /// None if it isn't complete.
    pub listing: Option<Listing>,
    /// Every different image once, from all over the repository.
    pub images: Vec<RemoteImage>,
}

impl App<'_> {
    /// Finds out what a repository has. That is a single request, however large it is.
    pub fn preview(&self, source: &Source) -> Result<Preview> {
        let (listing, is_complete) = self.github.glance(source)?;
        let mut seen = HashSet::new();
        let mut images: Vec<_> = listing.images.iter().filter(|image| seen.insert(&image.sha)).cloned().collect();
        images.sort_by_cached_key(|image| (image.size.max(QUICK), hash(0, &image.sha)));
        let commit = listing.commit.clone();
        Ok(Preview { source: source.clone(), commit, listing: is_complete.then_some(listing), images })
    }

    /// Loads an image without saving it. Gives up as soon as nobody is interested any more.
    pub fn load(
        &self,
        source: &Source,
        commit: &str,
        image: &RemoteImage,
        still: &dyn Fn() -> bool,
    ) -> Result<Vec<u8>> {
        self.load_up_to(LARGEST, source, commit, image, still)
    }

    pub(crate) fn load_up_to(
        &self,
        limit: u64,
        source: &Source,
        commit: &str,
        image: &RemoteImage,
        still: &dyn Fn() -> bool,
    ) -> Result<Vec<u8>> {
        if !still() {
            return Err(Error::Cancelled);
        }
        let too_large = || Error::new(format!("{} is too large.", image.path));
        if image.size > limit {
            return Err(too_large());
        }
        let Download { size, body } = self.github.open(source, commit, image)?;
        // Images in Git LFS tell only now how large they are.
        if size > limit {
            return Err(too_large());
        }
        let (mut content, mut part, mut body) = (Vec::new(), vec![0; 64 << 10], body.take(limit));
        loop {
            match body.read(&mut part).map_err(|error| Error::Offline(error.to_string()))? {
                // Whatever its name says. Nothing else is given to the decoders of Windows.
                0 if content.len() as u64 != size => {
                    return Err(Error::Offline("the connection broke".into()));
                }
                0 if !looks_like_image(&content) => return Err(Error::new(format!("{} isn't an image.", image.path))),
                0 => return Ok(content),
                _ if !still() => return Err(Error::Cancelled),
                count => content.extend(&part[..count]),
            }
        }
    }
}

impl Preview {
    /// How many wallpapers there are and how much there is to download.
    pub fn summary(&self, limit_mb: Option<u32>) -> String {
        let count = text::count(self.images.len(), "wallpaper");
        if self.listing.is_none() {
            return format!("more than {count}");
        }
        let pointers = self.images.iter().filter(|image| image.size <= MAX_LFS_POINTER).count();
        if pointers * 2 > self.images.len() {
            // They are kept in Git LFS, where their sizes aren't known.
            return count;
        }
        let bytes = self.images.iter().map(|image| image.size).sum();
        let size = text::size(bytes);
        match limit_mb.map(|megabytes| u64::from(megabytes) << 20).filter(|limit| bytes > *limit) {
            Some(limit) => format!("{count}, {size}, more than the limit of {}", text::size(limit)),
            None => format!("{count}, {size}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use serde_json::json;

    use super::*;
    use crate::testing::{World, image, node};

    fn source() -> Source {
        Source::parse("octo/walls").unwrap()
    }

    fn preview(world: &World) -> Preview {
        world.app().preview(&source()).unwrap()
    }

    fn of_sizes(sizes: &[u64]) -> Preview {
        let to_image = |(number, size): (usize, &u64)| RemoteImage {
            path: format!("{number}.png"),
            sha: number.to_string(),
            size: *size,
        };
        let images: Vec<_> = sizes.iter().enumerate().map(to_image).collect();
        let listing = Listing { commit: "c0ffee".into(), images: images.clone() };
        Preview { source: source(), commit: "c0ffee".into(), listing: Some(listing), images }
    }

    #[test]
    fn shows_every_image_once_without_saving_anything() {
        let world = World::new();
        let (first, second) = (image(1, 2000), image(2, 5000));
        world
            .http
            .repo("octo/walls", &[("a.png", &first), ("b/copy.png", &first), ("b/c.png", &second), ("d.txt", b"x")]);
        let preview = preview(&world);
        let mut paths: Vec<_> = preview.images.iter().map(|image| image.path.as_str()).collect();
        paths.sort_unstable();
        assert_eq!(paths, ["a.png", "b/c.png"]);
        assert_eq!(preview.summary(Some(2048)), "2 wallpapers, 7 KB");
        for (image, content) in
            preview.images.iter().map(|image| (image, if image.path == "a.png" { &first } else { &second }))
        {
            assert_eq!(world.app().load(&source(), &preview.commit, image, &|| true).unwrap(), *content);
        }
        assert_eq!(world.dir.files(), [].into());
        assert_eq!(world.http.requests_containing("git/trees"), 1);
        assert_eq!(world.http.requests_containing("raw/"), 2);
    }

    /// GitHub cuts off listings that are very long. To see all of it takes a request for every
    /// folder, of which there are only so many an hour.
    #[test]
    fn a_very_large_repository_takes_no_more_requests_than_others() {
        let world = World::new();
        let listing = |count: usize| {
            let nodes: Vec<_> = (0..count).map(|n| node(&format!("a/{n}.png"), &format!("sha{n}"), 5000)).collect();
            json!({ "sha": "c0ffee", "tree": nodes, "truncated": true }).to_string()
        };
        let address = "api/repos/octo/walls/git/trees/HEAD?recursive=1";
        world.http.reply(address, 200, &[], listing(3));
        let first = preview(&world);
        assert_eq!((first.images.len(), first.summary(None).as_str()), (3, "more than 3 wallpapers"));
        assert!(first.listing.is_none(), "adding it takes the whole listing");
        assert_eq!(world.http.requests.lock().unwrap().len(), 1);

        world.http.forget();
        world.http.reply(address, 200, &[], listing(0));
        let error = world.app().preview(&source()).err().unwrap().to_string();
        assert!(error.contains("too large"), "{error}");
    }

    #[test]
    fn large_images_come_last_and_the_others_in_no_particular_order() {
        let world = World::new();
        let large = [image(1, 5 << 20), image(2, 4 << 20)];
        let small: Vec<_> = (10..40).map(|number| (format!("{number}.png"), image(number, 2000))).collect();
        let mut files: Vec<_> = small.iter().map(|(path, content)| (path.as_str(), content.as_slice())).collect();
        files.splice(..0, [("1.png", large[0].as_slice()), ("2.png", &large[1])]);
        world.http.repo("octo/walls", &files);
        let paths: Vec<_> = preview(&world).images.into_iter().map(|image| image.path).collect();
        assert_eq!(paths[30..], ["2.png", "1.png"]);
        assert!(!paths[..30].is_sorted(), "a sample from everywhere: {paths:?}");
    }

    #[test]
    fn the_summary_says_what_to_expect() {
        let summary = |sizes: &[u64], limit| of_sizes(sizes).summary(limit);
        assert_eq!(summary(&[3 << 20], Some(2)), "1 wallpaper, 3 MB, more than the limit of 2 MB");
        assert_eq!(summary(&[3 << 20; 1500], Some(2048)), "1,500 wallpapers, 4.4 GB, more than the limit of 2 GB");
        assert_eq!(summary(&[3 << 20; 1500], None), "1,500 wallpapers, 4.4 GB");
        assert_eq!(summary(&[130, 131], Some(2)), "2 wallpapers", "in Git LFS, only pointers have a size");
        assert_eq!(summary(&[130, 3 << 20, 3 << 20], Some(2)), "3 wallpapers, 6 MB, more than the limit of 2 MB");
    }

    #[test]
    fn loading_ends_when_nobody_is_interested_any_more() {
        let world = World::new();
        world.http.repo("octo/walls", &[("a.png", &image(1, 1 << 20))]);
        let (preview, asked) = (preview(&world), Cell::new(0));
        let load = |times| {
            asked.set(0);
            let still = || asked.replace(asked.get() + 1) < times;
            world.app().load(&source(), "c0ffee", &preview.images[0], &still)
        };
        assert_eq!(load(3), Err(Error::Cancelled));
        assert_eq!(asked.get(), 4, "not only after everything has arrived");
        world.http.requests.lock().unwrap().clear();
        assert_eq!(load(0), Err(Error::Cancelled));
        assert_eq!(world.http.requests.lock().unwrap().len(), 0);
        assert_eq!(load(1000).unwrap().len(), 1 << 20);
    }

    #[test]
    fn only_images_are_handed_on() {
        let world = World::new();
        world.http.repo("octo/walls", &[("a.png", b"MZ is how programs begin, whatever they are called")]);
        let image = &preview(&world).images[0];
        let error = world.app().load(&source(), "c0ffee", image, &|| true).unwrap_err().to_string();
        assert!(error.contains("isn't an image"), "{error}");
    }

    #[test]
    fn enormous_images_are_not_loaded() {
        let world = World::new();
        let huge = of_sizes(&[41 << 20]);
        assert!(
            world.app().load(&source(), "c0ffee", &huge.images[0], &|| true).unwrap_err().to_string().contains("large")
        );
        assert_eq!(world.http.requests.lock().unwrap().len(), 0);
        let pointer = "version https://git-lfs.github.com/spec/v1\noid sha256:ab\nsize 50000000\n";
        world.http.reply("raw/octo/walls/c0ffee/0.png", 200, &[], pointer);
        world.http.reply("media/octo/walls/c0ffee/0.png", 200, &[], image(1, 2000));
        let in_lfs = of_sizes(&[pointer.len() as u64]);
        assert!(
            world
                .app()
                .load(&source(), "c0ffee", &in_lfs.images[0], &|| true)
                .unwrap_err()
                .to_string()
                .contains("large")
        );
    }
}
