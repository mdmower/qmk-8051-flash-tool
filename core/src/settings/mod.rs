// SPDX-License-Identifier: GPL-3.0-or-later

//! Copies saved QMK settings into a new image. The firmware keeps them in a two-slot store
//! below the end of the firmware region, which every flash erases, and loads the newest slot
//! with a valid header and checksum.

pub mod ch555;
pub mod sh68f90a;

use std::fmt;

use crate::image::ImageError;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsError {
    Backup(ImageError),
    NotSaved,
    TwoStores,
    OtherKeyboard,
    Overlap,
}

impl fmt::Display for SettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backup(error) => write!(f, "Invalid backup: {error}"),
            Self::NotSaved => write!(f, "The backup has no saved QMK settings"),
            Self::TwoStores => write!(f, "The backup has settings from two different keymaps"),
            Self::OtherKeyboard => write!(f, "The settings are from a different keyboard"),
            Self::Overlap => write!(
                f,
                "The firmware does not leave enough room for these settings"
            ),
        }
    }
}

impl std::error::Error for SettingsError {}

/// Computes a slot's checksum using the same algorithm as the firmware.
fn store_sum(data: &[u8]) -> u16 {
    data.iter().fold(0u16, |sum, &byte| {
        sum.rotate_left(1).wrapping_add(byte.into())
    })
}
