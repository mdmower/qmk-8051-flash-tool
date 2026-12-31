// SPDX-License-Identifier: GPL-3.0-or-later

//! Input firmware files: single images and `qmk-8051` release zips.

use std::fmt;
use std::io::{Cursor, Read};

use zip::ZipArchive;
use zip::result::ZipError;

use crate::firmware::{Firmware, FirmwareError};
use crate::image::Format;

/// Maximum size of a file extracted from a zip. Firmware images are much smaller, even as Intel
/// HEX.
const MAX_FILE_SIZE: u64 = 1024 * 1024;

#[derive(Clone, Debug)]
pub enum FirmwareFile {
    Image(Firmware),
    Release(Release),
}

/// Contents of a release zip: one image per keymap for a single keyboard.
#[derive(Clone, Debug)]
pub struct Release {
    /// Sorted by name; never empty.
    pub keymaps: Vec<Keymap>,
    pub via_definition: Option<ViaDefinition>,
}

#[derive(Clone, Debug)]
pub struct Keymap {
    pub name: String,
    pub firmware: Firmware,
}

/// JSON definition file for VIA's Design tab.
#[derive(Clone, Debug)]
pub struct ViaDefinition {
    pub file_name: String,
    pub contents: Vec<u8>,
}

#[derive(Debug)]
pub enum FirmwareFileError {
    Firmware(FirmwareError),
    Zip(ZipError),
    ZippedFirmware {
        name: String,
        error: FirmwareError,
    },
    NoFirmware,
    /// The zip contains multiple images for the same keymap.
    DuplicateKeymap(String),
    /// The zip contains images for multiple keyboards.
    SeveralKeyboards,
}

impl From<FirmwareError> for FirmwareFileError {
    fn from(error: FirmwareError) -> Self {
        Self::Firmware(error)
    }
}

impl From<ZipError> for FirmwareFileError {
    fn from(error: ZipError) -> Self {
        Self::Zip(error)
    }
}

impl fmt::Display for FirmwareFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Firmware(error) => error.fmt(f),
            Self::Zip(error) => write!(f, "Can't read the zip file: {error}"),
            Self::ZippedFirmware { name, error } => write!(f, "{name}: {error}"),
            Self::NoFirmware => write!(f, "The zip file doesn't contain any firmware"),
            Self::DuplicateKeymap(name) => write!(
                f,
                "The zip file contains more than one image for the {name} keymap"
            ),
            Self::SeveralKeyboards => {
                write!(
                    f,
                    "The zip file contains firmware for more than one keyboard"
                )
            }
        }
    }
}

impl std::error::Error for FirmwareFileError {}

impl FirmwareFile {
    pub fn parse(bytes: &[u8], file_name: &str) -> Result<Self, FirmwareFileError> {
        // Firmware images cannot start with "PK" because they begin with a jump instruction.
        if bytes.starts_with(b"PK") {
            return Ok(Self::Release(Release::parse(bytes)?));
        }
        let firmware = Firmware::parse(bytes, Format::from_file_name(file_name))?;
        Ok(Self::Image(firmware))
    }
}

impl Release {
    fn parse(bytes: &[u8]) -> Result<Self, FirmwareFileError> {
        let mut zip = ZipArchive::new(Cursor::new(bytes))?;
        let mut keymaps = Vec::new();
        let mut via_definition = None;
        for index in 0..zip.len() {
            let file = zip.by_index(index)?;
            let name = file.name()?.into_owned();
            // Skip subdirectories, which hold CLI scripts and their binaries.
            let Some((stem, extension)) = name.rsplit_once('.').filter(|_| !name.contains('/'))
            else {
                continue;
            };
            let extension = extension.to_ascii_lowercase();
            if !matches!(extension.as_str(), "bin" | "hex" | "json") {
                continue;
            }
            let mut contents = Vec::new();
            file.take(MAX_FILE_SIZE)
                .read_to_end(&mut contents)
                .map_err(ZipError::Io)?;
            if extension == "json" {
                via_definition = Some(ViaDefinition {
                    file_name: name,
                    contents,
                });
                continue;
            }
            match Firmware::parse(&contents, Format::from_file_name(&name)) {
                Ok(firmware) => keymaps.push(Keymap {
                    name: keymap_name(stem, &firmware).to_owned(),
                    firmware,
                }),
                Err(error) => return Err(FirmwareFileError::ZippedFirmware { name, error }),
            }
        }
        if keymaps.is_empty() {
            return Err(FirmwareFileError::NoFirmware);
        }
        let usb_id = keymaps[0].firmware.usb_id();
        if keymaps
            .iter()
            .any(|keymap| keymap.firmware.usb_id() != usb_id)
        {
            return Err(FirmwareFileError::SeveralKeyboards);
        }
        keymaps.sort_by(|a, b| a.name.cmp(&b.name));
        if let Some(pair) = keymaps.windows(2).find(|pair| pair[0].name == pair[1].name) {
            return Err(FirmwareFileError::DuplicateKeymap(pair[0].name.clone()));
        }
        Ok(Self {
            keymaps,
            via_definition,
        })
    }

    pub fn keymap(&self, name: &str) -> Option<&Keymap> {
        self.keymaps.iter().find(|keymap| keymap.name == name)
    }
}

/// Extracts the keymap name from a file stem (e.g., `via` from `redragon_k580_via`).
fn keymap_name<'a>(stem: &'a str, firmware: &Firmware) -> &'a str {
    let target = firmware.keyboards()[0].target;
    match stem.split_once(&format!("{target}_")) {
        Some((_, keymap)) if !keymap.is_empty() => keymap,
        _ => stem,
    }
}
