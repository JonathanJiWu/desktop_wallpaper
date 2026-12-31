//! Stand-ins for the network and the disk, used by the unit tests.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::{self, Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use serde_json::{Value, json};

use crate::app::{App, System};
use crate::github::{GitHub, Http, Request, Response};
use crate::monitor::Monitor;
use crate::picture::Size;
use crate::store::{Mode, Store};
use crate::{Error, Result, url};

#[derive(Clone)]
enum Reply {
    Answer {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    /// The connection breaks after this much.
    Broken(Vec<u8>),
    Offline,
}

/// Fails where the end of the data should be.
struct BreaksAtTheEnd;

impl Read for BreaksAtTheEnd {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("the connection broke"))
    }
}

fn answer(status: u16, headers: &[(&str, &str)], body: impl Into<Vec<u8>>) -> Reply {
    let headers = headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    Reply::Answer { status, headers, body: body.into() }
}

/// Serves canned replies and remembers what was requested. Unknown addresses are a 404.
#[derive(Default)]
pub struct FakeHttp {
    replies: Mutex<HashMap<String, Vec<Reply>>>,
    /// Replies that are given only once, and before all others.
    once: Mutex<HashMap<String, VecDeque<Reply>>>,
    /// The addresses, after the method if that isn't GET.
    pub requests: Mutex<Vec<String>>,
    pub sent_headers: Mutex<Vec<(String, String)>>,
    pub sent_bodies: Mutex<Vec<Vec<u8>>>,
    /// A repository that can be changed.
    pub own: Mutex<Option<OwnRepo>>,
}

impl FakeHttp {
    /// Several replies for one address are given in order; the last one repeats.
    fn push(&self, address: &str, reply: Reply) {
        self.replies.lock().unwrap().entry(address.into()).or_default().push(reply);
    }

    pub fn reply(&self, address: &str, status: u16, headers: &[(&str, &str)], body: impl Into<Vec<u8>>) {
        self.push(address, answer(status, headers, body));
    }

    pub fn reply_once(&self, address: &str, status: u16, headers: &[(&str, &str)], body: impl Into<Vec<u8>>) {
        self.push_once(address, answer(status, headers, body));
    }

    /// Lets the connection break once.
    pub fn break_once(&self, address: &str, start: &[u8]) {
        self.push_once(address, Reply::Broken(start.into()));
    }

    pub fn refuse_once(&self, address: &str) {
        self.reply_once(address, 404, &[], "");
    }

    fn push_once(&self, address: &str, reply: Reply) {
        self.once.lock().unwrap().entry(address.into()).or_default().push_back(reply);
    }

    pub fn offline(&self, address: &str) {
        self.push(address, Reply::Offline);
    }

    pub fn forget(&self) {
        self.replies.lock().unwrap().clear();
        self.once.lock().unwrap().clear();
        self.requests.lock().unwrap().clear();
    }

    pub fn requests_containing(&self, text: &str) -> usize {
        self.requests.lock().unwrap().iter().filter(|address| address.contains(text)).count()
    }

    /// Publishes a repository at its default branch: the file list and every file.
    pub fn repo(&self, name: &str, files: &[(&str, &[u8])]) {
        let tree: Vec<_> = files.iter().map(|(path, body)| node(path, &sha(body), body.len())).collect();
        let list = json!({ "sha": "c0ffee", "tree": tree, "truncated": false }).to_string();
        self.reply(&format!("api/repos/{name}/git/trees/HEAD?recursive=1"), 200, &[], list);
        for (path, body) in files {
            self.reply(&format!("raw/{name}/c0ffee/{}", url::encode_path(path)), 200, &[], *body);
        }
    }
}

impl Http for FakeHttp {
    fn send(&self, request: &Request) -> Result<Response> {
        let Request { method, address, headers, .. } = request;
        let address = if *method == "GET" { address.to_string() } else { format!("{method} {address}") };
        self.requests.lock().unwrap().push(address.clone());
        self.sent_headers.lock().unwrap().extend(headers.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        self.sent_bodies.lock().unwrap().push(request.body.into());
        let mut replies = self.replies.lock().unwrap();
        let mut own = self.own.lock().unwrap();
        let first = self.once.lock().unwrap().get_mut(&address).and_then(VecDeque::pop_front);
        let reply = match (first, replies.get_mut(&address)) {
            (Some(reply), _) => reply,
            (_, Some(queue)) if queue.len() > 1 => queue.remove(0),
            (_, Some(queue)) => queue[0].clone(),
            (None, None) => {
                let answer = own.as_mut().and_then(|own| own.answer(request));
                let (status, body) = answer.unwrap_or((404, b"404: Not Found".to_vec()));
                Reply::Answer { status, headers: vec![], body }
            }
        };
        match reply {
            Reply::Broken(start) => {
                let body = Box::new(Cursor::new(start).chain(BreaksAtTheEnd));
                Ok(Response { status: 200, headers: vec![], body })
            }
            Reply::Offline => Err(Error::Offline("test".into())),
            Reply::Answer { status, headers, body } => {
                Ok(Response { status, headers, body: Box::new(Cursor::new(body)) })
            }
        }
    }
}

/// The key that opens it.
pub const KEY: &str = "good-key";

/// The user's own repository on GitHub. It understands what the app does to add files, and
/// remembers it.
#[derive(Default)]
pub struct OwnRepo {
    pub name: String,
    /// What every branch or commit has: the ids of the contents by their paths.
    pub commits: HashMap<String, BTreeMap<String, String>>,
    pub contents: HashMap<String, Vec<u8>>,
    pub messages: Vec<String>,
    /// The latest commit, unless the repository is empty.
    pub head: Option<String>,
    /// Someone else is faster this many times, and adds this file, if there is one.
    pub races: usize,
    pub rival: Option<(String, Vec<u8>)>,
    /// Listings of everything are cut off.
    pub is_huge: bool,
    /// There is a second branch, called master, that always has the same.
    pub has_master: bool,
}

impl OwnRepo {
    pub fn new(name: &str, files: &[(&str, &[u8])]) -> Self {
        let mut repo = OwnRepo { name: name.into(), ..OwnRepo::default() };
        if !files.is_empty() {
            let of_file = |(path, body): &(&str, &[u8])| (path.to_string(), repo.keep(body.to_vec()));
            let tree = files.iter().map(of_file).collect();
            repo.commit("Begin", tree);
        }
        repo
    }

    fn keep(&mut self, content: Vec<u8>) -> String {
        let id = sha(&content);
        self.contents.insert(id.clone(), content);
        id
    }

    fn commit(&mut self, message: &str, tree: BTreeMap<String, String>) -> String {
        self.messages.push(message.into());
        let id = format!("commit{}", self.messages.len());
        self.commits.insert(id.clone(), tree);
        self.head = Some(id.clone());
        id
    }

    /// The paths of all files at the latest commit.
    pub fn files(&self) -> Vec<String> {
        self.head.iter().flat_map(|head| self.commits[head].keys().cloned()).collect()
    }

    fn answer(&mut self, request: &Request) -> Option<(u16, Vec<u8>)> {
        let is_known = request.headers.contains(&("Authorization", &format!("Bearer {KEY}")));
        let respond = |status: u16, value: Value| Some((status, value.to_string().into_bytes()));
        let empty = || respond(409, json!({ "message": "Git Repository is empty." }));
        let given: Value = serde_json::from_slice(request.body).unwrap_or_default();
        let text = |name: &str| given[name].as_str().unwrap_or_default().to_string();
        if let Some(path) = request.address.strip_prefix(&format!("raw/{}/", self.name)) {
            let (commit, path) = path.split_once('/')?;
            let id = self.commits.get(commit)?.get(&url::decode(path))?;
            return Some((200, self.contents[id].clone()));
        }
        let path = request.address.strip_prefix(&format!("api/repos/{}", self.name))?;
        if request.method != "GET" && !is_known {
            return respond(403, json!({ "message": "Resource not accessible by personal access token" }));
        }
        let head = self.head.clone();
        match (request.method, path) {
            ("GET", "") => respond(200, json!({ "default_branch": "main", "archived": false })),
            ("GET", _) if head.is_none() => empty(),
            ("GET", path) if path.starts_with("/git/trees/") => {
                let (reference, everything) = match path["/git/trees/".len()..].split_once('?') {
                    Some((reference, _)) => (url::decode(reference), true),
                    None => (url::decode(&path["/git/trees/".len()..]), false),
                };
                // Folders go by the commit and their path.
                let (commit, folder) = reference.split_once(':').unwrap_or((&reference, ""));
                let is_branch = ["HEAD", "main"].contains(&commit) || (self.has_master && commit == "master");
                let commit = if is_branch { head? } else { commit.into() };
                let (mut tree, mut folders) = (Vec::new(), Vec::new());
                for (path, id) in self.commits.get(&commit)? {
                    let Some(path) = path.strip_prefix(folder) else { continue };
                    match path.split_once('/').filter(|_| !everything) {
                        None => tree.push(node(path, id, self.contents[id].len())),
                        Some((name, _)) if folders.contains(&name) => {}
                        Some((name, _)) => {
                            folders.push(name);
                            let id = format!("{commit}:{folder}{name}/");
                            tree.push(json!({ "path": name, "mode": "040000", "type": "tree", "sha": id }));
                        }
                    }
                }
                let is_cut = self.is_huge && everything && folder.is_empty();
                tree.truncate(if is_cut { 1 } else { tree.len() });
                respond(200, json!({ "sha": commit, "tree": tree, "truncated": is_cut }))
            }
            ("GET", "/git/ref/heads/main") => respond(200, json!({ "object": { "sha": head } })),
            ("GET", path) => {
                let commit = path.strip_prefix("/git/commits/")?;
                respond(200, json!({ "tree": { "sha": format!("tree of {commit}") } }))
            }
            ("PUT", path) => {
                let path = url::decode(path.strip_prefix("/contents/")?);
                assert!(head.is_none(), "only for the very first file");
                let id = self.keep(crate::base64::decode(&text("content")));
                self.commit(&text("message"), BTreeMap::from([(path, id)]));
                respond(201, json!({}))
            }
            ("POST", _) if head.is_none() => empty(),
            ("POST", "/git/blobs") => {
                let content = text("content");
                let content =
                    if given["encoding"] == "base64" { crate::base64::decode(&content) } else { content.into() };
                respond(201, json!({ "sha": self.keep(content) }))
            }
            ("POST", "/git/trees") => {
                let base = text("base_tree");
                let mut tree = self.commits.get(base.strip_prefix("tree of ")?)?.clone();
                for entry in given["tree"].as_array()? {
                    assert_eq!((&entry["mode"], &entry["type"]), (&json!("100644"), &json!("blob")));
                    tree.insert(entry["path"].as_str()?.into(), entry["sha"].as_str()?.into());
                }
                let id = format!("new tree {}", self.commits.len());
                self.commits.insert(id.clone(), tree);
                respond(201, json!({ "sha": id }))
            }
            ("POST", "/git/commits") => {
                let tree = self.commits.get(&text("tree"))?.clone();
                let id = format!("new commit of {} {}", given["parents"][0].as_str()?, text("tree"));
                self.commits.insert(id.clone(), tree);
                self.messages.push(text("message"));
                respond(201, json!({ "sha": id }))
            }
            ("PATCH", "/git/refs/heads/main") => {
                if self.races > 0 {
                    self.races -= 1;
                    let mut tree = self.commits[&head?].clone();
                    let mine = (format!("race-{}.txt", self.races), format!("race {}", self.races).into_bytes());
                    let (path, content) = self.rival.take().unwrap_or(mine);
                    let id = self.keep(content);
                    tree.insert(path, id);
                    self.messages.pop();
                    self.commit("Someone else was faster", tree);
                    return respond(422, json!({ "message": "Update is not a fast forward" }));
                }
                assert!(text("sha").starts_with(&format!("new commit of {} ", head?)), "not on top of the latest");
                self.head = Some(text("sha"));
                respond(200, json!({}))
            }
            _ => None,
        }
    }
}

pub fn github(http: &FakeHttp) -> GitHub<'_> {
    let mut github = GitHub::new(http);
    (github.api, github.raw, github.media) = ("api".into(), "raw".into(), "media".into());
    github.retry_delay = std::time::Duration::ZERO;
    github
}

pub fn node(path: &str, sha: &str, size: usize) -> serde_json::Value {
    json!({ "path": path, "mode": "100644", "type": "blob", "sha": sha, "size": size })
}

/// The id that git gives a file with this content.
pub fn sha(body: &[u8]) -> String {
    crate::hash::git_id(body)
}

/// Bytes that pass for an image, different for every `n`.
pub fn image(n: usize, size: usize) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend(format!("image {n} ").bytes().cycle().take(size - bytes.len()));
    bytes
}

/// The beginning of a real image of this size, different for every `n`.
pub fn picture(n: usize, width: u32, height: u32) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    bytes.extend(width.to_be_bytes());
    bytes.extend(height.to_be_bytes());
    bytes.extend(format!("picture {n} ").bytes().cycle().take(2000 - bytes.len()));
    bytes
}

/// A folder that disappears when the test ends.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new() -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        loop {
            let number = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("wallpaper-test-{}-{number}", std::process::id()));
            // Fails if a crashed run has left the folder behind.
            if std::fs::create_dir(&path).is_ok() {
                return TempDir(path);
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Every file below the folder, as relative paths with forward slashes.
    pub fn files(&self) -> HashSet<String> {
        fn walk(dir: &Path, root: &Path, out: &mut HashSet<String>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                if entry.path().is_dir() {
                    walk(&entry.path(), root, out);
                } else {
                    out.insert(entry.path().strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"));
                }
            }
        }
        let mut out = HashSet::new();
        walk(&self.0, &self.0, &mut out);
        out
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A desktop that only remembers what it was asked to do.
#[derive(Default)]
pub struct FakeSystem {
    /// Everything that was ever shown, on whatever monitor.
    pub shown: Mutex<Vec<(PathBuf, Mode)>>,
    /// How often something was to be shown, whether it worked or not.
    pub attempts: AtomicU32,
    /// The monitors that are on.
    pub monitors: Mutex<Vec<Monitor>>,
    /// What is on the monitors, by their ids.
    pub screens: Mutex<HashMap<String, PathBuf>>,
    /// What was last meant for all of them.
    pub common: Mutex<Option<PathBuf>>,
    pub clock: AtomicU64,
    /// Images whose name contains one of these can't be displayed.
    pub broken: Mutex<Vec<String>>,
    pub background: AtomicBool,
    pub startup: AtomicBool,
    pub announcements: AtomicU32,
    pub key: Mutex<Option<String>>,
}

impl System for FakeSystem {
    fn monitors(&self) -> Vec<Monitor> {
        let mut monitors = self.monitors.lock().unwrap().clone();
        for monitor in &mut monitors {
            monitor.shows = self.screens.lock().unwrap().get(&monitor.id).cloned().unwrap_or_default();
        }
        monitors
    }
    fn set_wallpaper(&self, image: &Path, mode: Mode, only: Option<&Monitor>) -> Result<()> {
        self.attempts.fetch_add(1, Ordering::Relaxed);
        assert!(
            !cfg!(windows) || !image.to_string_lossy().contains('/'),
            "Windows needs backslashes: {}",
            image.display()
        );
        if !image.is_file() || self.broken.lock().unwrap().iter().any(|text| image.to_string_lossy().contains(text)) {
            return Err(Error::new("Windows can't show this image."));
        }
        assert!(only.is_none() || mode != Mode::Span, "Windows would show it on all of them");
        if only.is_none() {
            *self.common.lock().unwrap() = Some(image.into());
        }
        for monitor in self.monitors().iter().filter(|monitor| only.is_none_or(|only| only.id == monitor.id)) {
            self.screens.lock().unwrap().insert(monitor.id.clone(), image.into());
        }
        self.shown.lock().unwrap().push((image.into(), mode));
        Ok(())
    }
    fn announce(&self) {
        self.announcements.fetch_add(1, Ordering::Relaxed);
    }
    fn background_running(&self) -> bool {
        self.background.load(Ordering::Relaxed)
    }
    fn start_background(&self) -> Result<()> {
        self.background.store(true, Ordering::Relaxed);
        Ok(())
    }
    fn stop_background(&self) {
        self.background.store(false, Ordering::Relaxed);
    }
    fn starts_with_windows(&self) -> bool {
        self.startup.load(Ordering::Relaxed)
    }
    fn set_starts_with_windows(&self, on: bool) -> Result<()> {
        self.startup.store(on, Ordering::Relaxed);
        Ok(())
    }
    fn open_window(&self) -> Result<()> {
        Ok(())
    }
    fn key(&self) -> Option<String> {
        self.key.lock().unwrap().clone()
    }
    fn set_key(&self, key: Option<&str>) -> Result<()> {
        *self.key.lock().unwrap() = key.map(String::from);
        Ok(())
    }
    fn now(&self) -> u64 {
        self.clock.load(Ordering::Relaxed)
    }
    fn time_text(&self, time: u64) -> String {
        format!("{:02}:{:02}", time / 3600 % 24, time / 60 % 60)
    }
}

/// A complete app without network, Windows or lasting files.
pub struct World {
    pub http: FakeHttp,
    pub system: FakeSystem,
    pub dir: TempDir,
}

impl World {
    pub fn new() -> Self {
        let world = World { http: FakeHttp::default(), system: FakeSystem::default(), dir: TempDir::new() };
        world.system.clock.store(1_000_000, Ordering::Relaxed);
        world
    }

    /// A fresh `App` each time, as if every call came from a new process.
    pub fn app(&self) -> App<'_> {
        let app = App {
            store: Store::new(self.dir.path().join("settings")),
            github: github(&self.http),
            system: &self.system,
            default_folder: self.dir.path().join("wallpapers"),
        };
        app.sign_in();
        app
    }

    /// Publishes a repository with `count` images named after it.
    pub fn publish(&self, name: &str, count: usize) {
        let short = name.replace('/', "-");
        let salt = name.len() * 1000;
        let files: Vec<_> = (0..count).map(|n| (format!("{short}-{n}.png"), image(salt + n, 2000))).collect();
        self.http.repo(name, &files.iter().map(|(path, body)| (path.as_str(), body.as_slice())).collect::<Vec<_>>());
    }

    pub fn add(&self, name: &str, count: usize) {
        self.publish(name, count);
        self.app().add(name, None, &|_| {}, &AtomicBool::new(false)).unwrap();
    }

    /// Publishes a repository with images of certain sizes: how many, what they are called, their
    /// width and their height.
    pub fn publish_pictures(&self, name: &str, kinds: &[(usize, &str, u32, u32)]) {
        let salt = name.len() * 1000;
        let of_kind = |(number, (count, kind, width, height)): (usize, &(usize, &str, u32, u32))| {
            let file = |n| (format!("{kind}-{n}.png"), picture(salt + number * 100 + n, *width, *height));
            (0..*count).map(file).collect::<Vec<_>>()
        };
        let files: Vec<_> = kinds.iter().enumerate().flat_map(of_kind).collect();
        self.http.repo(name, &files.iter().map(|(path, body)| (path.as_str(), body.as_slice())).collect::<Vec<_>>());
    }

    pub fn add_pictures(&self, name: &str, kinds: &[(usize, &str, u32, u32)]) {
        self.publish_pictures(name, kinds);
        self.app().add(name, None, &|_| {}, &AtomicBool::new(false)).unwrap();
    }

    /// Plugs in monitors, from left to right, and unplugs all others. Like Windows Server, this
    /// one doesn't remember what was on a monitor that comes back, and shows there what is on one
    /// that has stayed, or else what was meant for all.
    pub fn connect(&self, monitors: &[(&str, u32, u32)]) {
        let (mut list, mut left) = (Vec::new(), 0);
        for (id, width, height) in monitors {
            let size = Size { width: *width, height: *height };
            list.push(Monitor { id: id.to_string(), left, top: 0, size, shows: PathBuf::new() });
            left += width.cast_signed();
        }
        let before = std::mem::replace(&mut *self.system.monitors.lock().unwrap(), list.clone());
        let mut screens = self.system.screens.lock().unwrap();
        let stays = |monitor: &&Monitor| list.iter().any(|other| other.id == monitor.id);
        let of_another = before.iter().filter(stays).find_map(|monitor| screens.get(&monitor.id).cloned());
        let common = self.system.common.lock().unwrap().clone();
        for new in list.iter().filter(|monitor| before.iter().all(|other| other.id != monitor.id)) {
            let known = screens.contains_key(&new.id);
            let shows =
                if known { of_another.clone().or(common.clone()) } else { common.clone().or(of_another.clone()) };
            screens.insert(new.id.clone(), shows.unwrap_or_else(|| "none".into()));
        }
    }

    /// File names of what is on the monitors, from left to right.
    pub fn screens(&self) -> Vec<String> {
        let screens = self.system.screens.lock().unwrap();
        let name = |monitor: &Monitor| screens.get(&monitor.id)?.file_name()?.to_str().map(String::from);
        self.system.monitors.lock().unwrap().iter().map(|monitor| name(monitor).unwrap_or_default()).collect()
    }

    /// Publishes a repository with images in folders, at its default branch and at `main`.
    pub fn publish_folders(&self, name: &str) {
        let files: Vec<_> = ["nature/a.png", "nature/b.png", "city/c.png", "d.png"]
            .iter()
            .enumerate()
            .map(|(n, path)| (*path, image(n, 2000)))
            .collect();
        self.http.repo(name, &files.iter().map(|(path, body)| (*path, body.as_slice())).collect::<Vec<_>>());
        let tree: Vec<_> = files.iter().map(|(path, body)| node(path, &sha(body), body.len())).collect();
        let list = json!({ "sha": "c0ffee", "tree": tree }).to_string();
        self.http.reply(&format!("api/repos/{name}/git/trees/main?recursive=1"), 200, &[], list);
    }

    pub fn pass_time(&self, seconds: u64) {
        self.system.clock.fetch_add(seconds, Ordering::Relaxed);
    }

    /// What the slideshow believes to be on the monitors.
    pub fn current(&self) -> Vec<String> {
        self.app().state().rotation.current().iter().map(|(_, image)| image.clone()).collect()
    }

    /// File name and mode of the wallpaper that was shown last.
    pub fn desktop(&self) -> Option<(String, Mode)> {
        let shown = self.system.shown.lock().unwrap();
        shown.last().map(|(path, mode)| (path.file_name().unwrap().to_string_lossy().into_owned(), *mode))
    }
}
