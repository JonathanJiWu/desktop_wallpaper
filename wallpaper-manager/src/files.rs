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

/// None if the file is missing or can't be understood.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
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

/// Moves a file over another. Virus scanners like to hold new files open for a moment, which
/// makes Windows refuse, so this doesn't give up at once.
pub fn replace(from: &Path, to: &Path) -> io::Result<()> {
    for _ in 0..10 {
        match fs::rename(from, to) {
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => thread::sleep(Duration::from_millis(30)),
            result => return result,
        }
    }
    fs::rename(from, to)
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
