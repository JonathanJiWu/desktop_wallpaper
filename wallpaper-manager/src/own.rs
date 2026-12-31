//! The user's own wallpapers. They are picked one by one in other repositories and go to this PC, to
//! a repository of the user's own, or to both.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use crate::app::{App, OnEvent, new_dir};
use crate::github::{MAX_LFS_POINTER, RemoteImage};
use crate::hash::git_id;
use crate::source::Source;
use crate::store::{Collection, Destination, MY_WALLPAPERS, Settings};
use crate::sync::{self, Arrival, Event};
use crate::{Error, Result, text, url};

/// Wallpapers that someone has picked in a repository, and where they should go.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub source: Source,
    pub commit: String,
    pub images: Vec<RemoteImage>,
    pub to: Destination,
}

/// Finds the content of an image if it has been loaded already, for example to show it.
pub type Known<'a> = &'a dyn Fn(&RemoteImage) -> Option<Arc<Vec<u8>>>;

/// What came of it.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Added {
    /// The places, and how many wallpapers are new there.
    pub places: Vec<(String, usize)>,
    /// The ids of those that have arrived, whether they are new there or not.
    pub arrived: Vec<String>,
    pub failed: usize,
    /// The first thing that went wrong, or that someone has stopped it.
    pub error: Option<Error>,
}

/// So much and so many are delivered at a time. That is what may have to be sent again if something goes
/// wrong.
const BATCH: (usize, usize) = (100 << 20, 200);

/// GitHub wants a break after about 80 new files in a minute. If it is longer than so many minutes, the
/// limit for the hour is used up, and nobody wants to wait for that.
const LONGEST_BREAK: u64 = 5;

impl App<'_> {
    /// Adds single wallpapers of a repository to the user's own. Fails only if nothing has been
    /// added.
    pub fn add_choice(&self, choice: &Choice, known: Known, on_event: OnEvent, cancel: &AtomicBool) -> Result<Added> {
        let mut added = Added::default();
        match self.deliver(choice, known, &mut added, on_event, cancel) {
            Err(error) if added.places.is_empty() => return Err(error),
            Err(error) => _ = added.error.get_or_insert(error),
            Ok(()) => {}
        }
        Ok(added)
    }

    fn deliver(
        &self,
        choice: &Choice,
        known: Known,
        added: &mut Added,
        on_event: OnEvent,
        cancel: &AtomicBool,
    ) -> Result<()> {
        let Choice { source, commit, images, to } = choice;
        let repository = match self.store.load()?.0.repository {
            _ if !to.is_in_repository() => None,
            None => return Err(Error::new("You haven't connected a repository of your own yet.")),
            repository => repository,
        };
        let go_on = || if cancel.load(Ordering::Relaxed) { Err(Error::Cancelled) } else { Ok(()) };
        let wait = |minutes: u64| {
            if minutes > LONGEST_BREAK {
                return Err(Error::RateLimited { minutes: Some(minutes) });
            }
            on_event(Event::Break { minutes });
            for _ in 0..minutes * 60 * 4 {
                go_on()?;
                thread::sleep(self.github.retry_delay / 4);
            }
            Ok(())
        };
        // Before anything is downloaded, because the key may no longer be good.
        let mut upload = repository.as_ref().map(|repository| self.github.upload(repository, &wait)).transpose()?;

        let (count, bytes) = (images.len(), images.iter().map(|image| image.size).sum());
        on_event(Event::Found { total: count, to_download: count, bytes });
        let (mut batch, mut uploaded, mut loaded) = (Vec::new(), Vec::new(), Vec::new());
        let (mut size, mut done_bytes) = (0, 0);
        for (number, image) in (1..).zip(images) {
            go_on()?;
            match self.fetch(source, commit, image, known, cancel) {
                Ok(content) => {
                    loaded.push(image.sha.clone());
                    done_bytes += content.len() as u64;
                    size += content.len();
                    let mut name = image.path.rsplit('/').next().unwrap_or_default().to_string();
                    if let Some(upload) = &mut upload {
                        let (path, is_new) = upload.add(&name, &content, &message(source, commit, &[image]))?;
                        if is_new {
                            uploaded.push(image);
                        }
                        name = path;
                    }
                    if to.is_on_pc() {
                        batch.push(Arrival { name, content });
                    }
                }
                Err(error @ Error::Other(_)) => {
                    added.failed += 1;
                    added.error.get_or_insert(error);
                }
                Err(error) => return Err(error),
            }
            on_event(Event::Progress { done: number, to_download: count, bytes: done_bytes });

            if number == count || size > BATCH.0 || loaded.len() >= BATCH.1 {
                go_on()?;
                if let (Some(upload), Some(repository)) = (&mut upload, &repository) {
                    upload.commit(&message(source, commit, &uploaded))?;
                    added.note(format!("{} on GitHub", repository.name()), uploaded.len());
                    uploaded.clear();
                }
                if !batch.is_empty() {
                    let (place, new) = self.receive(repository.as_ref(), std::mem::take(&mut batch))?;
                    added.note(place, new);
                }
                added.arrived.append(&mut loaded);
                size = 0;
            }
        }
        Ok(())
    }

    /// Loads an image unless it is known, and makes sure that it is the one that GitHub has listed.
    fn fetch(
        &self,
        source: &Source,
        commit: &str,
        image: &RemoteImage,
        known: Known,
        cancel: &AtomicBool,
    ) -> Result<Arc<Vec<u8>>> {
        // The id of an image in Git LFS is that of its pointer.
        let is_right = |content: &[u8]| image.size <= MAX_LFS_POINTER || git_id(content) == image.sha;
        if let Some(content) = known(image).filter(|content| is_right(content)) {
            return Ok(content);
        }
        let still = || !cancel.load(Ordering::Relaxed);
        for attempt in 1.. {
            match self.load_up_to(u64::MAX, source, commit, image, &still) {
                Err(Error::Offline(_)) if attempt < 3 && still() => thread::sleep(self.github.retry_delay * attempt),
                Ok(content) if !is_right(&content) => {
                    let problem = "the download was incomplete or altered on the way.";
                    return Err(Error::new(format!("{}: {problem}", image.path)));
                }
                result => return result.map(Arc::new),
            }
        }
        unreachable!("the last attempt returns")
    }

    /// Puts files into the collection of the user's repository, where a refresh will expect them,
    /// or else among the wallpapers that are only on this PC. Returns what to call that place, and
    /// how many are new there.
    fn receive(&self, repository: Option<&Source>, mut files: Vec<Arrival>) -> Result<(String, usize)> {
        let settings = self.store.load()?.0;
        let place = repository.and_then(|repository| collection_of(&settings, repository));
        let (collection, name) = match place {
            Some((collection, source)) => {
                for file in &mut files {
                    file.name = file.name[source.folder.len()..].trim_start_matches('/').into();
                }
                (collection.clone(), "this PC".into())
            }
            None => {
                for file in &mut files {
                    file.name = file.name.rsplit('/').next().unwrap_or_default().into();
                }
                (self.my_wallpapers()?, MY_WALLPAPERS.into())
            }
        };
        let count = sync::put(&self.folder(&settings).join(&collection.dir), &files)?;
        if collection.source.is_some() {
            // GitHub has them, too, which the next refresh would find out anyway.
            self.change_collection(&collection, |collection| collection.total += count)?;
        }
        if settings.slideshow && self.has_gaps() {
            self.fill_gaps();
        }
        self.measure();
        self.system.announce();
        Ok((name, count))
    }

    /// The collection of the wallpapers that are only on this PC. Creates it if necessary.
    fn my_wallpapers(&self) -> Result<Collection> {
        self.store.update(|settings, _| {
            if let Some(found) = settings.collections.iter().find(|collection| collection.source.is_none()) {
                return Ok(found.clone());
            }
            let dir = new_dir(MY_WALLPAPERS, &settings.collections);
            let collection = Collection { source: None, dir, enabled: true, total: 0 };
            settings.collections.insert(0, collection.clone());
            Ok(collection)
        })
    }

    /// If the user's own repository has just become a collection, some of its wallpapers may still
    /// be among those that are only on this PC.
    pub(crate) fn leave_no_doubles(&self, collection: &Collection, source: &Source) {
        let settings = self.settings();
        let mine = settings.collections.iter().find(|collection| collection.source.is_none());
        let is_own = settings.repository.as_ref().is_some_and(|repository| source.covers(repository));
        if let (Some(mine), true) = (mine, is_own) {
            let ids_of = |collection: &Collection| sync::ids(&self.folder(&settings).join(&collection.dir));
            let doubles: HashSet<_> = ids_of(mine).intersection(&ids_of(collection)).cloned().collect();
            if !doubles.is_empty() {
                // If that fails, they are only shown more often than others.
                let _ = sync::discard(&self.folder(&settings).join(&mine.dir), &doubles);
            }
        }
    }

    /// The ids of the contents that the user's own collections on this PC have.
    pub fn own_ids(&self) -> HashSet<String> {
        let settings = self.settings();
        let mine = settings.collections.iter().filter(|collection| collection.source.is_none());
        let repository = settings.repository.as_ref().and_then(|repository| collection_of(&settings, repository));
        mine.chain(repository.map(|(collection, _)| collection))
            .flat_map(|collection| sync::ids(&self.folder(&settings).join(&collection.dir)))
            .collect()
    }

    /// Makes a repository the user's own, after finding out whether anything can be added to it. If
    /// the link names no folder, the one with its wallpapers is found. Nothing changes if that fails, or
    /// if nobody is interested any more by then.
    pub fn connect(&self, link: &str, key: Option<&str>, still: &dyn Fn() -> bool) -> Result<Source> {
        let mut source = Source::parse(link)?;
        let key = key.map(clean_key).transpose()?;
        let folder = {
            // Someone is looking at the dialog and wants an answer.
            let never = |minutes| Err(Error::RateLimited { minutes: Some(minutes) });
            let upload = match key {
                Some(key) => self.github.upload_with(key.into(), &source, &never)?,
                None => self.github.upload(&source, &never)?,
            };
            upload.check()?;
            if source.folder.is_empty() { upload.main_folder() } else { source.folder.clone() }
        };
        source.folder = folder;
        if !still() {
            return Err(Error::Cancelled);
        }
        if let Some(key) = key {
            self.system.set_key(Some(key))?;
            self.github.set_key(Some(key.into()));
        }
        self.change_settings(|settings| settings.repository = Some(source.clone()))?;
        Ok(source)
    }

    /// Forgets the user's repository and its key. All wallpapers stay where they are.
    pub fn disconnect(&self) -> Result<()> {
        self.system.set_key(None)?;
        self.github.set_key(None);
        self.change_settings(|settings| settings.repository = None)
    }

    /// Uses the key that Windows keeps, if there is one.
    pub fn sign_in(&self) {
        self.github.set_key(self.system.key());
    }

    pub fn set_destination(&self, to: Destination) -> Result<()> {
        self.change_settings(|settings| settings.add_to = to)
    }
}

impl Added {
    fn note(&mut self, place: String, count: usize) {
        match self.places.iter_mut().find(|(known, _)| *known == place) {
            Some((_, sum)) => *sum += count,
            None => self.places.push((place, count)),
        }
    }

    /// Says it in a sentence or two.
    pub fn text(&self) -> String {
        let new: Vec<_> = self.places.iter().filter(|(_, count)| *count > 0).collect();
        let most = new.iter().map(|(_, count)| *count).max().unwrap_or(0);
        let mut sentences = Vec::new();
        if let Some(((first, count), others)) = new.split_first() {
            let mut sentence = format!("Added {} to {first}", text::count(*count, "wallpaper"));
            for (place, other) in others {
                let number = if other == count { String::new() } else { format!("{} ", text::grouped(*other as u64)) };
                sentence = format!("{sentence} and {number}to {place}");
            }
            sentences.push(sentence + ".");
        }
        match (self.arrived.len().saturating_sub(most), most) {
            (0, _) => {}
            (1, 0) => sentences.push("You have this wallpaper already.".into()),
            (_, 0) => sentences.push("You have these wallpapers already.".into()),
            (known, _) => sentences.push(format!("You had {} already.", text::grouped(known as u64))),
        }
        match &self.error {
            // That was no accident.
            Some(Error::Cancelled) => sentences.push("Stopped.".into()),
            Some(error) if self.failed > 0 => {
                sentences.push(format!("{} failed: {error}", text::grouped(self.failed as u64)));
            }
            Some(error) => sentences.push(format!("Then something went wrong: {error}")),
            None => {}
        }
        sentences.join(" ")
    }
}

/// The key without what may be around it when it is pasted, or piped by PowerShell, which puts an
/// invisible character in front.
fn clean_key(key: &str) -> Result<&str> {
    let key = key.trim_matches(|letter: char| letter.is_whitespace() || letter == '\u{feff}');
    if key.is_empty() || !key.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(Error::new("That isn't a key from GitHub. It has only letters, digits and underscores."));
    }
    Ok(key)
}

/// The collection on this PC that has what is in a repository, if there is one.
fn collection_of<'s>(settings: &'s Settings, repository: &Source) -> Option<(&'s Collection, &'s Source)> {
    let with_source = settings.collections.iter().filter_map(|other| Some((other, other.source.as_ref()?)));
    with_source.into_iter().find(|(_, source)| source.covers(repository))
}

/// What the history of the user's repository says about it.
fn message(source: &Source, commit: &str, images: &[&RemoteImage]) -> String {
    let title = match images {
        [image] => format!("Add {}", image.path.rsplit('/').next().unwrap_or_default()),
        images => format!("Add {} wallpapers", images.len()),
    };
    let links = images.iter().map(|image| {
        format!("https://github.com/{}/{}/blob/{commit}/{}", source.owner, source.repo, url::encode_path(&image.path))
    });
    format!("{title}\n\nFrom {}:\n\n{}\n", source.name(), links.collect::<Vec<_>>().join("\n"))
}

/// GitHub's page for a new key, filled in as far as that is possible. What remains is to choose the
/// repository.
pub fn key_page(link: &str) -> String {
    let purpose = "Lets Wallpaper Manager add wallpapers to my repository";
    let owner = Source::parse(link).map(|source| format!("&target_name={}", source.owner)).unwrap_or_default();
    format!(
        "https://github.com/settings/personal-access-tokens/new?name={}&description={}{owner}\
         &expires_in=366&contents=write",
        url::encode("Wallpaper Manager"),
        url::encode(purpose),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{KEY, OwnRepo, World, image, sha};

    /// A world in which someone has a repository of their own on GitHub.
    fn world(own_files: &[(&str, &[u8])]) -> World {
        let world = World::new();
        *world.http.own.lock().unwrap() = Some(OwnRepo::new("me/walls", own_files));
        world.publish("octo/art", 10);
        world
    }

    fn connected(own_files: &[(&str, &[u8])]) -> World {
        let world = world(own_files);
        connect(&world.app(), "me/walls", Some(KEY)).unwrap();
        world
    }

    fn connect(app: &App, link: &str, key: Option<&str>) -> Result<Source> {
        app.connect(link, key, &|| true)
    }

    /// The images with these numbers in octo/art.
    fn choice(world: &World, numbers: &[usize], to: Destination) -> Choice {
        let source = Source::parse("octo/art").unwrap();
        let listing = world.app().github.list_images(&source).unwrap();
        let images = numbers.iter().map(|number| listing.images[*number].clone()).collect();
        Choice { source, commit: listing.commit, images, to }
    }

    fn pick(world: &World, numbers: &[usize], to: Destination) -> Added {
        add(world, &choice(world, numbers, to), &|_| None).unwrap()
    }

    fn add(world: &World, choice: &Choice, known: Known) -> Result<Added> {
        world.app().add_choice(choice, known, &|_| {}, &AtomicBool::new(false))
    }

    fn on_github(world: &World) -> Vec<String> {
        world.http.own.lock().unwrap().as_ref().unwrap().files()
    }

    /// The collections with their images.
    fn on_pc(world: &World) -> Vec<(String, Vec<String>)> {
        let app = world.app();
        let settings = app.settings();
        let images = |collection| app.images(&settings, collection).into_iter().map(|image| image.path).collect();
        settings.collections.iter().map(|collection| (collection.name(), images(collection))).collect()
    }

    fn pc(name: &str, images: &[&str]) -> (String, Vec<String>) {
        (name.into(), images.iter().map(|image| image.to_string()).collect())
    }

    #[test]
    fn without_a_repository_picked_wallpapers_go_to_this_pc() {
        let world = world(&[]);
        let added = pick(&world, &[1, 3], Destination::Pc);
        assert_eq!(added.text(), "Added 2 wallpapers to My wallpapers.");
        assert_eq!(on_pc(&world), [pc("My wallpapers", &["octo-art-1.png", "octo-art-3.png"])]);
        assert_eq!(world.app().own_ids(), HashSet::from([1, 3].map(|n| sha(&image(8000 + n, 2000)))));
        assert_eq!(on_github(&world), Vec::<String>::new());

        assert_eq!(pick(&world, &[3], Destination::Pc).text(), "You have this wallpaper already.");
        let added = pick(&world, &[1, 3, 5], Destination::Pc);
        assert_eq!(added.text(), "Added 1 wallpaper to My wallpapers. You had 2 already.");
        assert!(world.system.announcements.load(Ordering::Relaxed) > 0);
    }

    #[test]
    fn picked_wallpapers_take_part_in_the_slideshow_at_once() {
        let world = world(&[]);
        world.app().start().unwrap();
        pick(&world, &[2], Destination::Pc);
        assert_eq!(world.current(), ["My wallpapers/octo-art-2.png"]);
        let collection = world.app().find("my").unwrap();
        world.app().refresh(&collection, &|_| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!(on_pc(&world), [pc("My wallpapers", &["octo-art-2.png"])], "a refresh changes nothing");
        world.app().remove(&collection).unwrap();
        assert_eq!(on_pc(&world), []);
    }

    #[test]
    fn to_both_means_to_github_and_to_this_pc() {
        let world = connected(&[("best/old.png", &image(1, 900))]);
        let added = pick(&world, &[1, 2], Destination::Both);
        assert_eq!(added.text(), "Added 2 wallpapers to me/walls/best on GitHub and to My wallpapers.");
        assert_eq!(on_github(&world), ["best/octo-art-1.png", "best/octo-art-2.png", "best/old.png"]);
        assert_eq!(on_pc(&world), [pc("My wallpapers", &["octo-art-1.png", "octo-art-2.png"])]);
        let messages = world.http.own.lock().unwrap().as_ref().unwrap().messages.clone();
        assert_eq!(messages.len(), 2, "one for both of them: {messages:?}");
        assert!(messages[1].starts_with("Add 2 wallpapers\n\nFrom octo/art:\n\n"), "{messages:?}");
        assert!(messages[1].contains("https://github.com/octo/art/blob/c0ffee/octo-art-2.png\n"), "{messages:?}");
    }

    #[test]
    fn if_the_own_repository_is_a_collection_the_files_go_there() {
        let world = connected(&[("best/old.png", &image(1, 900)), ("else/x.txt", b"x")]);
        world.app().add("me/walls", None, &|_| {}, &AtomicBool::new(false)).unwrap();
        let added = pick(&world, &[4], Destination::Both);
        assert_eq!(added.text(), "Added 1 wallpaper to me/walls/best on GitHub and to this PC.");
        let expected = [pc("me/walls", &["best/octo-art-4.png", "best/old.png"])];
        assert_eq!(on_pc(&world), expected);
        assert_eq!(world.app().settings().collections[0].total, 2);
        assert!(world.app().own_ids().contains(&sha(&image(8004, 2000))));

        // A refresh finds everything in its place.
        world.http.requests.lock().unwrap().clear();
        let collection = world.app().find("me/walls").unwrap();
        let report = world.app().refresh(&collection, &|_| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!(report, sync::Report { total: 2, ..sync::Report::default() });
        assert_eq!((on_pc(&world).as_slice(), world.http.requests_containing("raw/")), (expected.as_slice(), 0));
    }

    #[test]
    fn to_the_repository_only_leaves_this_pc_alone() {
        let world = connected(&[("old.png", &image(1, 900))]);
        let added = pick(&world, &[7], Destination::Repository);
        assert_eq!(added.text(), "Added 1 wallpaper to me/walls on GitHub.");
        assert_eq!((on_github(&world), on_pc(&world)), (vec!["octo-art-7.png".into(), "old.png".into()], vec![]));
    }

    #[test]
    fn to_this_pc_only_stays_apart_from_the_own_repository() {
        let world = connected(&[("old.png", &image(1, 900))]);
        world.app().add("me/walls", None, &|_| {}, &AtomicBool::new(false)).unwrap();
        pick(&world, &[7], Destination::Pc);
        assert_eq!(on_pc(&world), [pc("My wallpapers", &["octo-art-7.png"]), pc("me/walls", &["old.png"])]);
        assert_eq!(on_github(&world), ["old.png"]);
    }

    #[test]
    fn there_are_no_doubles_when_the_own_repository_becomes_a_collection() {
        let world = connected(&[("old.png", &image(1, 900))]);
        pick(&world, &[1, 2], Destination::Both);
        pick(&world, &[3], Destination::Pc);
        world.app().add("me/walls", None, &|_| {}, &AtomicBool::new(false)).unwrap();
        let own = pc("me/walls", &["octo-art-1.png", "octo-art-2.png", "old.png"]);
        assert_eq!(on_pc(&world), [pc("My wallpapers", &["octo-art-3.png"]), own]);
    }

    #[test]
    fn if_the_key_is_no_longer_good_nothing_is_added_anywhere() {
        let world = connected(&[("old.png", &image(1, 900))]);
        *world.system.key.lock().unwrap() = Some("expired".into());
        let choice = choice(&world, &[1], Destination::Both);
        let error = add(&world, &choice, &|_| None).unwrap_err().to_string();
        assert!(error.contains("The key doesn't allow"), "{error}");
        assert_eq!((on_pc(&world), on_github(&world)), (vec![], vec!["old.png".into()]));
        world.app().disconnect().unwrap();
        let error = add(&world, &choice, &|_| None).unwrap_err().to_string();
        assert!(error.contains("haven't connected"), "{error}");
        assert_eq!(*world.system.key.lock().unwrap(), None);
    }

    #[test]
    fn one_that_fails_does_not_keep_the_others() {
        let world = connected(&[("old.png", &image(1, 900))]);
        let mut choice = choice(&world, &[1, 2, 3], Destination::Both);
        world.http.refuse_once("raw/octo/art/c0ffee/octo-art-2.png");
        choice.images[2].sha = "of something else".into();
        let progress = std::sync::Mutex::new(Vec::new());
        let note = |event| progress.lock().unwrap().push(event);
        let added = world.app().add_choice(&choice, &|_| None, &note, &AtomicBool::new(false)).unwrap();
        let text = added.text();
        assert!(text.starts_with("Added 1 wallpaper to me/walls on GitHub and to My wallpapers. 2 failed: "), "{text}");
        assert_eq!(on_github(&world), ["octo-art-1.png", "old.png"]);
        let progress = progress.into_inner().unwrap();
        assert_eq!(progress[0], Event::Found { total: 3, to_download: 3, bytes: 6000 });
        assert!(matches!(progress[3], Event::Progress { done: 3, to_download: 3, bytes: 2000 }), "{progress:?}");
    }

    #[test]
    fn a_connection_that_breaks_gets_another_chance() {
        let world = world(&[]);
        world.http.break_once("raw/octo/art/c0ffee/octo-art-1.png", b"\x89PNG");
        assert_eq!(pick(&world, &[1], Destination::Pc).arrived.len(), 1);
    }

    #[test]
    fn stopping_leaves_everything_as_it_was() {
        let world = connected(&[("old.png", &image(1, 900))]);
        let (choice, cancel) = (choice(&world, &[1, 2, 3], Destination::Both), AtomicBool::new(false));
        let stop = |event| {
            if matches!(event, Event::Progress { done: 2, .. }) {
                cancel.store(true, Ordering::Relaxed);
            }
        };
        for known in [None, Some(())] {
            cancel.store(false, Ordering::Relaxed);
            let known = |wanted: &RemoteImage| {
                let number = choice.images.iter().position(|image| image == wanted).unwrap() + 1;
                known.map(|()| Arc::new(image(8000 + number, 2000)))
            };
            world.http.requests.lock().unwrap().clear();
            assert_eq!(world.app().add_choice(&choice, &known, &stop, &cancel), Err(Error::Cancelled));
            assert_eq!((on_pc(&world), on_github(&world)), (vec![], vec!["old.png".into()]));
            assert_eq!(world.http.requests_containing("/git/blobs"), 2, "nothing is sent after that");
        }
    }

    #[test]
    fn stopping_at_the_last_moment_is_still_possible() {
        let world = connected(&[("old.png", &image(1, 900))]);
        let cancel = AtomicBool::new(false);
        let stop = |event| cancel.store(matches!(event, Event::Progress { done: 2, .. }), Ordering::Relaxed);
        let choice = choice(&world, &[1, 2], Destination::Both);
        assert_eq!(world.app().add_choice(&choice, &|_| None, &stop, &cancel), Err(Error::Cancelled));
        assert_eq!((on_pc(&world), on_github(&world)), (vec![], vec!["old.png".into()]));
    }

    #[test]
    fn what_is_known_is_not_loaded_again() {
        let world = world(&[]);
        let choice = choice(&world, &[1, 2], Destination::Pc);
        // One is there, of the other only the beginning.
        let known = |wanted: &RemoteImage| {
            let content = image(8001, 2000);
            Some(Arc::new(if *wanted == choice.images[0] { content } else { content[..100].to_vec() }))
        };
        assert_eq!(add(&world, &choice, &known).unwrap().text(), "Added 2 wallpapers to My wallpapers.");
        assert_eq!(world.http.requests_containing("raw/"), 1);
        assert_eq!(world.app().own_ids(), HashSet::from([1, 2].map(|n| sha(&image(8000 + n, 2000)))));
    }

    #[test]
    fn it_goes_on_after_the_break_that_github_wants() {
        let world = connected(&[("old.png", &image(1, 900))]);
        let choice = choice(&world, &[1, 2, 3], Destination::Both);
        let (cancel, events) = (AtomicBool::new(false), std::sync::Mutex::new(Vec::new()));
        let note = |event| events.lock().unwrap().push(event);
        let limit = |seconds: &str| {
            world.http.reply_once("POST api/repos/me/walls/git/blobs", 403, &[("Retry-After", seconds)], "");
        };
        limit("60");
        let added = world.app().add_choice(&choice, &|_| None, &note, &cancel).unwrap();
        assert_eq!((added.places.len(), added.arrived.len(), added.error), (2, 3, None));
        assert_eq!(on_github(&world).len(), 4);
        assert!(events.lock().unwrap().contains(&Event::Break { minutes: 1 }));
    }

    #[test]
    fn nobody_waits_for_an_hour_or_against_their_will() {
        let world = connected(&[("old.png", &image(1, 900))]);
        let (choice, cancel) = (choice(&world, &[1, 2], Destination::Both), AtomicBool::new(false));
        let blobs = "POST api/repos/me/walls/git/blobs";
        let stop = |event| cancel.store(matches!(event, Event::Break { .. }), Ordering::Relaxed);
        for (seconds, expected) in [("3000", Error::RateLimited { minutes: Some(50) }), ("60", Error::Cancelled)] {
            world.http.reply_once(blobs, 403, &[("Retry-After", seconds)], "");
            assert_eq!(world.app().add_choice(&choice, &|_| None, &stop, &cancel), Err(expected));
            assert_eq!((on_pc(&world), on_github(&world)), (vec![], vec!["old.png".into()]));
        }
    }

    #[test]
    fn many_wallpapers_arrive_in_several_parts() {
        let world = connected(&[("old.png", &image(1, 900))]);
        world.http.forget();
        world.publish("octo/art", 450);
        for (to, commits) in [(Destination::Repository, 1 + 3), (Destination::Both, 1 + 3)] {
            let numbers: Vec<_> = (0..450).collect();
            let added = pick(&world, &numbers, to);
            assert_eq!((added.arrived.len(), added.error), (450, None));
            assert_eq!(world.http.own.lock().unwrap().as_ref().unwrap().messages.len(), commits, "{to:?}");
        }
        assert_eq!((on_github(&world).len(), on_pc(&world)[0].1.len()), (451, 450));
    }

    #[test]
    fn a_new_repository_can_be_empty() {
        let world = connected(&[]);
        let added = pick(&world, &[1, 2, 3], Destination::Both);
        assert_eq!(added.text(), "Added 3 wallpapers to me/walls on GitHub and to My wallpapers.");
        assert_eq!(on_github(&world), ["octo-art-1.png", "octo-art-2.png", "octo-art-3.png"]);
    }

    #[test]
    fn connecting_finds_the_folder_and_keeps_the_key_with_windows() {
        let old = image(1, 900);
        let world = world(&[("wallpapers/a.png", &old), ("README.md", b"Hi")]);
        let app = world.app();
        let source = connect(&app, " https://github.com/me/walls ", Some("\u{feff} good-key\r\n")).unwrap();
        assert_eq!(source.name(), "me/walls/wallpapers");
        assert_eq!((app.settings().repository, app.github.key().as_deref()), (Some(source), Some(KEY)));
        assert_eq!(world.system.key.lock().unwrap().as_deref(), Some(KEY));
        // Another folder, with the key that is known by now.
        assert_eq!(connect(&world.app(), "me/walls/new", None).unwrap().name(), "me/walls/new");
    }

    #[test]
    fn a_failed_attempt_to_connect_changes_nothing() {
        let world = connected(&[("a.png", &image(1, 900))]);
        let before = world.app().settings();
        for (link, key, hint) in [
            ("me/walls", Some("wrong"), "The key doesn't allow"),
            ("me/walls", Some("two words"), "isn't a key"),
            ("me/walls", Some("schlüssel"), "isn't a key"),
            ("me/walls", Some("\u{feff}\r\n"), "isn't a key"),
            ("me/unknown", None, "wasn't found on GitHub"),
            ("my walls", None, "isn't a GitHub repository"),
        ] {
            let app = world.app();
            let error = connect(&app, link, key).unwrap_err().to_string();
            assert!(error.contains(hint), "{link}: {error}");
            assert_eq!((app.settings(), app.github.key().as_deref()), (before.clone(), Some(KEY)));
        }
        assert_eq!(world.system.key.lock().unwrap().as_deref(), Some(KEY));
    }

    #[test]
    fn someone_may_change_their_mind_while_github_is_asked() {
        let world = connected(&[("a.png", &image(1, 900))]);
        *world.system.key.lock().unwrap() = Some("old key".into());
        let (app, before) = (world.app(), world.app().settings());
        assert_eq!(app.connect("me/walls/new", Some(KEY), &|| false), Err(Error::Cancelled));
        assert_eq!((app.settings(), app.github.key().as_deref()), (before, Some("old key")));
        assert_eq!(world.system.key.lock().unwrap().as_deref(), Some("old key"));
    }

    #[test]
    fn what_has_arrived_before_someone_stops_it_stays() {
        let world = connected(&[("old.png", &image(1, 900))]);
        world.http.forget();
        world.publish("octo/art", 450);
        let numbers: Vec<_> = (0..450).collect();
        let (choice, cancel) = (choice(&world, &numbers, Destination::Both), AtomicBool::new(false));
        let stop = |event| {
            if matches!(event, Event::Progress { done: 210, .. }) {
                cancel.store(true, Ordering::Relaxed);
            }
        };
        let added = world.app().add_choice(&choice, &|_| None, &stop, &cancel).unwrap();
        assert_eq!(added.text(), "Added 200 wallpapers to me/walls on GitHub and to My wallpapers. Stopped.");
        let first: Vec<_> = choice.images[..200].iter().map(|image| image.sha.clone()).collect();
        assert_eq!((added.arrived, added.error), (first, Some(Error::Cancelled)));
        assert_eq!((on_github(&world).len(), on_pc(&world)[0].1.len()), (201, 200));
    }

    #[test]
    fn the_page_for_a_new_key_is_filled_in() {
        assert_eq!(
            key_page("me/walls"),
            "https://github.com/settings/personal-access-tokens/new?name=Wallpaper%20Manager\
             &description=Lets%20Wallpaper%20Manager%20add%20wallpapers%20to%20my%20repository\
             &target_name=me&expires_in=366&contents=write"
        );
        assert!(!key_page("").contains("target_name"));
    }

    #[test]
    fn results_read_naturally() {
        let added = |places: &[(&str, usize)], arrived, failed, error: Option<&str>| {
            let places = places.iter().map(|(place, count)| (place.to_string(), *count)).collect();
            Added { places, arrived: vec![String::new(); arrived], failed, error: error.map(Error::new) }.text()
        };
        let github = "me/walls on GitHub";
        for (expected, text) in [
            (
                "Added 1 wallpaper to me/walls on GitHub and 3 to this PC. You had 1 already.",
                added(&[(github, 1), ("this PC", 3)], 4, 0, None),
            ),
            ("Added 2 wallpapers to this PC.", added(&[(github, 0), ("this PC", 2)], 2, 0, None)),
            ("You have these wallpapers already.", added(&[(github, 0), ("this PC", 0)], 5, 0, None)),
            (
                "Added 2 wallpapers to me/walls on GitHub. Then something went wrong: The disk is full.",
                added(&[(github, 2)], 2, 0, Some("The disk is full.")),
            ),
            ("1 failed: No.", added(&[], 0, 1, Some("No."))),
        ] {
            assert_eq!(text, expected);
        }
    }
}
