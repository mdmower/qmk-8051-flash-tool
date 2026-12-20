// SPDX-License-Identifier: GPL-3.0-or-later

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use flash_core::Firmware;
use flash_core::image::Format;

use crate::failure::Failure;

pub fn read(path: &Path) -> Result<Vec<u8>, Failure> {
    fs::read(path).map_err(|error| Failure::file(path, &error))
}

pub fn read_firmware(path: &Path) -> Result<Firmware, Failure> {
    let format = Format::from_file_name(&path.to_string_lossy());
    Firmware::parse(&read(path)?, format).map_err(|error| Failure::file(path, &error))
}

/// Path for a new file. The file isn't created until there is data to save.
pub struct NewFile(PathBuf);

impl NewFile {
    /// Fails if the file already exists or can't be created.
    pub fn new(path: &Path) -> Result<Self, Failure> {
        try_create(path).map_err(|error| Failure::file(path, &error))?;
        Ok(Self(path.to_owned()))
    }

    /// Uses `<name>_<date>.bin`, appending a number if that file already exists.
    pub fn dated(folder: &Path, name: &str) -> Result<Self, Failure> {
        let name = format!("{name}_{}", chrono::Local::now().format("%Y-%m-%d"));
        let mut path = folder.join(format!("{name}.bin"));
        let mut number = 2;
        while path.exists() {
            path = folder.join(format!("{name}_{number}.bin"));
            number += 1;
        }
        Self::new(&path)
    }

    pub fn save(self, data: &[u8]) -> Result<PathBuf, Failure> {
        let Self(path) = self;
        let result = File::create_new(&path).and_then(|mut file| {
            file.write_all(data)?;
            file.sync_all()
        });
        match result {
            Ok(()) => Ok(path),
            Err(error) => Err(Failure::file(&path, &error)),
        }
    }
}

fn try_create(path: &Path) -> io::Result<()> {
    File::create_new(path)?;
    fs::remove_file(path)
}
