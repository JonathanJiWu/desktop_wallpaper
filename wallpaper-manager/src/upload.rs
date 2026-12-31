//! Adds files to the user's own repository.

use std::collections::{HashMap, HashSet};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::github::{GitHub, Response, is_wallpaper, parse};
use crate::hash::git_id;
use crate::names::unique_local_path;
use crate::source::Source;
use crate::{Error, Result, base64, url};

/// GitHub takes no larger files.
const LARGEST: usize = 100 << 20;

/// What to do when GitHub wants a break of so many minutes, which it does if there are many new files at
/// a time: wait for that long, or fail.
pub type Wait<'a> = &'a dyn Fn(u64) -> Result<()>;

/// Files on their way into a repository. They get there together with every commit.
pub struct Upload<'a> {
    github: &'a GitHub<'a>,
    source: &'a Source,
    wait: Wait<'a>,
    key: String,
    branch: String,
    /// Where the images are that the repository has, by the ids of their contents.
    known: HashMap<String, String>,
    /// What is in the folder, in lower case, because Windows wouldn't tell "Sky" from "sky".
    taken: HashSet<String>,
    /// The paths and ids of the new files.
    entries: Vec<(String, String)>,
    is_empty: bool,
}

#[derive(Deserialize)]
struct About {
    default_branch: String,
    #[serde(default)]
    archived: bool,
}

#[derive(Deserialize)]
struct Files {
    tree: Vec<File>,
}

#[derive(Deserialize)]
struct File {
    path: String,
    #[serde(rename = "type")]
    kind: String,
    sha: String,
}

#[derive(Deserialize)]
struct Object {
    sha: String,
}

#[derive(Deserialize)]
struct Reference {
    object: Object,
}

#[derive(Deserialize)]
struct Commit {
    tree: Object,
}

impl<'a> GitHub<'a> {
    /// Begins to add files to a repository. Fails if there is no key for it, but whether the key is
    /// good for more than reading shows only with the first file.
    pub fn upload(&'a self, source: &'a Source, wait: Wait<'a>) -> Result<Upload<'a>> {
        let key = self.key().ok_or_else(|| Error::new(format!("There is no key for {} yet.", source.name())))?;
        self.upload_with(key, source, wait)
    }

    /// The same with a key that isn't necessarily the one that is kept.
    pub fn upload_with(&'a self, key: String, source: &'a Source, wait: Wait<'a>) -> Result<Upload<'a>> {
        let mut upload = Upload {
            github: self,
            source,
            wait,
            key,
            branch: String::new(),
            known: HashMap::new(),
            taken: HashSet::new(),
            entries: Vec::new(),
            is_empty: false,
        };
        let response = upload.send("GET", "", None)?;
        if response.status == 404 {
            let name = format!("{}/{}", source.owner, source.repo);
            return Err(Error::new(format!("{name} wasn't found on GitHub, or the key gives no access to it.")));
        }
        let about: About = parse(upload.accept(response)?)?;
        if about.archived {
            return Err(Error::new(format!("{} is archived, so nothing can be added to it.", source.name())));
        }
        upload.branch = source.branch.clone().unwrap_or(about.default_branch);

        let address = format!("/git/trees/{}?recursive=1", url::encode(&upload.branch));
        let response = upload.send("GET", &address, None)?;
        match response.status {
            200 => {}
            409 => {
                upload.is_empty = true;
                return Ok(upload);
            }
            _ => return Err(upload.refusal(response)),
        }
        for File { path, kind, sha } in parse::<Files>(response)?.tree {
            if let Some(name) = upload.name_in_folder(&path) {
                upload.taken.insert(name.to_lowercase());
            }
            if kind == "blob" && is_wallpaper(&path) {
                upload.known.insert(sha, path);
            }
        }
        Ok(upload)
    }
}

impl Upload<'_> {
    /// Finds out whether the key allows to add something, by means of a file that nobody will see.
    pub fn check(&self) -> Result<()> {
        // There is no such way for an empty repository.
        if !self.is_empty {
            self.ask("POST", "/git/blobs", Some(json!({ "content": "", "encoding": "utf-8" })))?;
        }
        Ok(())
    }

    /// Adds a file unless the repository has it already. Returns its path there and whether it is
    /// new. The message is for the case that this has to be a commit of its own.
    pub fn add(&mut self, name: &str, content: &[u8], message: &str) -> Result<(String, bool)> {
        if content.len() > LARGEST {
            return Err(Error::new(format!("{name} is too large for GitHub, which takes files of up to 100 MB.")));
        }
        let id = git_id(content);
        if let Some(path) = self.known.get(&id) {
            return Ok((path.clone(), false));
        }
        let name = unique_local_path(name, &id, &mut self.taken);
        let folder = &self.source.folder;
        let path = if folder.is_empty() { name } else { format!("{folder}/{name}") };
        let content = base64::encode(content);
        if self.is_empty {
            // The only way to begin a repository.
            let mut file = json!({ "message": message, "content": content });
            if let Some(branch) = &self.source.branch {
                file["branch"] = json!(branch);
            }
            self.ask("PUT", &format!("/contents/{}", url::encode_path(&path)), Some(file))?;
            self.is_empty = false;
        } else {
            let blob: Object =
                parse(self.ask("POST", "/git/blobs", Some(json!({ "content": content, "encoding": "base64" })))?)?;
            self.entries.push((path.clone(), blob.sha));
        }
        self.known.insert(id, path.clone());
        Ok((path, true))
    }

    /// Makes everything visible that has been added since the last time.
    pub fn commit(&mut self, message: &str) -> Result<()> {
        if self.entries.is_empty() {
            return Ok(());
        }
        let entry =
            |(path, sha): &(String, String)| json!({ "path": path, "mode": "100644", "type": "blob", "sha": sha });
        let entries: Vec<_> = self.entries.iter().map(entry).collect();
        let branch = url::encode_path(&self.branch);
        for attempt in 1.. {
            let latest: Reference = parse(self.ask("GET", &format!("/git/ref/heads/{branch}"), None)?)?;
            let parent = latest.object.sha;
            let commit: Commit = parse(self.ask("GET", &format!("/git/commits/{parent}"), None)?)?;
            let tree = json!({ "base_tree": commit.tree.sha, "tree": entries });
            let tree: Object = parse(self.ask("POST", "/git/trees", Some(tree))?)?;
            let commit = json!({ "message": message, "tree": tree.sha, "parents": [parent] });
            let commit: Object = parse(self.ask("POST", "/git/commits", Some(commit))?)?;
            let address = format!("/git/refs/heads/{branch}");
            let response = self.send("PATCH", &address, Some(json!({ "sha": commit.sha })))?;
            match response.status {
                200..300 => {
                    self.entries.clear();
                    break;
                }
                // Someone else has added something in the meantime. So once more, on top of that.
                409 | 422 if attempt < 4 => std::thread::sleep(self.github.retry_delay),
                _ => return Err(self.refusal(response)),
            }
        }
        Ok(())
    }

    /// The folder in which the repository has its wallpapers: down from the top for as long as
    /// nearly all of them are in one folder.
    pub fn main_folder(&self) -> String {
        let mut folder = String::new();
        loop {
            let mut inside: HashMap<&str, usize> = HashMap::new();
            let within = |path: &'_ String| path.starts_with(&folder);
            let all = self.known.values().filter(|path| within(path)).count();
            for path in self.known.values().filter(|path| within(path)) {
                if let Some((next, _)) = path[folder.len()..].split_once('/') {
                    *inside.entry(next).or_default() += 1;
                }
            }
            match inside.into_iter().find(|(_, count)| count * 10 > all * 9) {
                Some((next, _)) => folder = format!("{folder}{next}/"),
                None => return folder.trim_end_matches('/').into(),
            }
        }
    }

    /// The name of a file or folder that is directly in the folder where the new files go.
    fn name_in_folder<'p>(&self, path: &'p str) -> Option<&'p str> {
        let folder = &self.source.folder;
        let name = if folder.is_empty() { path } else { path.strip_prefix(folder)?.strip_prefix('/')? };
        (!name.contains('/')).then_some(name)
    }

    fn send(&self, method: &str, path: &str, body: Option<Value>) -> Result<Response> {
        let Source { owner, repo, .. } = self.source;
        let address = format!("{}/repos/{owner}/{repo}{path}", self.github.api);
        let body = body.map(|body| body.to_string()).unwrap_or_default();
        let send = || self.github.send(method, &address, Some(&self.key), body.as_bytes());
        for _ in 0..3 {
            match send() {
                Err(Error::RateLimited { minutes: Some(minutes) }) => (self.wait)(minutes)?,
                result => return result,
            }
        }
        send()
    }

    fn ask(&self, method: &str, path: &str, body: Option<Value>) -> Result<Response> {
        self.accept(self.send(method, path, body)?)
    }

    fn accept(&self, response: Response) -> Result<Response> {
        if (200..300).contains(&response.status) { Ok(response) } else { Err(self.refusal(response)) }
    }

    fn refusal(&self, response: Response) -> Error {
        let (name, status) = (self.source.name(), response.status);
        let content = response.bytes().unwrap_or_default();
        let said =
            serde_json::from_slice::<Value>(&content).ok().and_then(|said| Some(said["message"].as_str()?.into()));
        let said: String = said.unwrap_or_else(|| format!("HTTP {status}"));
        Error::new(match status {
            401 => format!("GitHub doesn't accept the key for {name}. It may have expired. Connect it with a new one."),
            // What GitHub says to a key without the permission, or without access to the repository.
            403 if !said.starts_with("Resource not accessible") => format!("GitHub refused: {said}"),
            403 | 404 => format!(
                "The key doesn't allow adding files to {name}. It needs access to this repository, with the \
                 permission \"Contents: Read and write\"."
            ),
            500.. => format!("GitHub is having trouble ({said}). Try again later."),
            _ => format!("GitHub refused to change {name}: {said}"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{FakeHttp, KEY, OwnRepo, github, image};

    fn host(files: &[(&str, &[u8])]) -> FakeHttp {
        let http = FakeHttp::default();
        *http.own.lock().unwrap() = Some(OwnRepo::new("me/walls", files));
        http
    }

    const NEVER: Wait = &|minutes| Err(Error::RateLimited { minutes: Some(minutes) });

    fn with_key(http: &FakeHttp) -> GitHub<'_> {
        let github = github(http);
        github.set_key(Some(KEY.into()));
        github
    }

    fn files(http: &FakeHttp) -> Vec<String> {
        http.own.lock().unwrap().as_ref().unwrap().files()
    }

    fn messages(http: &FakeHttp) -> Vec<String> {
        http.own.lock().unwrap().as_ref().unwrap().messages.clone()
    }

    #[test]
    fn several_files_arrive_with_one_commit() {
        let http = host(&[("best/old.png", &image(1, 900)), ("README.md", b"Mine")]);
        let github = with_key(&http);
        let source = Source::parse("me/walls/best").unwrap();
        let mut upload = github.upload(&source, NEVER).unwrap();
        assert_eq!(upload.add("sea.png", &image(2, 900), "").unwrap(), ("best/sea.png".into(), true));
        assert_eq!(upload.add("sky.png", &image(3, 900), "").unwrap(), ("best/sky.png".into(), true));
        assert_eq!(files(&http), ["README.md", "best/old.png"], "nothing can be seen yet");
        upload.commit("Add 2 wallpapers").unwrap();
        assert_eq!(files(&http), ["README.md", "best/old.png", "best/sea.png", "best/sky.png"]);
        assert_eq!(messages(&http), ["Begin", "Add 2 wallpapers"]);
        let own = http.own.lock().unwrap();
        let id = git_id(&image(2, 900));
        assert_eq!(own.as_ref().unwrap().contents[&id], image(2, 900), "exactly the same content");
    }

    #[test]
    fn what_is_there_already_is_not_added_again() {
        let http = host(&[("best/old.png", &image(1, 900))]);
        let github = with_key(&http);
        let source = Source::parse("me/walls").unwrap();
        let mut upload = github.upload(&source, NEVER).unwrap();
        assert_eq!(upload.add("other name.png", &image(1, 900), "").unwrap(), ("best/old.png".into(), false));
        upload.commit("Nothing").unwrap();
        assert_eq!(messages(&http), ["Begin"]);
    }

    #[test]
    fn other_wallpapers_of_the_same_name_stay_as_they_are() {
        let http = host(&[("Sky.png", &image(1, 900))]);
        let github = with_key(&http);
        let source = Source::parse("me/walls").unwrap();
        let mut upload = github.upload(&source, NEVER).unwrap();
        let (first, _) = upload.add("sky.png", &image(2, 900), "").unwrap();
        let (second, _) = upload.add("what?.png", &image(3, 900), "").unwrap();
        assert_eq!(first, format!("sky-{}.png", &git_id(&image(2, 900))[..8]));
        assert_eq!(second, "what_.png", "Windows has to like the name, too");
        upload.commit("Add 2").unwrap();
        assert_eq!(files(&http).len(), 3);
    }

    #[test]
    fn an_empty_repository_gets_its_first_file_in_another_way() {
        let http = host(&[]);
        let github = with_key(&http);
        let source = Source::parse("me/walls").unwrap();
        let mut upload = github.upload(&source, NEVER).unwrap();
        upload.check().unwrap();
        for n in 1..4 {
            upload.add(&format!("{n}.png"), &image(n, 900), "First").unwrap();
        }
        upload.commit("Others").unwrap();
        assert_eq!(files(&http), ["1.png", "2.png", "3.png"]);
        assert_eq!(messages(&http), ["First", "Others"]);
    }

    #[test]
    fn the_folder_with_the_wallpapers_is_found() {
        let folder_of = |paths: &[&str]| {
            let contents: Vec<_> = (0..paths.len()).map(|n| image(n, 900)).collect();
            let files: Vec<_> =
                paths.iter().zip(&contents).map(|(path, content)| (*path, content.as_slice())).collect();
            let http = host(&files);
            with_key(&http).upload(&Source::parse("me/walls").unwrap(), NEVER).unwrap().main_folder()
        };
        let many: Vec<_> = (0..20).map(|n| format!("wallpapers/{n}.png")).collect();
        let many = || many.iter().map(String::as_str);
        assert_eq!(folder_of(&many().chain(["app/test/photo.png"]).collect::<Vec<_>>()), "wallpapers");
        assert_eq!(folder_of(&["images/sea/a.png", "images/sky/b.png"]), "images");
        assert_eq!(folder_of(&["sea/a.png", "sky/b.png"]), "");
        assert_eq!(folder_of(&["a.png", "b.png", "sky/c.png"]), "");
        assert_eq!(folder_of(&["art/new/best/a.png"]), "art/new/best");
        assert_eq!(folder_of(&["README.md"]), "");
    }

    #[test]
    fn someone_else_may_change_the_repository_at_the_same_time() {
        let http = host(&[("old.png", &image(1, 900))]);
        http.own.lock().unwrap().as_mut().unwrap().races = 2;
        let github = with_key(&http);
        let source = Source::parse("me/walls").unwrap();
        let mut upload = github.upload(&source, NEVER).unwrap();
        upload.add("new.png", &image(2, 900), "").unwrap();
        upload.commit("Add 1").unwrap();
        assert_eq!(files(&http), ["new.png", "old.png", "race-0.txt", "race-1.txt"]);

        http.own.lock().unwrap().as_mut().unwrap().races = 100;
        let mut upload = github.upload(&source, NEVER).unwrap();
        upload.add("newer.png", &image(3, 900), "").unwrap();
        let error = upload.commit("Add 1").unwrap_err().to_string();
        assert!(error.contains("Update is not a fast forward"), "{error}");
    }

    #[test]
    fn github_gets_the_break_it_wants() {
        let http = host(&[("old.png", &image(1, 900))]);
        let (github, source) = (with_key(&http), Source::parse("me/walls").unwrap());
        let breaks = std::cell::RefCell::new(Vec::new());
        let wait = |minutes| {
            breaks.borrow_mut().push(minutes);
            Ok(())
        };
        let mut upload = github.upload(&source, &wait).unwrap();
        let blobs = "POST api/repos/me/walls/git/blobs";
        http.reply_once(blobs, 403, &[("Retry-After", "60")], "");
        http.reply_once(blobs, 429, &[("Retry-After", "100")], "");
        assert!(upload.add("new.png", &image(2, 900), "").unwrap().1);
        http.reply_once("PATCH api/repos/me/walls/git/refs/heads/main", 403, &[("Retry-After", "1")], "");
        upload.commit("Add 1").unwrap();
        assert_eq!((breaks.take(), files(&http)), (vec![1, 2, 1], vec!["new.png".into(), "old.png".into()]));

        // Not forever, and not at all if there is no time for that.
        http.reply(blobs, 403, &[("Retry-After", "60")], "");
        let limited = Error::RateLimited { minutes: Some(1) };
        assert_eq!(upload.add("newer.png", &image(3, 900), "").unwrap_err(), limited);
        assert_eq!(breaks.take(), [1, 1, 1]);
        http.requests.lock().unwrap().clear();
        assert_eq!(github.upload(&source, NEVER).unwrap().check().unwrap_err(), limited);
        assert_eq!(http.requests_containing("/git/blobs"), 1);
    }

    #[test]
    fn a_key_that_does_not_fit_is_explained() {
        let http = host(&[("old.png", &image(1, 900))]);
        let github = github(&http);
        let source = Source::parse("me/walls").unwrap();
        let error =
            |github: &GitHub| github.upload(&source, NEVER).and_then(|upload| upload.check()).unwrap_err().to_string();
        assert_eq!(error(&github), "There is no key for me/walls yet.");
        let other = Source::parse("me/wals").unwrap();
        github.set_key(Some("for-reading".into()));
        let text = github.upload(&other, NEVER).err().unwrap().to_string();
        assert_eq!(text, "me/wals wasn't found on GitHub, or the key gives no access to it.");
        assert!(error(&github).contains("Contents: Read and write"), "{}", error(&github));
        http.reply("api/repos/me/walls", 401, &[], r#"{ "message": "Bad credentials" }"#);
        assert!(error(&github).contains("may have expired"), "{}", error(&github));
        github.set_key(Some(KEY.into()));
        http.forget();
        github.upload(&source, NEVER).unwrap().check().unwrap();
        http.reply("api/repos/me/walls", 200, &[], r#"{ "default_branch": "main", "archived": true }"#);
        assert!(error(&github).contains("archived"), "{}", error(&github));
    }

    #[test]
    fn the_reasons_of_github_are_passed_on() {
        let http = host(&[("old.png", &image(1, 900))]);
        let github = with_key(&http);
        let source = Source::parse("me/walls").unwrap();
        let rule = r#"{ "message": "Changes must be made through a pull request." }"#;
        http.reply("PATCH api/repos/me/walls/git/refs/heads/main", 422, &[], rule);
        let mut upload = github.upload(&source, NEVER).unwrap();
        upload.add("new.png", &image(2, 900), "").unwrap();
        let error = upload.commit("Add 1").unwrap_err().to_string();
        assert!(error.contains("through a pull request"), "{error}");
        assert!(upload_too_large(&github, &source).contains("100 MB"));
    }

    fn upload_too_large(github: &GitHub, source: &Source) -> String {
        let mut upload = github.upload(source, NEVER).unwrap();
        upload.add("huge.png", &vec![0; LARGEST + 1], "").unwrap_err().to_string()
    }
}
