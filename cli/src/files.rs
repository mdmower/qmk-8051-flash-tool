// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::Path;

use flash_core::{Firmware, FirmwareFile, Release, files};

use crate::failure::Failure;

pub fn open(path: &Path) -> Result<FirmwareFile, Failure> {
    let data = files::read(path)?;
    FirmwareFile::parse(&data, &path.to_string_lossy()).map_err(|error| Failure::file(path, &error))
}

/// Reads a firmware image, or the image for `keymap` from a release zip.
pub fn read_firmware(path: &Path, keymap: Option<&str>) -> Result<Firmware, Failure> {
    let release = match (open(path)?, keymap) {
        (FirmwareFile::Image(firmware), None) => return Ok(firmware),
        (FirmwareFile::Image(_), Some(_)) => {
            return Err(Failure::file(path, &"--keymap only works with a zip file"));
        }
        (FirmwareFile::Release(release), _) => release,
    };
    let problem = match (keymap, release.keymaps.as_slice()) {
        (Some(name), _) => match release.keymap(name) {
            Some(keymap) => return Ok(keymap.firmware.clone()),
            None => format!("No \"{name}\" keymap found"),
        },
        (None, [only]) => return Ok(only.firmware.clone()),
        (None, _) => "More than one keymap found".to_owned(),
    };
    let mut failure = Failure::file(path, &problem);
    failure.help.push(format!(
        "Choose one with --keymap: {}",
        keymap_names(&release)
    ));
    Err(failure)
}

pub fn keymap_names(release: &Release) -> String {
    let names: Vec<_> = release
        .keymaps
        .iter()
        .map(|keymap| keymap.name.as_str())
        .collect();
    names.join(", ")
}
