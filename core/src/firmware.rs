// SPDX-License-Identifier: GPL-3.0-or-later

//! Firmware files for supported keyboards.

use std::fmt;

use crate::host::UsbId;
use crate::image::{Format, ImageError, Kind, ch555, hex, sh68f90a, usb_ids_in};
use crate::keyboard::{KEYBOARDS, Keyboard, Mcu, any_of};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Image {
    Ch555(ch555::Image),
    Sh68f90a(sh68f90a::Image),
}

/// A validated QMK image or full-flash backup for at least one supported keyboard.
#[derive(Clone, Debug)]
pub struct Firmware {
    image: Image,
    keyboards: Vec<&'static Keyboard>,
    usb_id: UsbId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FirmwareError {
    Image(ImageError),
    UnknownKeyboard,
}

impl From<ImageError> for FirmwareError {
    fn from(error: ImageError) -> Self {
        Self::Image(error)
    }
}

impl fmt::Display for FirmwareError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Image(error) => error.fmt(f),
            Self::UnknownKeyboard => {
                write!(f, "This file is not firmware for a supported keyboard")
            }
        }
    }
}

impl std::error::Error for FirmwareError {}

impl Firmware {
    pub fn parse(bytes: &[u8], format: Format) -> Result<Self, FirmwareError> {
        let decoded;
        let flash = match format {
            Format::Binary => bytes,
            Format::IntelHex => {
                decoded = hex::parse(bytes, sh68f90a::FLASH_SIZE)?;
                &decoded
            }
        };
        let (usb_id, keyboards) =
            keyboards_for(&usb_ids_in(flash)).ok_or(FirmwareError::UnknownKeyboard)?;
        let image = match keyboards[0].mcu {
            Mcu::Ch555 => Image::Ch555(ch555::Image::parse(flash)?),
            Mcu::Sh68f90a => Image::Sh68f90a(sh68f90a::Image::parse(bytes, format)?),
        };
        Ok(Self {
            image,
            keyboards,
            usb_id,
        })
    }

    pub fn kind(&self) -> Kind {
        match &self.image {
            Image::Ch555(image) => image.kind(),
            Image::Sh68f90a(image) => image.kind(),
        }
    }

    pub fn mcu(&self) -> Mcu {
        self.keyboards[0].mcu
    }

    /// Returns the keyboards this firmware could be for. QMK images match a single keyboard,
    /// while multiple keyboards share each stock USB ID.
    pub fn keyboards(&self) -> &[&'static Keyboard] {
        &self.keyboards
    }

    /// Returns the keyboard's USB ID after this firmware is flashed.
    pub fn usb_id(&self) -> UsbId {
        self.usb_id
    }

    pub fn is_qmk(&self) -> bool {
        self.keyboards[0].qmk_id == self.usb_id
    }

    pub fn image(&self) -> &Image {
        &self.image
    }

    /// Returns a short description of the file, such as "a QMK firmware backup". Stock images
    /// without a bootloader can come from a vendor updater instead of a keyboard dump, so they are
    /// not called backups.
    pub fn contents(&self) -> &'static str {
        match (self.is_qmk(), self.kind()) {
            (true, Kind::Firmware) => "QMK firmware",
            (true, Kind::Backup) => "a QMK firmware backup",
            (false, Kind::Firmware) => "stock firmware",
            (false, Kind::Backup) => "a stock firmware backup",
        }
    }

    pub(crate) fn with_image(&self, image: Image) -> Self {
        Self {
            image,
            ..self.clone()
        }
    }
}

/// For example, "QMK firmware for the Redragon K580RGB Vata".
impl fmt::Display for Firmware {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} for the {}", self.contents(), any_of(&self.keyboards))
    }
}

/// Returns the keyboards matching one of these IDs. Prefers QMK IDs, since each belongs to
/// a single keyboard.
fn keyboards_for(ids: &[UsbId]) -> Option<(UsbId, Vec<&'static Keyboard>)> {
    let with = |id_of: fn(&Keyboard) -> UsbId| {
        let id = *ids
            .iter()
            .find(|id| KEYBOARDS.iter().any(|keyboard| id_of(keyboard) == **id))?;
        let keyboards = KEYBOARDS.iter().filter(|keyboard| id_of(keyboard) == id);
        Some((id, keyboards.collect()))
    };
    with(|keyboard| keyboard.qmk_id).or_else(|| with(|keyboard| keyboard.stock_id))
}
