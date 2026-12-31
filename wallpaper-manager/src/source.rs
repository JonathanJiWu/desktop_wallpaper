use serde::{Deserialize, Serialize};

use crate::{Error, Result, url};

/// Where a collection comes from: a repository, optionally one branch and one folder of it.
/// Saved as its link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Source {
    pub owner: String,
    pub repo: String,
    pub branch: Option<String>,
    pub folder: String,
}

impl TryFrom<String> for Source {
    type Error = Error;

    fn try_from(link: String) -> Result<Source> {
        Source::parse(&link)
    }
}

impl From<Source> for String {
    fn from(source: Source) -> String {
        source.url()
    }
}

const EXAMPLE: &str = "https://github.com/owner/repository";

impl Source {
    /// Understands what people paste: browser links (including ones to a folder), clone URLs,
    /// plain `owner/repository`, and what [`Source::name`] returns.
    pub fn parse(text: &str) -> Result<Source> {
        let not_a_repo = || Error::new(format!("That isn't a GitHub repository link. Use one like {EXAMPLE}"));

        let text = text.trim().trim_matches(['"', '\'', '<', '>']).trim();
        let after_scheme = text.split_once("://").map(|(_, rest)| rest);
        let address = after_scheme.unwrap_or(text);
        // As in `git@github.com:owner/repo`, where a colon follows the host.
        let user = address.split_once('@').filter(|(user, _)| !user.contains('/'));
        let address = user.map_or(address, |(_, rest)| rest);
        let (first, rest) = address.split_once(['/', ':']).unwrap_or((address, ""));
        // Owners can't contain a dot, so a first part with one is a host.
        let is_link = after_scheme.is_some() || user.is_some() || first.contains('.');
        if is_link && !["github.com", "www.github.com"].contains(&first.to_ascii_lowercase().as_str()) {
            return Err(Error::new(format!("Only github.com repositories are supported, for example {EXAMPLE}")));
        }
        let path = if is_link { rest.split(['?', '#']).next().unwrap_or_default() } else { address };

        let mut parts = path.split('/').filter(|part| !part.is_empty()).peekable();
        let owner = parts.next().unwrap_or_default();
        let repo = parts.next().unwrap_or_default();
        let (repo, mut branch) = match repo.split_once('@') {
            Some((repo, branch)) if !is_link => (repo, Some(branch.to_string())),
            _ => (repo.strip_suffix(".git").unwrap_or(repo), None),
        };
        let allowed = |text: &str, extra: &str| {
            !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
        };
        if !allowed(owner, "-_") || !allowed(repo, "-_.") || repo.chars().all(|c| c == '.') {
            return Err(not_a_repo());
        }

        let folder = match parts.peek() {
            Some(&("blob" | "raw")) => {
                return Err(Error::new(
                    "That link is to a single file. Use the link of the repository or of a folder in it.",
                ));
            }
            Some(&"tree") => {
                parts.next();
                // HEAD stands for whatever the default branch is.
                branch = parts.next().map(url::decode).filter(|branch| branch != "HEAD");
                url::decode(&parts.collect::<Vec<_>>().join("/"))
            }
            // Other pages of the repository, such as its issues.
            _ if is_link => String::new(),
            _ => parts.collect::<Vec<_>>().join("/"),
        };
        if folder.split('/').any(|part| part == "." || part == "..") {
            return Err(not_a_repo());
        }
        Ok(Source { owner: owner.into(), repo: repo.into(), branch, folder })
    }

    /// Understands the link of a single file. Returns its repository and its path in there.
    pub fn parse_file(link: &str) -> Option<(Source, String)> {
        let link = link.trim().trim_matches(['"', '\'', '<', '>']).split(['?', '#']).next()?;
        let address = link.split_once("://").map_or(link, |(_, rest)| rest);
        let (host, path) = address.split_once('/')?;
        let mut parts = path.split('/').filter(|part| !part.is_empty());
        let (owner, repo) = (parts.next()?, parts.next()?);
        match host.to_ascii_lowercase().as_str() {
            "github.com" | "www.github.com" => ["blob", "raw"].contains(&parts.next()?).then_some(())?,
            "raw.githubusercontent.com" => {}
            _ => return None,
        }
        let parts: Vec<_> = parts.collect();
        // Sometimes GitHub writes branches like that.
        let parts = parts.strip_prefix(&["refs", "heads"]).unwrap_or(&parts);
        let (branch, path) = parts.split_first().filter(|(_, path)| !path.is_empty())?;
        let source = Source::parse(&format!("https://github.com/{owner}/{repo}/tree/{branch}")).ok()?;
        Some((source, url::decode(&path.join("/"))))
    }

    /// Whether whatever is in the other one is in this one, too.
    pub fn covers(&self, other: &Source) -> bool {
        let is_same = |ours: &str, theirs: &str| ours.eq_ignore_ascii_case(theirs);
        let is_same_branch = match (&self.branch, &other.branch) {
            (Some(ours), Some(theirs)) => ours == theirs,
            // If only one is given, it is probably the default if it is one of the usual ones.
            (Some(branch), None) | (None, Some(branch)) => ["main", "master"].contains(&branch.as_str()),
            (None, None) => true,
        };
        is_same(&self.owner, &other.owner)
            && is_same(&self.repo, &other.repo)
            && is_same_branch
            && (self.folder == other.folder || self.within(&other.folder).is_some())
    }

    /// The path of a file or folder from the folder of this source on. None if it isn't in there.
    pub fn within<'p>(&self, path: &'p str) -> Option<&'p str> {
        if self.folder.is_empty() { Some(path) } else { path.strip_prefix(&self.folder)?.strip_prefix('/') }
    }

    /// How the collection is called everywhere: `owner/repo`, `owner/repo/folder`,
    /// `owner/repo@branch`. The usual default branches aren't worth mentioning.
    pub fn name(&self) -> String {
        let mut name = format!("{}/{}", self.owner, self.repo);
        if let Some(branch) = self.branch.as_deref().filter(|branch| !["main", "master"].contains(branch)) {
            name = format!("{name}@{branch}");
        }
        if !self.folder.is_empty() {
            name = format!("{name}/{}", self.folder);
        }
        name
    }

    pub fn url(&self) -> String {
        let mut link = format!("https://github.com/{}/{}", self.owner, self.repo);
        if self.branch.is_some() || !self.folder.is_empty() {
            link = format!("{link}/tree/{}", url::encode(self.branch.as_deref().unwrap_or("HEAD")));
        }
        if !self.folder.is_empty() {
            link = format!("{link}/{}", url::encode_path(&self.folder));
        }
        link
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(branch: Option<&str>, folder: &str) -> Source {
        Source { owner: "octo".into(), repo: "walls".into(), branch: branch.map(Into::into), folder: folder.into() }
    }

    #[test]
    fn accepts_the_link_forms_people_paste() {
        for text in [
            "https://github.com/octo/walls",
            "https://github.com/octo/walls/",
            "https://github.com/octo/walls.git",
            "http://www.github.com/octo/walls",
            "github.com/octo/walls",
            "HTTPS://GitHub.com/octo/walls",
            "https://github.com/octo/walls?tab=readme-ov-file#readme",
            "https://github.com/octo/walls/issues/12",
            "git@github.com:octo/walls.git",
            "ssh://git@github.com/octo/walls.git",
            "  octo/walls \r\n",
            "\"https://github.com/octo/walls\"",
            "<https://github.com/octo/walls>",
        ] {
            assert_eq!(Source::parse(text), Ok(source(None, "")), "{text}");
        }
    }

    #[test]
    fn a_tree_link_selects_the_branch_and_folder() {
        for (text, branch, folder) in [
            ("https://github.com/octo/walls/tree/dev", "dev", ""),
            ("https://github.com/octo/walls/tree/main/nature", "main", "nature"),
            ("https://github.com/octo/walls/tree/main/sub%20dir/caf%C3%A9/?x=1", "main", "sub dir/café"),
        ] {
            assert_eq!(Source::parse(text), Ok(source(Some(branch), folder)), "{text}");
        }
    }

    #[test]
    fn the_names_the_app_uses_are_understood_too() {
        for (text, expected) in [
            ("octo/walls/nature", source(None, "nature")),
            ("octo/walls/sub dir/é", source(None, "sub dir/é")),
            ("octo/walls@dev", source(Some("dev"), "")),
            ("octo/walls@dev/a/b", source(Some("dev"), "a/b")),
            ("octo/walls/tree/main/nature", source(Some("main"), "nature")),
        ] {
            assert_eq!(Source::parse(text), Ok(expected), "{text}");
        }
        for original in [source(Some("main"), "a/b"), source(Some("dev"), "a"), source(None, "")] {
            assert_eq!(Source::parse(&original.name()).unwrap().name(), original.name());
        }
    }

    #[test]
    fn rejects_what_is_not_a_repository_and_says_why() {
        for (text, hint) in [
            ("", "github.com/owner/repository"),
            ("nature wallpapers", "github.com/owner/repository"),
            ("https://github.com/octo", "github.com/owner/repository"),
            ("https://gitlab.com/octo/walls", "Only github.com"),
            ("https://github.com.evil.example/octo/walls", "Only github.com"),
            ("https://github.com/octo/walls/blob/main/a.png", "single file"),
            ("https://github.com/octo/walls/tree/main/../../x", "github.com/owner/repository"),
            ("../walls", "github.com/owner/repository"),
            ("octo/..", "github.com/owner/repository"),
            ("octo/wa lls", "github.com/owner/repository"),
        ] {
            let message = Source::parse(text).expect_err(text).to_string();
            assert!(message.contains(hint), "{text}: {message}");
        }
    }

    #[test]
    fn names_are_short_and_mention_only_unusual_branches() {
        assert_eq!(source(None, "").name(), "octo/walls");
        assert_eq!(source(Some("main"), "").name(), "octo/walls");
        assert_eq!(source(Some("master"), "a/b").name(), "octo/walls/a/b");
        assert_eq!(source(Some("dev"), "").name(), "octo/walls@dev");
        assert_eq!(source(Some("dev"), "a").name(), "octo/walls@dev/a");
    }

    #[test]
    fn links_of_single_files_are_understood() {
        for (link, branch, path) in [
            ("https://github.com/octo/walls/blob/main/nature/misty%20sea.png", Some("main"), "nature/misty sea.png"),
            ("github.com/octo/walls/raw/dev/a.png?raw=true#top", Some("dev"), "a.png"),
            ("<https://raw.githubusercontent.com/octo/walls/main/a/b.png>", Some("main"), "a/b.png"),
            ("https://raw.githubusercontent.com/octo/walls/refs/heads/main/a.png", Some("main"), "a.png"),
            ("https://github.com/octo/walls/blob/HEAD/a.png", None, "a.png"),
        ] {
            assert_eq!(Source::parse_file(link), Some((source(branch, ""), path.into())), "{link}");
        }
        for link in [
            "octo/walls",
            "https://github.com/octo/walls",
            "https://github.com/octo/walls/tree/main/nature",
            "https://github.com/octo/walls/blob/main",
            "https://example.com/octo/walls/blob/main/a.png",
            "https://github.com/octo/walls/blob/main/../../a.png/..x/b.png/",
        ] {
            assert!(Source::parse_file(link).is_none_or(|(_, path)| path.ends_with("b.png")), "{link}");
        }
    }

    #[test]
    fn a_repository_covers_its_folders_but_not_other_branches() {
        let all = source(None, "");
        for (other, covered) in [
            (source(None, "nature"), true),
            (source(Some("main"), ""), true),
            (source(Some("dev"), ""), false),
            (Source { owner: "Octo".into(), ..source(None, "") }, true),
            (Source { repo: "other".into(), ..source(None, "") }, false),
        ] {
            assert_eq!(all.covers(&other), covered, "{}", other.name());
        }
        let [main, master] = ["main", "master"].map(|branch| source(Some(branch), ""));
        assert!(main.covers(&all) && !main.covers(&master), "a repository may have both");
        let nature = source(None, "nature");
        assert!(nature.covers(&nature) && nature.covers(&source(None, "nature/sea")));
        assert!(!nature.covers(&all) && !nature.covers(&source(None, "nature2")));
        assert_eq!((nature.within("nature/sea/a.png"), all.within("a.png")), (Some("sea/a.png"), Some("a.png")));
        assert_eq!((nature.within("nature2/a.png"), nature.within("nature")), (None, None));
    }

    #[test]
    fn url_leads_back_to_the_same_place() {
        for original in
            [source(None, ""), source(None, "a/b"), source(Some("dev"), ""), source(Some("my/dev"), "sub dir/é")]
        {
            assert_eq!(Source::parse(&original.url()), Ok(original.clone()), "{}", original.url());
        }
    }
}
