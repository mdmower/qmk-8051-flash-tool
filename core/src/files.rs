// SPDX-License-Identifier: GPL-3.0-or-later

//! Reads files and writes backups without overwriting existing files.

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

/// Upper size limit accepted by `read`. Firmware images, backups, and release zips are much
/// smaller, and the desktop app reads files on its UI thread.
const MAX_READ_SIZE: u64 = 16 * 1024 * 1024;

#[derive(Debug)]
pub struct FileError {
    pub path: PathBuf,
    pub error: io::Error,
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.error)
    }
}

impl std::error::Error for FileError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

fn at(path: &Path) -> impl FnOnce(io::Error) -> FileError {
    let path = path.to_owned();
    |error| FileError { path, error }
}

pub fn read(path: &Path) -> Result<Vec<u8>, FileError> {
    let mut data = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_READ_SIZE + 1).read_to_end(&mut data))
        .map_err(at(path))?;
    if data.len() as u64 > MAX_READ_SIZE {
        let error = io::Error::new(
            io::ErrorKind::FileTooLarge,
            "the file is too large to be firmware, a backup, or a release zip",
        );
        return Err(at(path)(error));
    }
    Ok(data)
}

/// Path for a new file. The file isn't created until there is data to save.
pub struct NewFile(PathBuf);

impl NewFile {
    /// Fails if the file already exists or can't be created.
    pub fn new(path: &Path) -> Result<Self, FileError> {
        try_create(path).map_err(at(path))?;
        Ok(Self(path.to_owned()))
    }

    /// Uses `<name>_<date>.bin`, appending a number if that file already exists.
    pub fn dated(folder: &Path, name: &str, date: &str) -> Result<Self, FileError> {
        let name = format!("{name}_{date}");
        let mut path = folder.join(format!("{name}.bin"));
        let mut number = 2;
        while path.exists() {
            path = folder.join(format!("{name}_{number}.bin"));
            number += 1;
        }
        Self::new(&path)
    }

    /// Deletes the file if writing fails so a partial backup cannot be mistaken for a smaller
    /// firmware image.
    pub fn save(self, data: &[u8]) -> Result<PathBuf, FileError> {
        let Self(path) = self;
        let mut file = File::create_new(&path).map_err(at(&path))?;
        if let Err(error) = file.write_all(data).and_then(|()| file.sync_all()) {
            drop(file);
            let _ = fs::remove_file(&path);
            return Err(at(&path)(error));
        }
        Ok(path)
    }
}

fn try_create(path: &Path) -> io::Result<()> {
    File::create_new(path)?;
    fs::remove_file(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_a_file_too_large_to_be_firmware() {
        let path =
            std::env::temp_dir().join(format!("flash-core-large-{}.bin", std::process::id()));
        let file = File::create(&path).unwrap();
        file.set_len(MAX_READ_SIZE + 1).unwrap();
        let result = read(&path);
        fs::remove_file(&path).unwrap();
        let error = result.unwrap_err();
        assert_eq!(error.error.kind(), io::ErrorKind::FileTooLarge, "{error}");
    }
}
