//! Brings a collection's folder in line with its repository.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::github::{Download, GitHub, Listing, RemoteImage, is_wallpaper, looks_like_image};
use crate::hash::{git_id, hash};
use crate::names::unique_local_path;
use crate::source::Source;
use crate::{Error, Result, files};

/// Enough to keep a fast connection busy without bothering GitHub.
const WORKERS: usize = 4;

/// Bookkeeping files. Names starting with a dot are never taken for wallpapers.
const MANIFEST: &str = ".collection.json";
const LOCK: &str = ".lock";

pub struct Job<'a> {
    pub github: &'a GitHub<'a>,
    pub source: &'a Source,
    pub dir: &'a Path,
    /// Most bytes the collection may take up.
    pub limit: Option<u64>,
    pub on_event: &'a (dyn Fn(Event) + Sync),
    pub cancel: &'a AtomicBool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Event {
    /// What the repository has, before any download starts.
    Found {
        total: usize,
        to_download: usize,
        bytes: u64,
    },
    Progress {
        done: usize,
        to_download: usize,
        bytes: u64,
    },
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Report {
    /// Different images in the repository.
    pub total: usize,
    pub downloaded: usize,
    pub removed: usize,
    /// Not downloaded because the size limit was reached.
    pub left_out: usize,
    pub failed: usize,
    /// Files that turned out not to be images, whatever their names say.
    pub skipped: usize,
    /// The first thing that went wrong.
    pub error: Option<Error>,
    pub cancelled: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LocalImage {
    /// Relative to the collection's folder, with forward slashes.
    pub path: String,
    pub size: u64,
}

/// What is known about a collection's files, by the id of their content, so that an image that
/// merely moved within the repository isn't downloaded again.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Manifest {
    images: BTreeMap<String, Entry>,
    not_images: BTreeSet<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    file: String,
    size: u64,
    /// When the content was last changed, in seconds since 1970.
    modified: u64,
}

impl Entry {
    /// Describes a file as it is now. None if it is missing or empty, as a power cut can leave it.
    fn of(dir: &Path, file: &str) -> Option<Self> {
        let metadata = fs::metadata(dir.join(file)).ok()?;
        if metadata.is_file() && metadata.len() == 0 {
            return None;
        }
        let modified = metadata.modified().ok()?.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        Some(Entry { file: file.into(), size: metadata.len(), modified })
    }

    /// Whether the file is still the one that was downloaded, or has the same content.
    fn is_untouched(&self, dir: &Path, id: &str) -> bool {
        Entry::of(dir, &self.file).is_some_and(|now| {
            // Some drives keep only every other second.
            let same_time = now.modified.abs_diff(self.modified) <= 2;
            now.size == self.size && (same_time || has_content(&dir.join(&self.file), id))
        })
    }
}

struct Plan {
    keep: Manifest,
    download: Vec<Order>,
    /// Images that are gone from the repository, by id.
    stale: Vec<(String, Entry)>,
    total: usize,
    left_out: usize,
    /// Bytes to download, and of everything chosen, as far as known.
    to_download: u64,
    size: u64,
}

/// An image to download, and where to.
struct Order {
    image: RemoteImage,
    file: String,
    /// The version it replaces, by id. That one stays on record until then: if the download
    /// fails, nobody would know any more whose file it is.
    old: Option<(String, Entry)>,
}

enum Outcome {
    Saved(Entry),
    NotAnImage,
    /// It wouldn't fit within the size limit.
    NoRoom,
}

struct Progress {
    manifest: Manifest,
    report: Report,
    bytes: u64,
    saved: Instant,
}

impl Job<'_> {
    pub fn run(&self, listing: Listing) -> Result<Report> {
        if self.cancelled() {
            return Err(Error::Cancelled);
        }
        fs::create_dir_all(self.dir).map_err(|error| files::cannot_save(self.dir, error))?;
        let _lock = lock(self.dir)?;
        delete_partial_downloads(self.dir);
        let manifest_path = self.dir.join(MANIFEST);
        let before: Manifest = files::read_json_or_default(&manifest_path)?;

        let mut plan = self.plan(listing.images, &before);
        let mut removed = 0;
        for (id, entry) in plan.stale {
            if delete(self.dir, &entry.file).is_ok() {
                removed += 1;
            } else {
                // Some program is using it, so leave it to the next refresh.
                plan.keep.images.insert(id, entry);
            }
        }
        for order in &plan.download {
            plan.keep.images.extend(order.old.clone());
        }
        let count = plan.download.len();
        (self.on_event)(Event::Found { total: plan.total, to_download: count, bytes: plan.to_download });

        let progress = Mutex::new(Progress {
            manifest: plan.keep,
            report: Report { total: plan.total, removed, left_out: plan.left_out, ..Report::default() },
            bytes: 0,
            saved: Instant::now(),
        });
        // Images kept in Git LFS reveal their size only when downloaded; this is what's left for them.
        let room = AtomicI64::new(self.limit.map_or(i64::MAX, |limit| limit.saturating_sub(plan.size) as i64));
        let (next, stop, full) = (AtomicUsize::new(0), AtomicBool::new(false), AtomicBool::new(false));

        thread::scope(|scope| {
            for worker in 0..WORKERS.min(count) {
                let part = self.dir.join(part_name(worker));
                let (plan, commit) = (&plan.download, &listing.commit);
                let (progress, room, next, stop, full) = (&progress, &room, &next, &stop, &full);
                scope.spawn(move || {
                    while !stop.load(Ordering::Relaxed) && !self.cancelled() {
                        let Some(order) = plan.get(next.fetch_add(1, Ordering::Relaxed)) else { break };
                        let result = self.download(commit, order, &part, room);

                        let mut progress = progress.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                        match result {
                            Ok(Outcome::Saved(entry)) => {
                                progress.report.downloaded += 1;
                                progress.bytes += entry.size;
                                if let Some((id, _)) = &order.old {
                                    progress.manifest.images.remove(id);
                                }
                                progress.manifest.images.insert(order.image.sha.clone(), entry);
                                if progress.saved.elapsed() > Duration::from_secs(10) {
                                    let _ = files::write_json(&self.dir.join(MANIFEST), &progress.manifest);
                                    progress.saved = Instant::now();
                                }
                            }
                            Ok(Outcome::NotAnImage) => {
                                progress.manifest.not_images.insert(order.image.sha.clone());
                                progress.report.skipped += 1;
                                progress.report.total -= 1;
                            }
                            Ok(Outcome::NoRoom) => {
                                full.store(true, Ordering::Relaxed);
                                stop.store(true, Ordering::Relaxed);
                                break;
                            }
                            Err(Error::Cancelled) => break,
                            Err(error) => {
                                // Without a connection or disk space the others would only fail too.
                                if !matches!(error, Error::Other(_)) {
                                    stop.store(true, Ordering::Relaxed);
                                }
                                progress.report.failed += 1;
                                progress.report.error.get_or_insert(error);
                            }
                        }
                        let done = progress.report.downloaded + progress.report.failed + progress.report.skipped;
                        (self.on_event)(Event::Progress { done, to_download: count, bytes: progress.bytes });
                    }
                    let _ = fs::remove_file(&part);
                });
            }
        });

        let Progress { manifest, mut report, .. } =
            progress.into_inner().unwrap_or_else(|poisoned| poisoned.into_inner());
        files::write_json(&manifest_path, &manifest)?;
        if full.into_inner() {
            report.left_out += count - report.downloaded - report.failed - report.skipped;
        }
        report.cancelled = self.cancelled();
        Ok(report)
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn plan(&self, mut images: Vec<RemoteImage>, before: &Manifest) -> Plan {
        let mut seen = HashSet::new();
        images.retain(|image| seen.insert(image.sha.clone()) && !before.not_images.contains(&image.sha));
        let total = images.len();

        // With a size limit only some images are chosen: a sample from all over the repository
        // that stays the same from one refresh to the next.
        images.sort_by_cached_key(|image| hash(0, &image.sha));
        let mut size = 0;
        let fits = images.iter().take_while(|image| {
            size += before.images.get(&image.sha).map_or(image.size, |entry| entry.size);
            self.limit.is_none_or(|limit| size <= limit)
        });
        images.truncate(fits.count());

        let not_images = before.not_images.intersection(&seen.into_iter().collect()).cloned().collect();
        let (mut keep, mut missing) = (Manifest { images: BTreeMap::new(), not_images }, Vec::new());
        for image in images {
            match before.images.get(&image.sha) {
                // Even if it has changed: then the user has edited it and wants it that way.
                Some(entry) if Entry::of(self.dir, &entry.file).is_some() => {
                    keep.images.insert(image.sha, entry.clone());
                }
                _ => missing.push(image),
            }
        }

        // Files the program may replace or delete: those it has downloaded and nobody has edited.
        let mut own: HashMap<_, _> = before
            .images
            .iter()
            .filter(|(id, entry)| entry.is_untouched(self.dir, id))
            .map(|(id, entry)| (entry.file.to_lowercase(), (id.clone(), entry.clone())))
            .collect();
        let mut taken: HashSet<_> = keep.images.values().map(|entry| entry.file.to_lowercase()).collect();
        let mut download = Vec::new();
        for image in missing {
            let within = image.path.strip_prefix(&self.source.folder).unwrap_or(&image.path).trim_start_matches('/');
            loop {
                let file = unique_local_path(within, &image.sha, &mut taken);
                let old = own.remove(&file.to_lowercase());
                let Some(entry) = Entry::of(self.dir, &file).filter(|_| old.is_none()) else {
                    download.push(Order { image, file, old });
                    break;
                };
                // Downloaded by a run that was interrupted before it could take note?
                if entry.size == image.size && has_content(&self.dir.join(&file), &image.sha) {
                    keep.images.insert(image.sha, entry);
                    break;
                }
                // No, it is the user's own, so try another name.
            }
        }

        Plan {
            stale: own.into_iter().filter(|(name, _)| !taken.contains(name)).map(|(_, old)| old).collect(),
            total,
            left_out: total - keep.images.len() - download.len(),
            to_download: download.iter().map(|order| order.image.size).sum(),
            size: keep
                .images
                .values()
                .map(|entry| entry.size)
                .chain(download.iter().map(|order| order.image.size))
                .sum(),
            keep,
            download,
        }
    }

    /// Downloads an image. If the connection breaks, it is given a few more chances, because a
    /// long download shouldn't end with the first hiccup.
    fn download(&self, commit: &str, order: &Order, part: &Path, room: &AtomicI64) -> Result<Outcome> {
        for attempt in 1..3 {
            match self.try_download(commit, order, part, room) {
                Err(Error::Offline(_)) if !self.cancelled() => thread::sleep(self.github.retry_delay * attempt),
                result => return result,
            }
        }
        self.try_download(commit, order, part, room)
    }

    fn try_download(&self, commit: &str, order: &Order, part: &Path, room: &AtomicI64) -> Result<Outcome> {
        let image = &order.image;
        let about = |problem: &str| Error::new(format!("{}: {problem}", image.path));
        let mut download = self.github.open(self.source, commit, image).map_err(|error| match error {
            Error::Other(problem) => about(&problem),
            error => error,
        })?;
        let extra = download.size.saturating_sub(image.size) as i64;
        if room.fetch_sub(extra, Ordering::Relaxed) < extra {
            return Ok(Outcome::NoRoom);
        }
        let result = self.save(&mut download, order, part);
        if !matches!(result, Ok(Outcome::Saved(_))) {
            room.fetch_add(extra, Ordering::Relaxed);
        }
        result
    }

    /// Writes a download to its place, but only once it has proved to be complete.
    fn save(&self, download: &mut Download, order: &Order, part: &Path) -> Result<Outcome> {
        let Order { image, file, old } = order;
        let about = |problem: &str| Error::new(format!("{}: {problem}", image.path));
        let lost = |error: std::io::Error| Error::Offline(error.to_string());
        let mut start = Vec::new();
        download.body.by_ref().take(16).read_to_end(&mut start).map_err(lost)?;
        let failed = |error| files::cannot_save(self.dir, error);
        let mut output = File::create(part).map_err(failed)?;
        output.write_all(&start).map_err(failed)?;
        let mut size = start.len() as u64;
        let mut buffer = vec![0; 64 * 1024];
        loop {
            if self.cancelled() {
                return Err(Error::Cancelled);
            }
            let count = download.body.read(&mut buffer).map_err(lost)?;
            if count == 0 {
                break;
            }
            output.write_all(&buffer[..count]).map_err(failed)?;
            size += count as u64;
        }
        // Otherwise a power cut could leave an empty file that counts as downloaded.
        output.sync_all().map_err(failed)?;
        drop(output);
        let is_image = looks_like_image(&start);
        // The id of a file in Git LFS is that of its pointer.
        let in_lfs = download.size != image.size;
        if size != download.size || !(is_image || in_lfs || has_content(part, &image.sha)) {
            // A company's proxy may have answered in GitHub's place, for example.
            return Err(about("the download was incomplete or altered on the way."));
        }
        if !is_image {
            return Ok(Outcome::NotAnImage);
        }

        let is_ours = old.as_ref().is_some_and(|(id, entry)| entry.is_untouched(self.dir, id));
        if !is_ours && Entry::of(self.dir, file).is_some() {
            return Err(about("this file was changed during the download, so it stays as it is."));
        }
        let target = self.dir.join(file);
        fs::create_dir_all(target.parent().unwrap_or(self.dir))
            .and_then(|()| files::replace(part, &target))
            .map_err(failed)?;
        Entry::of(self.dir, file)
            .map(Outcome::Saved)
            .ok_or_else(|| about("the file vanished right after it was saved."))
    }
}

/// The images in a collection's folder, sorted by name.
pub fn scan(dir: &Path) -> Vec<LocalImage> {
    let mut images = Vec::new();
    let mut folders = vec![(dir.to_path_buf(), String::new())];
    while let Some((folder, prefix)) = folders.pop() {
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = format!("{prefix}{name}");
            if name.starts_with('.') {
                continue;
            } else if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                folders.push((entry.path(), format!("{path}/")));
            } else if is_wallpaper(&name) {
                images.push(LocalImage { path, size: entry.metadata().map_or(0, |metadata| metadata.len()) });
            }
        }
    }
    images.sort_by_cached_key(|image| image.path.to_lowercase());
    images
}

/// Deletes what was downloaded. Files that came from elsewhere or were edited stay. If one can't
/// be deleted, everything that is left stays on record for another attempt.
pub fn remove(dir: &Path) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    let lock = lock(dir)?;
    let manifest: Manifest = files::read_json_or_default(&dir.join(MANIFEST))?;
    for (_, entry) in manifest.images.iter().filter(|(id, entry)| entry.is_untouched(dir, id)) {
        delete(dir, &entry.file)?;
    }
    delete_partial_downloads(dir);
    delete(dir, MANIFEST)?;
    drop(lock);
    let _ = delete(dir, LOCK);
    delete_empty_folders(dir);
    Ok(())
}

/// Fails if the collection is being updated right now.
pub fn check_idle(dir: &Path) -> Result<()> {
    if dir.exists() { lock(dir).map(drop) } else { Ok(()) }
}

fn lock(dir: &Path) -> Result<File> {
    files::try_lock(&dir.join(LOCK))
        .ok_or_else(|| Error::new("This collection is already being updated. Try again when that is done."))
}

/// Whether git would give this file that id.
fn has_content(file: &Path, id: &str) -> bool {
    fs::read(file).is_ok_and(|content| git_id(&content) == id)
}

fn part_name(worker: usize) -> String {
    format!(".download-{worker}.part")
}

/// These are left behind only when a download was interrupted.
fn delete_partial_downloads(dir: &Path) {
    for worker in 0..WORKERS {
        let _ = delete(dir, &part_name(worker));
    }
}

fn delete_empty_folders(dir: &Path) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            delete_empty_folders(&entry.path());
        }
    }
    // Fails, as it should, if anything is left inside.
    let _ = fs::remove_dir(dir);
}

/// Deletes a file and the folders this leaves empty.
fn delete(dir: &Path, file: &str) -> Result<()> {
    let path = files::join(dir, file);
    files::delete(&path)?;
    for folder in path.ancestors().skip(1).take_while(|folder| *folder != dir) {
        if fs::remove_dir(folder).is_err() {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::*;
    use crate::testing::{FakeHttp, TempDir, github, image, node, sha};

    struct Fixture {
        http: FakeHttp,
        dir: TempDir,
        limit: Option<u64>,
    }

    impl Fixture {
        fn new() -> Self {
            Fixture { http: FakeHttp::default(), dir: TempDir::new(), limit: None }
        }

        /// Replaces the repository's content.
        fn publish(&self, files: &[(&str, Vec<u8>)]) {
            self.http.forget();
            self.http
                .repo("octo/walls", &files.iter().map(|(path, body)| (*path, body.as_slice())).collect::<Vec<_>>());
        }

        fn sync(&self) -> Result<Report> {
            self.sync_with(&|_| {}, &AtomicBool::new(false))
        }

        fn sync_with(&self, on_event: &(dyn Fn(Event) + Sync), cancel: &AtomicBool) -> Result<Report> {
            let (github, source) = (github(&self.http), Source::parse("octo/walls").unwrap());
            let listing = github.list_images(&source)?;
            let job =
                Job { github: &github, source: &source, dir: self.dir.path(), limit: self.limit, on_event, cancel };
            job.run(listing)
        }

        fn images(&self) -> Vec<String> {
            scan(self.dir.path()).into_iter().map(|image| image.path).collect()
        }

        fn read(&self, path: &str) -> Vec<u8> {
            std::fs::read(self.dir.path().join(path)).unwrap()
        }

        fn downloads(&self) -> usize {
            self.http.requests_containing("raw/")
        }
    }

    fn many(count: usize) -> Vec<(&'static str, Vec<u8>)> {
        (0..count).map(|n| (&*Box::leak(format!("{n:03}.png").into_boxed_str()), image(n, 2000))).collect()
    }

    #[test]
    fn downloads_everything_into_matching_folders() {
        let fixture = Fixture::new();
        fixture.publish(&[
            ("b.png", image(1, 2000)),
            ("Nature/Deep/a.png", image(2, 70_000)),
            ("readme.md", b"hi".to_vec()),
        ]);
        let report = fixture.sync().unwrap();
        assert_eq!(report, Report { total: 2, downloaded: 2, ..Report::default() });
        assert_eq!(fixture.images(), ["b.png", "Nature/Deep/a.png"]);
        assert_eq!(fixture.read("Nature/Deep/a.png"), image(2, 70_000));
        assert!(!fixture.dir.files().iter().any(|file| file.ends_with(".part")), "{:?}", fixture.dir.files());
    }

    #[test]
    fn a_refresh_downloads_only_what_changed() {
        let fixture = Fixture::new();
        fixture.publish(&[("same.png", image(1, 2000)), ("old/gone.png", image(2, 2000)), ("new.png", image(3, 2000))]);
        fixture.sync().unwrap();

        fixture.publish(&[("same.png", image(1, 2000)), ("new.png", image(4, 2000)), ("added.png", image(5, 2000))]);
        let report = fixture.sync().unwrap();
        assert_eq!(report, Report { total: 3, downloaded: 2, removed: 1, ..Report::default() });
        assert_eq!(fixture.downloads(), 2);
        assert_eq!(fixture.images(), ["added.png", "new.png", "same.png"]);
        assert_eq!(fixture.read("new.png"), image(4, 2000), "changed upstream");
        assert!(!fixture.dir.path().join("old").exists(), "empty folders go too");

        fixture.publish(&[("same.png", image(1, 2000)), ("new.png", image(4, 2000)), ("added.png", image(5, 2000))]);
        assert_eq!(fixture.sync().unwrap(), Report { total: 3, ..Report::default() });
        assert_eq!(fixture.downloads(), 0);
    }

    #[test]
    fn images_moved_within_the_repository_are_not_downloaded_again() {
        let fixture = Fixture::new();
        fixture.publish(&[("a.png", image(1, 2000))]);
        fixture.sync().unwrap();
        fixture.publish(&[("sorted/b.png", image(1, 2000)), ("a.png", image(2, 2000))]);
        fixture.sync().unwrap();
        assert_eq!(fixture.downloads(), 1);
        let contents: Vec<_> = fixture.images().iter().map(|path| fixture.read(path)).collect();
        assert!(contents.contains(&image(1, 2000)) && contents.contains(&image(2, 2000)), "{:?}", fixture.images());
    }

    #[test]
    fn identical_images_are_stored_once() {
        let fixture = Fixture::new();
        fixture.publish(&[("a.png", image(1, 2000)), ("copy/a.png", image(1, 2000)), ("b.png", image(2, 2000))]);
        assert_eq!(fixture.sync().unwrap(), Report { total: 2, downloaded: 2, ..Report::default() });
        assert_eq!(fixture.images(), ["a.png", "b.png"]);
    }

    #[test]
    fn a_deleted_file_comes_back_with_a_refresh() {
        let fixture = Fixture::new();
        fixture.publish(&[("a.png", image(1, 2000)), ("b.png", image(2, 2000))]);
        fixture.sync().unwrap();
        std::fs::remove_file(fixture.dir.path().join("a.png")).unwrap();
        assert_eq!(fixture.sync().unwrap().downloaded, 1);
        assert_eq!(fixture.images(), ["a.png", "b.png"]);
    }

    #[test]
    fn the_size_limit_keeps_a_stable_selection() {
        let mut fixture = Fixture::new();
        fixture.limit = Some(9_000);
        fixture.publish(&many(10));
        assert_eq!(fixture.sync().unwrap(), Report { total: 10, downloaded: 4, left_out: 6, ..Report::default() });
        let selection = fixture.images();

        assert_eq!(fixture.sync().unwrap(), Report { total: 10, left_out: 6, ..Report::default() });
        assert_eq!(fixture.images(), selection);

        fixture.limit = Some(4_000);
        assert_eq!(fixture.sync().unwrap(), Report { total: 10, removed: 2, left_out: 8, ..Report::default() });
        fixture.limit = None;
        assert_eq!(fixture.sync().unwrap(), Report { total: 10, downloaded: 8, ..Report::default() });
    }

    #[test]
    fn the_size_limit_counts_the_real_size_of_lfs_images() {
        let mut fixture = Fixture::new();
        fixture.limit = Some(20_000);
        let pointers: Vec<(String, String)> = (0..5)
            .map(|n| {
                (format!("{n}.png"), format!("version https://git-lfs.github.com/spec/v1\noid sha256:{n}\nsize 9000\n"))
            })
            .collect();
        fixture.http.repo(
            "octo/walls",
            &pointers.iter().map(|(path, text)| (path.as_str(), text.as_bytes())).collect::<Vec<_>>(),
        );
        for n in 0..5 {
            fixture.http.reply(&format!("media/octo/walls/c0ffee/{n}.png"), 200, &[], image(n, 9000));
        }
        assert_eq!(fixture.sync().unwrap(), Report { total: 5, downloaded: 2, left_out: 3, ..Report::default() });
        assert_eq!(fixture.images().len(), 2);
        assert_eq!(fixture.sync().unwrap(), Report { total: 5, left_out: 3, ..Report::default() });
    }

    #[test]
    fn one_bad_file_does_not_spoil_the_rest() {
        let fixture = Fixture::new();
        let page = b"<!DOCTYPE html> not an image at all, padded so that it is long enough".repeat(20);
        fixture.publish(&[
            ("good.png", image(1, 2000)),
            ("page.png", page),
            ("missing.png", image(2, 2000)),
            ("cut.png", image(3, 2000)),
        ]);
        fixture.http.forget();
        let tree = [("good.png", 1), ("missing.png", 2), ("cut.png", 3)]
            .map(|(path, n)| node(path, &sha(&image(n, 2000)), 2000));
        let list = serde_json::json!({ "sha": "c0ffee", "tree": tree }).to_string();
        fixture.http.reply("api/repos/octo/walls/git/trees/HEAD?recursive=1", 200, &[], list);
        fixture.http.reply("raw/octo/walls/c0ffee/good.png", 200, &[], image(1, 2000));
        fixture.http.reply("raw/octo/walls/c0ffee/cut.png", 200, &[], image(3, 1500));

        let report = fixture.sync().unwrap();
        assert_eq!((report.total, report.downloaded, report.failed, report.skipped), (3, 1, 2, 0));
        assert!(report.error.is_some());
        assert_eq!(fixture.images(), ["good.png"]);

        fixture.http.reply("raw/octo/walls/c0ffee/missing.png", 200, &[], image(2, 2000));
        assert_eq!(fixture.sync().unwrap().downloaded, 1, "only the failed ones are tried again");
    }

    #[test]
    fn a_file_that_only_pretends_to_be_an_image_is_skipped_for_good() {
        let fixture = Fixture::new();
        let page = b"<svg xmlns=...>".repeat(200);
        fixture.publish(&[("page.png", page.clone()), ("good.png", image(1, 2000))]);
        assert_eq!(fixture.sync().unwrap(), Report { total: 1, downloaded: 1, skipped: 1, ..Report::default() });
        assert_eq!(fixture.images(), ["good.png"]);

        fixture.publish(&[("page.png", page), ("good.png", image(1, 2000))]);
        assert_eq!(fixture.sync().unwrap(), Report { total: 1, ..Report::default() });
        assert_eq!(fixture.downloads(), 0, "it isn't downloaded again to find out the same");
    }

    #[test]
    fn a_wrong_answer_is_not_held_against_an_image() {
        let fixture = Fixture::new();
        fixture.publish(&many(5));
        fixture.http.forget();
        let tree: Vec<_> = many(5).iter().map(|(path, body)| node(path, &sha(body), body.len())).collect();
        let list = serde_json::json!({ "sha": "c0ffee", "tree": tree }).to_string();
        fixture.http.reply("api/repos/octo/walls/git/trees/HEAD?recursive=1", 200, &[], list);
        // From a company's proxy, or from a connection that ended without telling.
        for (path, answer) in
            [("000", "<html>Blocked by policy</html>"), ("001", ""), ("002", "\u{89}PN"), ("003", "no")]
        {
            fixture.http.reply(&format!("raw/octo/walls/c0ffee/{path}.png"), 200, &[], answer);
        }
        fixture.http.reply("raw/octo/walls/c0ffee/004.png", 200, &[], image(4, 2000));
        let report = fixture.sync().unwrap();
        assert_eq!((report.downloaded, report.failed, report.skipped, report.total), (1, 4, 0, 5));

        fixture.publish(&many(5));
        assert_eq!(fixture.sync().unwrap().downloaded, 4, "they get another chance");
    }

    #[test]
    fn losing_the_connection_stops_early_and_the_next_refresh_continues() {
        let fixture = Fixture::new();
        let files = many(60);
        fixture.publish(&files);
        fixture.http.forget();
        let tree: Vec<_> = files.iter().map(|(path, body)| node(path, &sha(body), body.len())).collect();
        let list = serde_json::json!({ "sha": "c0ffee", "tree": tree }).to_string();
        fixture.http.reply("api/repos/octo/walls/git/trees/HEAD?recursive=1", 200, &[], list);
        for (path, _) in &files {
            fixture.http.offline(&format!("raw/octo/walls/c0ffee/{path}"));
        }
        let report = fixture.sync().unwrap();
        assert!(matches!(report.error, Some(Error::Offline(_))));
        assert!(fixture.downloads() < 60, "gave up after {} requests", fixture.downloads());

        fixture.publish(&files);
        assert_eq!(fixture.sync().unwrap(), Report { total: 60, downloaded: 60, ..Report::default() });
    }

    #[test]
    fn one_broken_connection_does_not_end_a_long_download() {
        let fixture = Fixture::new();
        fixture.publish(&many(100));
        for (path, body) in
            [("raw/octo/walls/c0ffee/010.png", image(10, 2000)), ("raw/octo/walls/c0ffee/050.png", image(50, 2000))]
        {
            fixture.http.break_once(path, &body[..900]);
        }
        assert_eq!(fixture.sync().unwrap(), Report { total: 100, downloaded: 100, ..Report::default() });
        assert_eq!(fixture.read("050.png"), image(50, 2000));
    }

    #[test]
    fn cancelling_right_away_changes_nothing() {
        let fixture = Fixture::new();
        fixture.publish(&many(5));
        fixture.sync().unwrap();
        fixture.publish(&many(2));
        assert_eq!(fixture.sync_with(&|_| {}, &AtomicBool::new(true)), Err(Error::Cancelled));
        assert_eq!(fixture.images().len(), 5);
    }

    #[test]
    fn a_wallpaper_the_user_edited_is_left_alone() {
        let fixture = Fixture::new();
        fixture.publish(&[("a.png", image(1, 2000)), ("b.png", image(2, 2000))]);
        fixture.sync().unwrap();
        std::fs::write(fixture.dir.path().join("a.png"), "cropped").unwrap();
        assert_eq!(fixture.sync().unwrap(), Report { total: 2, ..Report::default() });
        assert_eq!(fixture.read("a.png"), b"cropped");

        // The repository has a new version: both are kept.
        fixture.publish(&[("a.png", image(3, 2000)), ("b.png", image(2, 2000))]);
        assert_eq!(fixture.sync().unwrap(), Report { total: 2, downloaded: 1, ..Report::default() });
        assert_eq!((fixture.read("a.png").as_slice(), fixture.images().len()), (&b"cropped"[..], 3));

        remove(fixture.dir.path()).unwrap();
        assert_eq!(fixture.dir.files(), ["a.png".to_string()].into());
    }

    #[test]
    fn an_unfinished_refresh_of_changed_images_leaves_no_old_versions_behind() {
        // As when someone has compressed all images anew.
        for stopped in [true, false] {
            let fixture = Fixture::new();
            fixture.publish(&many(20));
            fixture.sync().unwrap();
            let mut newer = many(20);
            for (n, (_, body)) in newer.iter_mut().enumerate() {
                *body = image(100 + n, 3000);
            }
            fixture.publish(&newer);
            let cancel = AtomicBool::new(false);
            if stopped {
                let stop = |event| cancel.store(matches!(event, Event::Progress { .. }), Ordering::Relaxed);
                assert!(fixture.sync_with(&stop, &cancel).unwrap().cancelled);
            } else {
                fixture.http.refuse_once("raw/octo/walls/c0ffee/007.png");
                assert_eq!(fixture.sync().unwrap().failed, 1);
            }
            assert_eq!(fixture.images().len(), 20);

            fixture.publish(&newer);
            fixture.sync().unwrap();
            assert_eq!(fixture.images().len(), 20);
            assert_eq!(fixture.read("007.png"), image(107, 3000));
            remove(fixture.dir.path()).unwrap();
            assert!(!fixture.dir.path().exists());
        }
    }

    #[test]
    fn what_the_user_does_during_a_refresh_is_respected() {
        let fixture = Fixture::new();
        fixture.publish(&[("a.png", image(1, 2000))]);
        fixture.sync().unwrap();
        fixture.publish(&[("a.png", image(2, 2000)), ("b.png", image(3, 2000))]);
        let edit = |event| {
            if matches!(event, Event::Found { .. }) {
                std::fs::write(fixture.dir.path().join("a.png"), "mine").unwrap();
                std::fs::write(fixture.dir.path().join("b.png"), "mine, too").unwrap();
            }
        };
        let report = fixture.sync_with(&edit, &AtomicBool::new(false)).unwrap();
        assert_eq!((report.downloaded, report.failed), (0, 2));

        // The next refresh finds other names for the images.
        assert_eq!(fixture.sync().unwrap().downloaded, 2);
        assert_eq!(fixture.images().len(), 4);
        remove(fixture.dir.path()).unwrap();
        assert_eq!(fixture.dir.files(), ["a.png".to_string(), "b.png".to_string()].into());
        assert_eq!((fixture.read("a.png"), fixture.read("b.png")), (b"mine".to_vec(), b"mine, too".to_vec()));
    }

    #[cfg(windows)]
    #[test]
    fn a_file_that_is_in_use_is_deleted_later() {
        use std::os::windows::fs::OpenOptionsExt;

        let fixture = Fixture::new();
        fixture.publish(&many(2));
        fixture.sync().unwrap();
        // Like a program that lets others read what it shows, but not delete it.
        let show = |file| File::options().read(true).share_mode(1).open(fixture.dir.path().join(file)).unwrap();

        fixture.publish(&many(1));
        let shown = show("001.png");
        assert_eq!(fixture.sync().unwrap(), Report { total: 1, ..Report::default() });
        drop(shown);
        assert_eq!(fixture.sync().unwrap(), Report { total: 1, removed: 1, ..Report::default() });

        let shown = show("000.png");
        let problem = remove(fixture.dir.path()).unwrap_err().to_string();
        assert!(problem.contains("000.png"), "{problem}");
        drop(shown);
        remove(fixture.dir.path()).unwrap();
        assert!(!fixture.dir.path().exists());
    }

    #[test]
    fn an_edit_that_keeps_the_size_is_recognized() {
        // As when someone paints on an uncompressed image.
        let fixture = Fixture::new();
        fixture.publish(&[("a.png", image(1, 2000)), ("b.png", image(2, 2000))]);
        fixture.sync().unwrap();
        let (edited, copied) = (fixture.dir.path().join("a.png"), fixture.dir.path().join("b.png"));
        std::fs::write(&edited, image(9, 2000)).unwrap();
        let later = std::time::SystemTime::now() + Duration::from_secs(60);
        for file in [&edited, &copied] {
            // The other file only looks edited, as after copying it to a drive and back.
            File::options().write(true).open(file).unwrap().set_modified(later).unwrap();
        }
        fixture.publish(&[("a.png", image(3, 2000)), ("c.png", image(4, 2000))]);
        assert_eq!(fixture.sync().unwrap(), Report { total: 2, downloaded: 2, removed: 1, ..Report::default() });
        assert_eq!(fixture.read("a.png"), image(9, 2000));
        remove(fixture.dir.path()).unwrap();
        assert_eq!(fixture.dir.files(), ["a.png".to_string()].into());
    }

    #[test]
    fn a_folder_in_the_way_is_left_alone() {
        let fixture = Fixture::new();
        std::fs::create_dir(fixture.dir.path().join("001.png")).unwrap();
        fixture.publish(&many(3));
        assert_eq!(fixture.sync().unwrap(), Report { total: 3, downloaded: 3, ..Report::default() });
        assert_eq!(fixture.images().len(), 3);
        assert_eq!(fixture.sync().unwrap(), Report { total: 3, ..Report::default() });
    }

    #[test]
    fn an_image_left_empty_by_a_power_cut_is_repaired() {
        let fixture = Fixture::new();
        fixture.publish(&many(3));
        fixture.sync().unwrap();
        std::fs::write(fixture.dir.path().join("001.png"), "").unwrap();
        assert_eq!(fixture.sync().unwrap(), Report { total: 3, downloaded: 1, ..Report::default() });
        assert_eq!(fixture.images().len(), 3);
        assert_eq!(fixture.read("001.png"), image(1, 2000));
    }

    #[test]
    fn cancelling_keeps_what_is_already_there() {
        let fixture = Fixture::new();
        fixture.publish(&many(200));
        let cancel = AtomicBool::new(false);
        let stop_after_first = |event| {
            if matches!(event, Event::Progress { .. }) {
                cancel.store(true, Ordering::Relaxed);
            }
        };
        let report = fixture.sync_with(&stop_after_first, &cancel).unwrap();
        assert!(report.cancelled && report.downloaded >= 1 && report.downloaded < 200, "{report:?}");
        assert_eq!(fixture.images().len(), report.downloaded);
        assert_eq!(fixture.sync().unwrap().downloaded, 200 - report.downloaded);
    }

    #[test]
    fn files_from_an_interrupted_run_are_adopted() {
        let fixture = Fixture::new();
        fixture.publish(&many(5));
        fixture.sync().unwrap();
        std::fs::remove_file(fixture.dir.path().join(".collection.json")).unwrap();
        std::fs::write(fixture.dir.path().join(".download-0.part"), "half").unwrap();
        fixture.publish(&many(5));
        assert_eq!(fixture.sync().unwrap(), Report { total: 5, ..Report::default() });
        assert_eq!(fixture.downloads(), 0);
        assert!(!fixture.dir.files().contains(".download-0.part"));
    }

    #[test]
    fn reports_progress() {
        let fixture = Fixture::new();
        fixture.publish(&many(3));
        let events = std::sync::Mutex::new(Vec::new());
        fixture.sync_with(&|event| events.lock().unwrap().push(event), &AtomicBool::new(false)).unwrap();
        let events = events.into_inner().unwrap();
        assert_eq!(events[0], Event::Found { total: 3, to_download: 3, bytes: 6000 });
        assert_eq!(events[3], Event::Progress { done: 3, to_download: 3, bytes: 6000 });
        assert_eq!(events.len(), 4);
    }

    #[test]
    fn only_one_refresh_of_a_collection_runs_at_a_time() {
        let fixture = Fixture::new();
        fixture.publish(&many(1));
        let second = std::sync::Mutex::new(None);
        fixture
            .sync_with(
                &|_| *second.lock().unwrap() = Some((fixture.sync(), remove(fixture.dir.path()))),
                &AtomicBool::new(false),
            )
            .unwrap();
        let (refresh, removal) = second.into_inner().unwrap().unwrap();
        assert!(refresh.unwrap_err().to_string().contains("already"));
        assert!(removal.unwrap_err().to_string().contains("already"));
    }

    #[test]
    fn removing_a_collection_leaves_files_that_were_not_downloaded() {
        let fixture = Fixture::new();
        fixture.publish(&[("a.png", image(1, 2000)), ("deep/b.png", image(2, 2000))]);
        fixture.sync().unwrap();
        std::fs::write(fixture.dir.path().join("deep/mine.png"), "mine").unwrap();
        remove(fixture.dir.path()).unwrap();
        assert_eq!(fixture.dir.files(), ["deep/mine.png".to_string()].into());

        std::fs::remove_file(fixture.dir.path().join("deep/mine.png")).unwrap();
        fixture.publish(&[("a.png", image(1, 2000))]);
        fixture.sync().unwrap();
        remove(fixture.dir.path()).unwrap();
        assert!(!fixture.dir.path().exists());
        remove(fixture.dir.path()).unwrap();
    }

    #[test]
    fn a_file_of_the_user_is_not_overwritten() {
        let fixture = Fixture::new();
        std::fs::write(fixture.dir.path().join("Sky.png"), "my own picture").unwrap();
        fixture.publish(&[("sky.png", image(1, 2000))]);
        assert_eq!(fixture.sync().unwrap().downloaded, 1);
        assert_eq!(fixture.read("Sky.png"), b"my own picture");
        assert_eq!(fixture.images().len(), 2);
        assert_eq!(fixture.sync().unwrap().downloaded, 0, "and the other one is remembered");
        let theirs = fixture.images().into_iter().find(|name| name != "Sky.png").unwrap();
        std::fs::write(fixture.dir.path().join(&theirs), "also mine now").unwrap();
        fixture.publish(&[("sky.png", image(3, 2000))]);
        fixture.sync().unwrap();
        assert_eq!(
            (fixture.read("Sky.png"), fixture.read(&theirs)),
            (b"my own picture".into(), b"also mine now".into())
        );

        // Not even if it has the same size, which is common among uncompressed images.
        let fixture = Fixture::new();
        std::fs::write(fixture.dir.path().join("sky.png"), image(2, 2000)).unwrap();
        fixture.publish(&[("sky.png", image(1, 2000))]);
        assert_eq!(fixture.sync().unwrap().downloaded, 1);
        remove(fixture.dir.path()).unwrap();
        assert_eq!(fixture.read("sky.png"), image(2, 2000));
    }

    #[test]
    fn scanning_ignores_what_is_not_a_wallpaper() {
        let dir = TempDir::new();
        for file in ["b.JPG", "a.png", ".hidden.png", "notes.txt", "Thumbs.db", "z/c.webp"] {
            let path = dir.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "12345").unwrap();
        }
        let expected = ["a.png", "b.JPG", "z/c.webp"].map(|path| LocalImage { path: path.into(), size: 5 });
        assert_eq!(scan(dir.path()), expected);
        assert_eq!(scan(&dir.path().join("missing")), []);
    }
}
