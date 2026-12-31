// SPDX-License-Identifier: GPL-3.0-or-later

pub mod ch555;
pub(crate) mod hex;
pub mod sh68f90a;

use std::fmt;

use crate::host::UsbId;

/// `Backup` is a copy of the full 64 KB flash; only its firmware region is written to the
/// keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Firmware,
    Backup,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Binary,
    IntelHex,
}

impl Format {
    pub fn from_file_name(name: &str) -> Self {
        let name = name.to_ascii_lowercase();
        if name.ends_with(".hex") || name.ends_with(".ihx") {
            Self::IntelHex
        } else {
            Self::Binary
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageError {
    Size(usize),
    HexRecord {
        line: usize,
    },
    NoData,
    OutsideFlash,
    NoResetJump,
    ResetTarget(u16),
    /// The reset vector jumps into code that re-enters the bootloader.
    ResetLoop(u16),
    InterruptVector(u16),
    NoBootloaderEntry,
    NoBootloader,
    FlashLayout,
    MarkerInUse,
    ReservedRange(u16),
    NoBootMarker,
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Size(size) => write!(f, "{size} bytes is not a valid image or backup size"),
            Self::HexRecord { line } => write!(f, "Line {line} is not a valid Intel HEX record"),
            Self::NoData => write!(f, "The file contains no data"),
            Self::OutsideFlash => write!(f, "The image has data outside the firmware region"),
            Self::NoResetJump => write!(f, "The image does not start with a jump instruction"),
            Self::ResetTarget(address) => {
                write!(
                    f,
                    "The image starts with a jump to 0x{address:04X}, which is outside the firmware"
                )
            }
            Self::ResetLoop(address) => write!(
                f,
                "The image starts with a jump to 0x{address:04X}, which would start the bootloader \
                 instead of the firmware"
            ),
            Self::InterruptVector(address) => {
                write!(f, "Invalid interrupt vector at 0x{address:04X}")
            }
            Self::NoBootloaderEntry => write!(
                f,
                "The image has no code to enter the bootloader, so you would not be able to flash the keyboard again"
            ),
            Self::NoBootloader => write!(f, "The backup does not contain the Evision bootloader"),
            Self::FlashLayout => write!(
                f,
                "This is a flash dump from a hardware programmer: address 0 jumps to the bootloader instead of the firmware"
            ),
            Self::MarkerInUse => write!(
                f,
                "The image has data in 0xEFFB-0xEFFF, which is reserved for the bootloader"
            ),
            Self::ReservedRange(address) => {
                write!(
                    f,
                    "The reserved range at 0x{address:04X} is not filled with 0xA5"
                )
            }
            Self::NoBootMarker => write!(f, "The backup has no boot marker at 0x27C0"),
        }
    }
}

impl std::error::Error for ImageError {}

pub(crate) const LJMP: u8 = 0x02;

pub(crate) fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn be16(bytes: &[u8]) -> u16 {
    u16::from_be_bytes([bytes[0], bytes[1]])
}

/// Returns the unique USB IDs found in an image's device descriptors, in address order.
pub(crate) fn usb_ids_in(image: &[u8]) -> Vec<UsbId> {
    const DESCRIPTOR_LEN: usize = 18;
    let mut ids = Vec::new();
    for descriptor in image.windows(DESCRIPTOR_LEN) {
        let le16 = |at: usize| u16::from_le_bytes([descriptor[at], descriptor[at + 1]]);
        let is_device = descriptor.starts_with(&[0x12, 0x01])
            && matches!(le16(2), 0x0100 | 0x0110 | 0x0200 | 0x0201 | 0x0210)
            && matches!(descriptor[7], 8 | 16 | 32 | 64);
        let id = UsbId::new(le16(8), le16(10));
        if is_device && !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}
