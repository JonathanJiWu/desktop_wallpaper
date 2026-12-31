use std::io::{Cursor, Read};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;

use crate::source::Source;
use crate::{Error, Result, url};

/// The one network operation the app needs. Implemented with WinHTTP on Windows.
pub trait Http: Sync {
    /// Doesn't follow redirects, because it can't know who may see the headers.
    fn send(&self, request: &Request) -> Result<Response>;
}

/// Reads an address, with whatever key is right for that.
type Get<'g> = &'g dyn Fn(&str) -> Result<Response>;

pub struct Request<'a> {
    pub method: &'a str,
    pub address: &'a str,
    pub headers: &'a [(&'a str, &'a str)],
    pub body: &'a [u8],
}

pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Box<dyn Read>,
}

impl Response {
    fn header(&self, header: &str) -> Option<&str> {
        self.headers.iter().find(|(name, _)| name.eq_ignore_ascii_case(header)).map(|(_, value)| value.trim())
    }

    fn number(&self, header: &str) -> Option<u64> {
        self.header(header)?.parse().ok()
    }

    pub(crate) fn bytes(mut self) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.body.read_to_end(&mut bytes).map_err(|error| Error::Offline(error.to_string()))?;
        Ok(bytes)
    }
}

/// An image in a repository.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteImage {
    pub path: String,
    pub sha: String,
    pub size: u64,
}

/// The images of a repository at one commit.
#[derive(Debug, Clone, PartialEq)]
pub struct Listing {
    pub commit: String,
    pub images: Vec<RemoteImage>,
}

/// An image about to be downloaded, with the size it must turn out to have.
pub struct Download {
    pub size: u64,
    pub body: Box<dyn Read>,
}

/// A search result.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Repo {
    pub name: String,
    pub about: String,
    pub stars: u64,
    pub megabytes: u64,
}

pub struct GitHub<'a> {
    http: &'a dyn Http,
    pub api: String,
    pub raw: String,
    pub media: String,
    /// From the environment. It can also open private repositories.
    pub token: Option<String>,
    /// For adding files to the user's own repository. Reading with it is allowed more often.
    key: Mutex<Option<String>>,
    /// Set once GitHub has refused the key, perhaps because it has expired. Public repositories can
    /// be read without it.
    key_refused: AtomicBool,
    pub retry_delay: Duration,
}

impl<'a> GitHub<'a> {
    pub fn new(http: &'a dyn Http) -> Self {
        GitHub {
            http,
            api: "https://api.github.com".into(),
            raw: "https://raw.githubusercontent.com".into(),
            media: "https://media.githubusercontent.com/media".into(),
            token: None,
            key: Mutex::default(),
            key_refused: AtomicBool::new(false),
            retry_delay: Duration::from_secs(1),
        }
    }

    /// The key for changing something: the one that was given for that, or else that of the
    /// environment.
    pub fn key(&self) -> Option<String> {
        self.key.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone().or_else(|| self.token.clone())
    }

    pub fn set_key(&self, key: Option<String>) {
        *self.key.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = key;
        self.key_refused.store(false, Ordering::Relaxed);
    }

    /// Finds the images without downloading anything else: one request returns the names, sizes
    /// and content ids of every file.
    pub fn list_images(&self, source: &Source) -> Result<Listing> {
        let (commit, nodes) =
            self.list(source, source.branch.as_deref().unwrap_or("HEAD"), &|address| self.get(address))?;
        Ok(Listing { commit, images: images_of(source, nodes)? })
    }

    /// Everything in a repository, or at least in the folder of the source and on the way there, and
    /// the commit that `reference` stands for.
    pub(crate) fn list(&self, source: &Source, reference: &str, get: Get) -> Result<(String, Vec<Node>)> {
        let mut nodes = Vec::new();
        let commit = self.collect(source, reference, "", get, &mut nodes)?;
        Ok((commit, nodes))
    }

    /// The same with a single request. GitHub cuts off very long listings. If this was one, the
    /// second value is false.
    pub fn glance(&self, source: &Source) -> Result<(Listing, bool)> {
        let reference = source.branch.as_deref().unwrap_or("HEAD");
        let Tree { sha, tree, truncated } = self.tree(source, reference, true, &|address| self.get(address))?;
        let too_large = |_| Error::new(format!("{} is too large for a preview.", source.name()));
        let images = images_of(source, tree);
        let images = if truncated { images.map_err(too_large)? } else { images? };
        Ok((Listing { commit: sha, images }, !truncated))
    }

    /// Gathers everything below `reference` and returns the commit it stands for. GitHub cuts off
    /// very long listings; those are fetched again one folder at a time.
    fn collect(
        &self,
        source: &Source,
        reference: &str,
        prefix: &str,
        get: Get,
        nodes: &mut Vec<Node>,
    ) -> Result<String> {
        let mut tree = self.tree(source, reference, true, get)?;
        let truncated = tree.truncated;
        if truncated {
            tree = self.tree(source, reference, false, get)?;
        }
        for mut node in tree.tree {
            node.path = format!("{prefix}{}", node.path);
            if truncated && node.kind == "tree" && on_the_way(&node.path, &source.folder) {
                self.collect(source, &node.sha, &format!("{}/", node.path), get, nodes)?;
            }
            nodes.push(node);
        }
        Ok(tree.sha)
    }

    fn tree(&self, source: &Source, reference: &str, recursive: bool, get: Get) -> Result<Tree> {
        let Source { owner, repo, .. } = source;
        let query = if recursive { "?recursive=1" } else { "" };
        let address = format!("{}/repos/{owner}/{repo}/git/trees/{}{query}", self.api, url::encode(reference));
        let response = get(&address)?;
        let what = match &source.branch {
            Some(branch) => format!("Branch \"{branch}\" of {owner}/{repo}"),
            None => format!("{owner}/{repo}"),
        };
        match response.status {
            200 => parse(response),
            404 => Err(Error::new(format!("{what} wasn't found on GitHub. It may be private, renamed or misspelled."))),
            409 => Err(Error::new(format!("{what} is empty."))),
            status => Err(unexpected(status)),
        }
    }

    /// Starts downloading an image, following the pointer if the repository keeps it in Git LFS.
    pub fn open(&self, source: &Source, commit: &str, image: &RemoteImage) -> Result<Download> {
        let path = format!("{}/{}/{commit}/{}", source.owner, source.repo, url::encode_path(&image.path));
        let response = self.get_file(&format!("{}/{path}", self.raw))?;
        if image.size > MAX_LFS_POINTER {
            return Ok(Download { size: image.size, body: response.body });
        }
        let content = response.bytes()?;
        match lfs_size(&content) {
            Some(size) => Ok(Download { size, body: self.get_file(&format!("{}/{path}", self.media))?.body }),
            None => Ok(Download { size: image.size, body: Box::new(Cursor::new(content)) }),
        }
    }

    /// Finds public wallpaper repositories, most popular first. Programs that have to do with
    /// wallpapers are more popular than wallpapers; what sets collections apart is their size,
    /// given in kilobytes.
    pub fn search(&self, words: &str) -> Result<Vec<Repo>> {
        let query = match (words.trim(), Source::parse(words)) {
            ("", _) => "wallpapers in:name size:>20000".into(),
            (_, Ok(Source { owner, repo, .. })) => format!("repo:{owner}/{repo} fork:true"),
            (words, _) => format!("{words} wallpapers size:>5000"),
        };
        let query = url::encode(&query);
        let address = format!("{}/search/repositories?q={query}&sort=stars&order=desc&per_page=50", self.api);
        let response = self.get(&address)?;
        match response.status {
            200 => {}
            // How GitHub says that there is no such repository.
            422 => return Ok(Vec::new()),
            status => return Err(unexpected(status)),
        }
        let found: Found = parse(response)?;
        let to_repo = |item: FoundRepo| Repo {
            name: item.full_name,
            about: item.description.unwrap_or_default(),
            stars: item.stargazers_count,
            megabytes: item.size.div_ceil(1024),
        };
        Ok(found.items.into_iter().map(to_repo).collect())
    }

    fn get_file(&self, address: &str) -> Result<Response> {
        let response = self.get(address)?;
        if response.status == 200 { Ok(response) } else { Err(unexpected(response.status)) }
    }

    /// Reads something. A key that isn't good any more doesn't keep anyone from what is public.
    fn get(&self, address: &str) -> Result<Response> {
        let is_good = !self.key_refused.load(Ordering::Relaxed);
        let key = if self.token.is_none() && is_good { self.key() } else { None };
        let send = |key: Option<&str>| self.send("GET", address, key, &[]);
        if key.is_none() {
            return send(self.token.as_deref());
        }
        let response = send(key.as_deref())?;
        match response.status {
            401 => {
                self.key_refused.store(true, Ordering::Relaxed);
                send(None)
            }
            // Some organizations don't accept every kind of key, even for what everyone can read, and
            // where the files are, a key that isn't good any more leads to a 404.
            403 | 404 => Ok(send(None).ok().filter(|other| other.status == 200).unwrap_or(response)),
            _ => Ok(response),
        }
    }

    /// Sends a request and follows it to wherever GitHub sends it, for example because a repository
    /// has another name by now. The key is only for GitHub itself.
    pub(crate) fn send(&self, method: &str, address: &str, key: Option<&str>, body: &[u8]) -> Result<Response> {
        let mut address = address.to_string();
        for _ in 0..5 {
            let is_ours = [&self.api, &self.raw, &self.media]
                .into_iter()
                .any(|base| address.strip_prefix(base.as_str()).is_some_and(|rest| rest.starts_with('/')));
            let response = self.send_to(method, &address, key.filter(|_| is_ours), body)?;
            let next = match response.status {
                301 | 302 | 307 | 308 => response.header("Location").and_then(|next| join(&address, next)),
                _ => return Ok(response),
            };
            address = next.ok_or_else(|| Error::new("GitHub sent an answer that makes no sense. Try again later."))?;
        }
        Err(Error::new("GitHub sends the program round in circles. Try again later."))
    }

    /// Sends a request to one address, trying again a moment later if GitHub or the connection
    /// hiccups.
    fn send_to(&self, method: &str, address: &str, key: Option<&str>, body: &[u8]) -> Result<Response> {
        let bearer = key.map(|key| format!("Bearer {key}"));
        let headers: Vec<_> = bearer.iter().map(|value| ("Authorization", value.as_str())).collect();
        let request = Request { method, address, headers: &headers, body };
        for delay in [1, 2] {
            match self.http.send(&request) {
                Ok(response) if response.status < 500 => return check_rate_limit(response),
                Ok(_) | Err(Error::Offline(_)) => std::thread::sleep(self.retry_delay * delay),
                Err(error) => return Err(error),
            }
        }
        check_rate_limit(self.http.send(&request)?)
    }
}

/// The address that a redirect leads to. None if it makes no sense, or if it is less secure.
fn join(address: &str, next: &str) -> Option<String> {
    let next = match next.strip_prefix('/') {
        Some(path) => {
            let (scheme, rest) = address.split_once("://")?;
            format!("{scheme}://{}/{path}", rest.split('/').next()?)
        }
        None => next.into(),
    };
    (next.starts_with("https://") || !address.starts_with("https://")).then_some(next)
}

/// The images that a collection consists of.
fn images_of(source: &Source, mut nodes: Vec<Node>) -> Result<Vec<RemoteImage>> {
    let prefix = if source.folder.is_empty() { String::new() } else { format!("{}/", source.folder) };
    nodes.retain(|node| node.path.starts_with(&prefix));
    if nodes.is_empty() && !prefix.is_empty() {
        return Err(Error::new(format!("{}/{} has no folder \"{}\".", source.owner, source.repo, source.folder)));
    }
    let images: Vec<_> = nodes
        .into_iter()
        .filter(|node| node.kind == "blob" && node.mode != SYMLINK && is_wallpaper(&node.path[prefix.len()..]))
        .map(|node| RemoteImage { path: node.path, sha: node.sha, size: node.size })
        .collect();
    if images.is_empty() {
        return Err(Error::new(format!("No JPG, PNG, BMP or WebP images were found in {}.", source.name())));
    }
    Ok(images)
}

const SYMLINK: &str = "120000";

#[derive(Deserialize)]
struct Tree {
    sha: String,
    #[serde(default)]
    tree: Vec<Node>,
    #[serde(default)]
    truncated: bool,
}

#[derive(Deserialize)]
pub(crate) struct Node {
    pub path: String,
    mode: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub sha: String,
    #[serde(default)]
    size: u64,
}

#[derive(Deserialize)]
struct Found {
    items: Vec<FoundRepo>,
}

#[derive(Deserialize)]
struct FoundRepo {
    full_name: String,
    description: Option<String>,
    stargazers_count: u64,
    /// In kilobytes.
    size: u64,
}

pub(crate) fn parse<T: serde::de::DeserializeOwned>(response: Response) -> Result<T> {
    let bytes = response.bytes()?;
    serde_json::from_slice(&bytes)
        .map_err(|_| Error::new("GitHub sent an answer that makes no sense. Try again later."))
}

/// GitHub limits how much someone may ask in an hour, and also how much at a time.
fn check_rate_limit(mut response: Response) -> Result<Response> {
    let used_up = response.number("X-RateLimit-Remaining") == Some(0);
    let retry_after = response.number("Retry-After");
    let is_limit = match response.status {
        429 => true,
        403 if used_up || retry_after.is_some() => true,
        // It may still be one, but then only the text says so.
        403 => {
            let mut content = Vec::new();
            response.body.read_to_end(&mut content).map_err(|error| Error::Offline(error.to_string()))?;
            let is_limit = String::from_utf8_lossy(&content).contains("rate limit");
            response.body = Box::new(Cursor::new(content));
            is_limit
        }
        _ => false,
    };
    if !is_limit {
        return Ok(response);
    }
    let until_reset = || {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        Some(response.number("X-RateLimit-Reset")?.saturating_sub(now))
    };
    // If GitHub doesn't say for how long, it wants a break of at least a minute.
    let seconds = retry_after.or_else(|| if used_up { until_reset() } else { Some(60) });
    Err(Error::RateLimited { minutes: seconds.map(|seconds| seconds.div_ceil(60).max(1)) })
}

fn unexpected(status: u16) -> Error {
    Error::new(match status {
        401 => "GitHub rejected the access token in WALLPAPER_GITHUB_TOKEN.".into(),
        404 => "The file wasn't found on GitHub.".into(),
        500.. => format!("GitHub is having trouble (HTTP {status}). Try again later."),
        _ => format!("GitHub refused the request (HTTP {status})."),
    })
}

/// Whether listing `path` can turn up anything inside `folder`.
fn on_the_way(path: &str, folder: &str) -> bool {
    let inside = |inner: &str, outer: &str| inner.strip_prefix(outer).is_some_and(|rest| rest.starts_with('/'));
    folder.is_empty() || path == folder || inside(path, folder) || inside(folder, path)
}

/// Pointer files are a few short lines; real images are never this small.
pub(crate) const MAX_LFS_POINTER: u64 = 1024;

/// The size of the real file, if this is a Git LFS pointer.
fn lfs_size(content: &[u8]) -> Option<u64> {
    let text = std::str::from_utf8(content).ok()?;
    text.starts_with("version https://git-lfs.github.com/spec/").then_some(())?;
    text.lines().find_map(|line| line.strip_prefix("size "))?.trim().parse().ok()
}

/// Whether a file in a repository should become a wallpaper, judging by its name. Names starting
/// with a dot are for the repository's own upkeep (`.github/banner.png`).
pub fn is_wallpaper(path: &str) -> bool {
    let supported =
        |extension: &str| ["jpg", "jpeg", "png", "bmp", "webp"].contains(&extension.to_lowercase().as_str());
    path.rsplit_once('.').is_some_and(|(_, extension)| supported(extension))
        && !path.split('/').any(|part| part.starts_with('.'))
}

/// Whether the first bytes of a file are those of an image Windows can show.
pub fn looks_like_image(start: &[u8]) -> bool {
    start.starts_with(b"\xFF\xD8\xFF")
        || start.starts_with(b"\x89PNG\r\n\x1a\n")
        || start.starts_with(b"BM")
        || (start.starts_with(b"RIFF") && start.get(8..12) == Some(b"WEBP"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::testing::{FakeHttp, github, image, node};

    const TREE: &str = "api/repos/octo/walls/git/trees/HEAD?recursive=1";

    fn walls() -> Source {
        Source::parse("octo/walls").unwrap()
    }

    fn paths(listing: &Listing) -> Vec<&str> {
        listing.images.iter().map(|image| image.path.as_str()).collect()
    }

    fn error_for(status: u16, headers: &[(&str, &str)]) -> Error {
        let http = FakeHttp::default();
        http.reply(TREE, status, headers, "{}");
        github(&http).list_images(&walls()).unwrap_err()
    }

    #[test]
    fn lists_images_in_the_root_and_in_folders_and_nothing_else() {
        let http = FakeHttp::default();
        let mut tree: Vec<_> = [
            "a.jpg",
            "README.md",
            "logo.svg",
            "video.mp4",
            "deep/er/b.PNG",
            "deep/c.jpeg",
            "d.bmp",
            "e.webp",
            ".github/banner.png",
            "docs/.cache/x.png",
            ".hidden.jpg",
            "jpg",
            "photo.jpg.txt",
        ]
        .iter()
        .map(|path| node(path, &format!("sha of {path}"), 5000))
        .collect();
        tree.push(json!({ "path": "deep", "mode": "040000", "type": "tree", "sha": "t" }));
        tree.push(json!({ "path": "sub.jpg", "mode": "160000", "type": "commit", "sha": "s" }));
        tree.push(json!({ "path": "link.jpg", "mode": "120000", "type": "blob", "sha": "l", "size": 9 }));
        http.reply(TREE, 200, &[], json!({ "sha": "abc", "tree": tree, "truncated": false }).to_string());

        let listing = github(&http).list_images(&walls()).unwrap();
        assert_eq!(paths(&listing), ["a.jpg", "deep/er/b.PNG", "deep/c.jpeg", "d.bmp", "e.webp"]);
        assert_eq!(listing.commit, "abc");
        assert_eq!(listing.images[0], RemoteImage { path: "a.jpg".into(), sha: "sha of a.jpg".into(), size: 5000 });
        assert_eq!(http.requests.lock().unwrap().len(), 1, "one request per listing");
    }

    #[test]
    fn a_folder_link_lists_only_that_folder() {
        let http = FakeHttp::default();
        let tree = ["nature/a.jpg", "nature/deep/b.jpg", "nature2/c.jpg", "d.jpg"].map(|path| node(path, path, 5000));
        let address = "api/repos/octo/walls/git/trees/my%2Fdev?recursive=1";
        http.reply(address, 200, &[], json!({ "sha": "abc", "tree": tree }).to_string());
        let source = Source { branch: Some("my/dev".into()), folder: "nature".into(), ..walls() };
        assert_eq!(paths(&github(&http).list_images(&source).unwrap()), ["nature/a.jpg", "nature/deep/b.jpg"]);
    }

    #[test]
    fn a_listing_github_cuts_short_is_completed_folder_by_folder() {
        let http = FakeHttp::default();
        let folder = |path: &str, sha: &str| json!({ "path": path, "mode": "040000", "type": "tree", "sha": sha });
        let list = |sha: &str, tree: Vec<serde_json::Value>, truncated: bool| {
            json!({ "sha": sha, "tree": tree, "truncated": truncated }).to_string()
        };
        http.reply(TREE, 200, &[], list("commit", vec![node("a.jpg", "a", 5000)], true));
        let root = vec![node("a.jpg", "a", 5000), folder("x", "xx"), folder("y", "yy")];
        http.reply("api/repos/octo/walls/git/trees/HEAD", 200, &[], list("commit", root, false));
        let x = vec![node("b.jpg", "b", 5000), node("z/c.jpg", "c", 5000)];
        http.reply("api/repos/octo/walls/git/trees/xx?recursive=1", 200, &[], list("xx", x, false));
        http.reply(
            "api/repos/octo/walls/git/trees/yy?recursive=1",
            200,
            &[],
            list("yy", vec![node("d.jpg", "d", 1)], false),
        );

        let listing = github(&http).list_images(&walls()).unwrap();
        assert_eq!(paths(&listing), ["a.jpg", "x/b.jpg", "x/z/c.jpg", "y/d.jpg"]);
        assert_eq!(listing.commit, "commit");

        http.requests.lock().unwrap().clear();
        let source = Source { folder: "x/z".into(), ..walls() };
        assert_eq!(paths(&github(&http).list_images(&source).unwrap()), ["x/z/c.jpg"]);
        assert_eq!(http.requests_containing("/yy"), 0, "folders outside the wanted one are skipped");
    }

    #[test]
    fn a_repository_without_images_is_an_error_that_says_so() {
        let http = FakeHttp::default();
        http.reply(TREE, 200, &[], json!({ "sha": "abc", "tree": [node("src/main.c", "x", 1)] }).to_string());
        let message = |source: &Source| github(&http).list_images(source).unwrap_err().to_string();
        assert!(message(&walls()).contains("No JPG, PNG, BMP or WebP images"), "{}", message(&walls()));
        assert!(message(&Source { folder: "nope".into(), ..walls() }).contains("no folder \"nope\""));
    }

    #[test]
    fn explains_why_a_repository_cannot_be_read() {
        assert!(error_for(404, &[]).to_string().contains("octo/walls wasn't found"));
        assert!(error_for(404, &[]).to_string().contains("private"));
        assert!(error_for(409, &[]).to_string().contains("empty"));
        assert!(error_for(451, &[]).to_string().contains("451"));
        assert!(error_for(401, &[]).to_string().contains("token"));
        assert!(error_for(403, &[]).to_string().contains("403"));
        assert!(error_for(503, &[]).to_string().contains("503"));
    }

    #[test]
    fn says_when_the_rate_limit_ends() {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let reset = (now + 14 * 60 + 30).to_string();
        let headers = [("X-RateLimit-Remaining", "0"), ("X-RateLimit-Reset", reset.as_str())];
        assert_eq!(error_for(403, &headers), Error::RateLimited { minutes: Some(15) });
        assert_eq!(error_for(429, &headers), Error::RateLimited { minutes: Some(15) });
        assert_eq!(error_for(429, &[("Retry-After", "60")]), Error::RateLimited { minutes: Some(1) });
        // Too much at a time, though the hour has plenty left.
        let headers = [("X-RateLimit-Remaining", "4000"), ("X-RateLimit-Reset", reset.as_str())];
        assert_eq!(error_for(429, &headers), Error::RateLimited { minutes: Some(1) });
    }

    #[test]
    fn a_limit_may_be_mentioned_only_in_words() {
        let refused =
            |text: &str| Response { status: 403, headers: vec![], body: Box::new(Cursor::new(text.to_string())) };
        let limit = r#"{ "message": "You have exceeded a secondary rate limit. Please wait a few minutes." }"#;
        assert_eq!(check_rate_limit(refused(limit)).err(), Some(Error::RateLimited { minutes: Some(1) }));
        let other = r#"{ "message": "Resource not accessible by personal access token" }"#;
        assert_eq!(check_rate_limit(refused(other)).unwrap().bytes().unwrap(), other.as_bytes());
    }

    #[test]
    fn brief_hiccups_are_retried_but_a_dead_connection_is_reported() {
        let http = FakeHttp::default();
        http.reply(TREE, 502, &[], "");
        http.offline(TREE);
        http.reply(TREE, 200, &[], json!({ "sha": "abc", "tree": [node("a.jpg", "a", 1)] }).to_string());
        assert_eq!(paths(&github(&http).list_images(&walls()).unwrap()), ["a.jpg"]);

        let http = FakeHttp::default();
        http.offline(TREE);
        assert!(matches!(github(&http).list_images(&walls()), Err(Error::Offline(_))));
        assert_eq!(http.requests.lock().unwrap().len(), 3);
    }

    #[test]
    fn downloads_the_exact_commit_and_escapes_file_names() {
        let http = FakeHttp::default();
        http.reply("raw/octo/walls/abc/my%20pics/50%25%20%231.png", 200, &[], image(1, 3000));
        let wanted = RemoteImage { path: "my pics/50% #1.png".into(), sha: "x".into(), size: 3000 };
        let mut download = github(&http).open(&walls(), "abc", &wanted).unwrap();
        let mut body = Vec::new();
        download.body.read_to_end(&mut body).unwrap();
        assert_eq!((download.size, body), (3000, image(1, 3000)));
    }

    #[test]
    fn follows_git_lfs_pointers_to_the_real_image() {
        let http = FakeHttp::default();
        let pointer =
            "version https://git-lfs.github.com/spec/v1\noid sha256:4d7a214614ab2935c943f9e0ff69d22e\nsize 9000\n";
        http.reply("raw/octo/walls/abc/a.png", 200, &[], pointer);
        http.reply("media/octo/walls/abc/a.png", 200, &[], image(1, 9000));
        let wanted = RemoteImage { path: "a.png".into(), sha: "x".into(), size: pointer.len() as u64 };
        let mut download = github(&http).open(&walls(), "abc", &wanted).unwrap();
        let mut body = Vec::new();
        download.body.read_to_end(&mut body).unwrap();
        assert_eq!((download.size, body), (9000, image(1, 9000)));
    }

    #[test]
    fn a_tiny_image_is_not_mistaken_for_a_pointer() {
        let http = FakeHttp::default();
        http.reply("raw/octo/walls/abc/a.png", 200, &[], image(1, 200));
        let wanted = RemoteImage { path: "a.png".into(), sha: "x".into(), size: 200 };
        let mut download = github(&http).open(&walls(), "abc", &wanted).unwrap();
        let mut body = Vec::new();
        download.body.read_to_end(&mut body).unwrap();
        assert_eq!((download.size, body), (200, image(1, 200)));
    }

    #[test]
    fn the_token_is_sent_only_if_there_is_one() {
        let http = FakeHttp::default();
        http.reply(TREE, 200, &[], json!({ "sha": "abc", "tree": [node("a.jpg", "a", 1)] }).to_string());
        github(&http).list_images(&walls()).unwrap();
        assert!(!http.sent_headers.lock().unwrap().iter().any(|(name, _)| name == "Authorization"));
        GitHub { token: Some("secret".into()), ..github(&http) }.list_images(&walls()).unwrap();
        assert!(http.sent_headers.lock().unwrap().contains(&("Authorization".into(), "Bearer secret".into())));
    }

    #[test]
    fn a_key_is_used_for_reading_too_until_github_refuses_it() {
        let http = FakeHttp::default();
        http.repo("octo/walls", &[("a.png", &image(1, 2000))]);
        let github = github(&http);
        github.set_key(Some("key".into()));
        let sent = || std::mem::take(&mut *http.sent_headers.lock().unwrap()).into_iter().map(|(_, value)| value);
        github.list_images(&walls()).unwrap();
        assert_eq!(sent().collect::<Vec<_>>(), ["Bearer key"], "because it is allowed more often");

        // It has expired, but anyone can see this repository.
        http.reply_once(TREE, 401, &[], "");
        github.list_images(&walls()).unwrap();
        assert_eq!((sent().count(), http.requests_containing(TREE)), (1, 3), "once with it, once without");
        github.list_images(&walls()).unwrap();
        assert_eq!((sent().count(), http.requests_containing(TREE)), (0, 4), "that is enough");
        github.set_key(Some("new key".into()));
        github.list_images(&walls()).unwrap();
        assert_eq!(sent().collect::<Vec<_>>(), ["Bearer new key"]);
    }

    #[test]
    fn a_key_that_an_organization_does_not_want_is_left_out() {
        let http = FakeHttp::default();
        http.repo("octo/walls", &[("a.png", &image(1, 2000))]);
        let github = github(&http);
        github.set_key(Some("key".into()));
        let sent = || std::mem::take(&mut *http.sent_headers.lock().unwrap()).len();
        for _ in 0..2 {
            http.reply_once(TREE, 403, &[], r#"{ "message": "octo forbids access via a fine-grained key" }"#);
            github.list_images(&walls()).unwrap();
            assert_eq!((sent(), http.requests.lock().unwrap().drain(..).count()), (1, 2), "elsewhere it is good");
        }
    }

    #[test]
    fn what_github_says_to_the_key_counts_unless_there_is_more_without_it() {
        let http = FakeHttp::default();
        let github = github(&http);
        github.set_key(Some("key".into()));
        let used_up = [("X-RateLimit-Remaining", "0"), ("X-RateLimit-Reset", "0")];
        for status in [403, 404] {
            http.reply_once(TREE, status, &[], "{}");
            http.reply_once(TREE, 403, &used_up, "");
            let error = github.list_images(&walls()).unwrap_err().to_string();
            let expected = if status == 404 { "wasn't found" } else { "HTTP 403" };
            assert!(error.contains(expected), "not that a limit is used up: {error}");
        }
    }

    #[test]
    fn it_goes_where_github_sends_it_but_takes_the_key_only_to_github() {
        let http = FakeHttp::default();
        let github = github(&http);
        http.reply("POST api/repos/old/name", 307, &[("Location", "api/repositories/7")], "");
        http.reply("POST api/repositories/7", 301, &[("location", "apical/7")], "");
        http.reply("POST apical/7", 201, &[], "done");
        let response = github.send("POST", "api/repos/old/name", Some("key"), b"content").unwrap();
        assert_eq!((response.status, response.bytes().unwrap().as_slice()), (201, b"done".as_slice()));
        assert_eq!(*http.sent_bodies.lock().unwrap(), [b"content"; 3]);
        assert_eq!(http.sent_headers.lock().unwrap().len(), 2, "not to the last one");

        http.reply("api/circle", 302, &[("Location", "api/circle")], "");
        assert!(github.send("GET", "api/circle", None, &[]).err().unwrap().to_string().contains("circles"));
        http.reply("api/nowhere", 302, &[], "");
        assert!(github.send("GET", "api/nowhere", None, &[]).err().unwrap().to_string().contains("no sense"));
    }

    #[test]
    fn redirects_can_be_short_but_not_less_secure() {
        let joined = |next: &str| join("https://api.github.com/repos/a/b?c", next);
        assert_eq!(joined("/repositories/7").as_deref(), Some("https://api.github.com/repositories/7"));
        assert_eq!(joined("https://github.com/x").as_deref(), Some("https://github.com/x"));
        assert_eq!(joined("http://api.github.com/x"), None);
        assert_eq!(join("http://127.0.0.1:80/a", "/b").as_deref(), Some("http://127.0.0.1:80/b"));
    }

    #[test]
    fn the_token_of_the_environment_comes_first_for_reading_and_last_for_writing() {
        let http = FakeHttp::default();
        http.repo("octo/walls", &[("a.png", &image(1, 2000))]);
        let github = GitHub { token: Some("token".into()), ..github(&http) };
        assert_eq!(github.key().as_deref(), Some("token"));
        github.set_key(Some("key".into()));
        assert_eq!(github.key().as_deref(), Some("key"));
        github.list_images(&walls()).unwrap();
        assert_eq!(http.sent_headers.lock().unwrap()[0].1, "Bearer token", "it may open private repositories");
    }

    #[test]
    fn search_finds_repositories() {
        let http = FakeHttp::default();
        let items = json!({ "items": [
            { "full_name": "octo/walls", "description": "Nice walls", "stargazers_count": 1200, "size": 350000 },
            { "full_name": "cat/pics", "description": null, "stargazers_count": 3, "size": 10 },
        ]});
        http.reply(
            "api/search/repositories?q=blue%20sky%20wallpapers%20size%3A%3E5000&sort=stars&order=desc&per_page=50",
            200,
            &[],
            items.to_string(),
        );
        assert_eq!(
            github(&http).search(" blue sky ").unwrap(),
            [
                Repo { name: "octo/walls".into(), about: "Nice walls".into(), stars: 1200, megabytes: 342 },
                Repo { name: "cat/pics".into(), about: String::new(), stars: 3, megabytes: 1 },
            ]
        );
    }

    #[test]
    fn a_search_without_words_shows_popular_collections_and_a_link_finds_that_repository() {
        let http = FakeHttp::default();
        for words in ["", "https://github.com/octo/walls/tree/main/x"] {
            let _ = github(&http).search(words);
        }
        let requests = http.requests.lock().unwrap();
        assert!(requests[0].contains("?q=wallpapers%20in%3Aname%20size%3A%3E20000&"), "{}", requests[0]);
        assert!(requests[1].contains("?q=repo%3Aocto%2Fwalls%20fork%3Atrue&"), "{}", requests[1]);
    }

    #[test]
    fn searching_for_a_repository_that_does_not_exist_finds_nothing() {
        let http = FakeHttp::default();
        let address = "api/search/repositories?q=repo%3Aocto%2Fnone%20fork%3Atrue&sort=stars&order=desc&per_page=50";
        http.reply(address, 422, &[], r#"{"message":"Validation Failed"}"#);
        assert_eq!(github(&http).search("octo/none"), Ok(vec![]));
    }

    #[test]
    fn recognises_images_by_content() {
        for start in [&b"\xFF\xD8\xFF\xE0"[..], b"\x89PNG\r\n\x1a\n..", b"BM6\0", b"RIFF\x10\0\0\0WEBPVP8 "] {
            assert!(looks_like_image(start), "{start:?}");
        }
        for start in
            [&b""[..], b"<!DOCTYPE html>", b"version https://git-lfs", b"RIFF\x10\0\0\0WAVE", b"404: Not Found"]
        {
            assert!(!looks_like_image(start), "{start:?}");
        }
    }
}
