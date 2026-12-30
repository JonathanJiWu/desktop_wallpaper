use std::collections::HashSet;

use crate::hash::hash;

/// Leaves room for the download folder and the collection's folder within the 260 characters
/// that the Windows wallpaper functions accept.
const MAX_LENGTH: usize = 120;

/// Turns a path from a git repository into a relative path Windows accepts.
pub fn local_path(repo_path: &str) -> String {
    let path = repo_path.split('/').map(safe_component).collect::<Vec<_>>().join("/");
    if path.encode_utf16().count() <= MAX_LENGTH {
        return path;
    }
    let (stem, extension) = split_extension(path.rsplit('/').next().unwrap_or_default());
    let start: String = stem.chars().take(40).collect();
    format!("{start}-{:016x}{extension}", hash(0, repo_path))
}

/// Like [`local_path`], but never returns a name already in `taken` (compared the way Windows
/// compares names: ignoring case). The result is added to `taken`.
pub fn unique_local_path(repo_path: &str, sha: &str, taken: &mut HashSet<String>) -> String {
    let wanted = local_path(repo_path);
    let (stem, extension) = split_extension(&wanted);
    let mut path = wanted.clone();
    let mut suffix = sha.get(..8).unwrap_or(sha).to_string();
    while !taken.insert(path.to_lowercase()) {
        path = format!("{stem}-{suffix}{extension}");
        suffix.push('_');
    }
    path
}

/// Splits `nature/sky.jpg` into `nature/sky` and `.jpg`.
fn split_extension(path: &str) -> (&str, &str) {
    path.rfind('.').map_or((path, ""), |dot| path.split_at(dot))
}

pub(crate) fn safe_component(name: &str) -> String {
    let replaced: String =
        name.chars().map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c }).collect();
    let safe = replaced.trim_end_matches(['.', ' ']);
    if safe.is_empty() || is_device_name(safe) { format!("_{safe}") } else { safe.to_string() }
}

/// Windows treats these as devices, whatever extension follows.
fn is_device_name(name: &str) -> bool {
    let base = name.split('.').next().unwrap_or_default().trim_end().to_uppercase();
    let numbered = |prefix: &str| {
        base.strip_prefix(prefix)
            .is_some_and(|n| n.chars().count() == 1 && n.chars().all(|c| "0123456789¹²³".contains(c)))
    };
    ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&base.as_str()) || numbered("COM") || numbered("LPT")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_paths_stay_as_they_are() {
        for path in ["a.jpg", "nature/forest/misty morning (1).png", "été/日本.webp"] {
            assert_eq!(local_path(path), path);
        }
    }

    #[test]
    fn characters_windows_forbids_are_replaced() {
        assert_eq!(local_path("4:3/what?.png"), "4_3/what_.png");
        assert_eq!(local_path("a\\..\\b.png"), "a_.._b.png");
        assert_eq!(local_path("tab\there.png"), "tab_here.png");
        assert_eq!(local_path("dir. /x.png"), "dir/x.png");
        assert_eq!(local_path("../../evil.png"), "_/_/evil.png");
    }

    #[test]
    fn device_names_are_defused() {
        assert_eq!(local_path("CON.png"), "_CON.png");
        assert_eq!(local_path("aux/com1.tar.png"), "_aux/_com1.tar.png");
        assert_eq!(local_path("console.png"), "console.png");
    }

    #[test]
    fn very_long_paths_are_shortened_but_keep_their_type_and_stay_distinct() {
        let long = |tail: &str| format!("{}/{}{tail}.jpeg", "folder".repeat(20), "name".repeat(40));
        let (a, b) = (local_path(&long("a")), local_path(&long("b")));
        assert!(a.encode_utf16().count() <= 120, "{a}");
        assert!(a.ends_with(".jpeg"));
        assert_ne!(a, b);
        assert_eq!(a, local_path(&long("a")), "must not change between refreshes");
    }

    #[test]
    fn names_that_differ_only_by_case_do_not_overwrite_each_other() {
        let mut taken = HashSet::new();
        let first = unique_local_path("Sky.jpg", "aaaaaaaaaaaa", &mut taken);
        let second = unique_local_path("sky.jpg", "bbbbbbbbbbbb", &mut taken);
        assert_eq!(first, "Sky.jpg");
        assert_eq!(second, "sky-bbbbbbbb.jpg");
    }
}
