//! Small JSON files that survive crashes, and locks between processes.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::{Error, Result};

/// Joins a relative path with forward slashes, using the kind of slashes the system prefers.
pub fn join(folder: &Path, relative: &str) -> PathBuf {
    relative.split('/').fold(folder.into(), |path, part| path.join(part))
}

/// None if there is no such file.
pub fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    match patiently(|| fs::read(path)) {
        Ok(content) => Ok(Some(content)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(Error::new(format!("Can't read {}: {error}", path.display()))),
    }
}

/// None if there is no such file.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let Some(content) = read(path)? else { return Ok(None) };
    // Some editors put a mark at the beginning of a text file.
    let content = content.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&content);
    serde_json::from_slice(content).map(Some).map_err(|error| {
        Error::new(format!("There is a mistake in {}: {error}. Correct it, or delete the file.", path.display()))
    })
}

/// For files that can be done without: a damaged one counts as empty. One that can't be read at
/// the moment is still an error.
pub fn read_json_or_default<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    Ok(read(path)?.and_then(|content| serde_json::from_slice(&content).ok()).unwrap_or_default())
}

/// Replaces the file in one step, so nobody ever sees half of it, not even after a power cut.
pub fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let text = serde_json::to_vec_pretty(value).map_err(|error| Error::new(error.to_string()))?;
    let temporary = path.with_extension("tmp");
    let write = || {
        let mut file = File::create(&temporary)?;
        file.write_all(&text)?;
        file.sync_all()?;
        drop(file);
        replace(&temporary, path)
    };
    write().map_err(|error| cannot_save(path, error))
}

/// Moves a file over another.
pub fn replace(from: &Path, to: &Path) -> io::Result<()> {
    patiently(|| fs::rename(from, to))
}

/// Deletes a file, if it is there.
pub fn delete(path: &Path) -> Result<()> {
    match patiently(|| fs::remove_file(path)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(Error::new(format!("Can't delete {}: {error}", path.display())))
        }
        _ => Ok(()),
    }
}

/// Tries for up to a second. Virus scanners and backup programs like to hold files for a moment,
/// during which Windows refuses to open or replace them.
fn patiently<T>(action: impl Fn() -> io::Result<T>) -> io::Result<T> {
    for _ in 0..20 {
        match action() {
            // Access denied, and in use by another process.
            Err(error) if cfg!(windows) && matches!(error.raw_os_error(), Some(5 | 32 | 33)) => {
                thread::sleep(Duration::from_millis(50));
            }
            result => return result,
        }
    }
    action()
}

/// Moves a folder, also to another drive, merging it into a folder that may already be there.
pub fn move_tree(from: &Path, to: &Path) -> io::Result<()> {
    // Windows would happily let the folder replace a file of that name.
    if !from.exists() || (!to.exists() && fs::rename(from, to).is_ok()) {
        return Ok(());
    }
    if !from.is_dir() {
        fs::copy(from, to)?;
        return fs::remove_file(from);
    }
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        move_tree(&entry.path(), &to.join(entry.file_name()))?;
    }
    fs::remove_dir(from)
}

/// A lock that ends when the file is closed, even by a crash. None if another process has it.
pub fn try_lock(path: &Path) -> Option<File> {
    let file = File::options().create(true).write(true).truncate(false).open(path).ok()?;
    file.try_lock().ok().map(|()| file)
}

pub fn cannot_save(path: &Path, error: io::Error) -> Error {
    match error.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Error::DiskFull,
        _ => Error::new(format!("Can't save {}: {error}", path.display())),
    }
}
