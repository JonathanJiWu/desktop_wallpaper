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
    /// Understands what people paste: browser links (including ones to a folder), clone URLs
    /// and plain `owner/repository`.
    pub fn parse(text: &str) -> Result<Source> {
        let not_a_repo = || Error::new(format!("That isn't a GitHub repository link. Use one like {EXAMPLE}"));

        let text = text.trim().trim_matches(['"', '\'', '<', '>']).trim();
        let text = text.split(['?', '#']).next().unwrap_or_default();
        let after_scheme = text.split_once("://").map(|(_, rest)| rest);
        let address = after_scheme.unwrap_or(text);
        let (user, address) = address.split_once('@').map_or((None, address), |(user, rest)| (Some(user), rest));

        // `git@github.com:owner/repo` separates the host with a colon. Owners can't contain a
        // dot, so a first part with one is a host.
        let (first, rest) = address.split_once(['/', ':']).unwrap_or((address, ""));
        let path = if after_scheme.is_some() || user.is_some() || first.contains('.') {
            if !["github.com", "www.github.com"].contains(&first.to_ascii_lowercase().as_str()) {
                return Err(Error::new(format!("Only github.com repositories are supported, for example {EXAMPLE}")));
            }
            rest
        } else {
            address
        };

        let mut parts = path.split('/').filter(|part| !part.is_empty());
        let owner = parts.next().unwrap_or_default();
        let repo = parts.next().unwrap_or_default();
        let repo = repo.strip_suffix(".git").unwrap_or(repo);
        let allowed = |text: &str, extra: &str| {
            !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
        };
        if !allowed(owner, "-_") || !allowed(repo, "-_.") || repo.chars().all(|c| c == '.') {
            return Err(not_a_repo());
        }

        let (mut branch, mut folder) = (None, String::new());
        match parts.next() {
            Some("blob" | "raw") => {
                return Err(Error::new(
                    "That link is to a single file. Use the link of the repository or of a folder in it.",
                ));
            }
            Some("tree") => {
                branch = parts.next().map(url::decode);
                folder = url::decode(&parts.collect::<Vec<_>>().join("/"));
                if folder.split('/').any(|part| part == "." || part == "..") {
                    return Err(not_a_repo());
                }
            }
            _ => {}
        }
        Ok(Source { owner: owner.into(), repo: repo.into(), branch, folder })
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
    fn url_leads_back_to_the_same_place() {
        for original in [source(None, ""), source(Some("dev"), ""), source(Some("main"), "sub dir/é")] {
            assert_eq!(Source::parse(&original.url()), Ok(original.clone()), "{}", original.url());
        }
    }
}
