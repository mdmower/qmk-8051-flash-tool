// SPDX-License-Identifier: GPL-3.0-or-later

//! Copies saved QMK settings into a new image. The firmware keeps them in a two-slot store
//! below the end of the firmware region, which every flash erases, and loads the newest slot
//! with a valid header and checksum.

pub mod ch555;
mod record;
pub mod sh68f90a;

use std::fmt;

use crate::connected::{self, Connected, Running};
use crate::error::{Cause, Error, KeyboardState};
use crate::firmware::{Firmware, Image};
use crate::host::Host;
use crate::image::{Format, ImageError};
use crate::keyboard::Mcu;
use crate::operation;
use crate::protocol::Event;
use record::Record;

/// Magic bytes at the start of a slot header and the offset of its layout number.
const SLOT_MAGIC: &[u8] = b"QE";
const SLOT_LAYOUT: usize = 7;

/// Settings read from a keyboard running QMK.
pub struct SavedSettings {
    /// Settings file contents accepted by `merge`.
    pub file: Vec<u8>,
    /// False if the keyboard needs a replug to start its firmware.
    pub restarted: bool,
}

/// Returns whether `back_up` supports the firmware on this keyboard.
pub fn can_back_up(host: &mut dyn Host, keyboard: &Connected) -> bool {
    keyboard.running == Running::Qmk
        && keyboard.keyboards.iter().any(|model| model.keeps_settings)
        && (keyboard.mcu == Mcu::Sh68f90a || ch555::can_read(host, &keyboard.device))
}

/// Reads settings from the connected keyboard. The saved file contains only the settings on
/// CH555 keyboards, or the full flash on SH68F90A keyboards.
pub fn back_up(host: &mut dyn Host, report: &mut dyn FnMut(Event)) -> Result<SavedSettings, Error> {
    let unchanged = |cause: Cause| cause.with(KeyboardState::Unchanged);
    let keyboard = connected::find(host).map_err(unchanged)?;
    match keyboard.running {
        Running::Qmk => {}
        Running::Stock => return Err(unchanged(Cause::NoQmkSettings)),
        _ => return Err(unchanged(Cause::InBootloader)),
    }
    match keyboard.mcu {
        Mcu::Ch555 => Ok(SavedSettings {
            file: ch555::read(host)?.to_file(),
            restarted: true,
        }),
        Mcu::Sh68f90a => {
            let backup = operation::back_up(host, report)?;
            Ok(SavedSettings {
                file: backup.flash,
                restarted: backup.restarted,
            })
        }
    }
}

/// Returns `firmware` with the settings from `file` written into its store. Fails if an
/// embedded settings record shows the firmware will not load them.
pub fn merge(firmware: &Firmware, file: &[u8]) -> Result<Firmware, SettingsError> {
    if !firmware.is_qmk() {
        return Err(SettingsError::StockFirmware);
    }
    let image = match firmware.image() {
        Image::Ch555(image) => {
            let settings = ch555::Settings::from_file(file)?;
            Image::Ch555(ch555::merge(image, &settings)?)
        }
        Image::Sh68f90a(image) => {
            let saved =
                Firmware::parse(file, Format::Binary).map_err(|_| SettingsError::NotSettings)?;
            if saved.usb_id() != firmware.usb_id() {
                return Err(SettingsError::OtherKeyboard);
            }
            Image::Sh68f90a(sh68f90a::merge(image, file)?)
        }
    };
    let merged = contents(&image);
    if Record::find(merged).is_some_and(|record| !record.loads_settings(merged)) {
        return Err(SettingsError::Incompatible);
    }
    Ok(firmware.with_image(image))
}

/// Describes which settings in `file` will be reset by the firmware returned from `merge`.
pub fn notices(merged: &Firmware, file: &[u8]) -> Vec<&'static str> {
    let mut notices = Vec::new();
    if resets_keyboard_data(merged) {
        notices.push(
            "This firmware will reset your lighting and some other keyboard settings to their \
             defaults because it stores them differently.",
        );
    }
    if via_resets_layout(merged, file) {
        notices.push(
            "VIA will reset your key layout and macros because this firmware has a different build \
             date. To keep them, export your layout in VIA first.",
        );
    }
    notices
}

/// Returns whether firmware returned by `merge` will reset lighting and other
/// keyboard-specific settings while keeping the rest. Always `false` if the firmware has no
/// settings record.
pub fn resets_keyboard_data(merged: &Firmware) -> bool {
    let merged = contents(merged.image());
    Record::find(merged).is_some_and(|record| record.resets_keyboard_data(merged))
}

fn contents(image: &Image) -> &[u8] {
    match image {
        Image::Ch555(image) => image.data(),
        Image::Sh68f90a(image) => image.firmware(),
    }
}

/// Returns whether VIA will reset the key layout and macros in these settings. VIA resets
/// them whenever the firmware's build date differs from the one stored with the layout; all
/// other settings are kept.
pub fn via_resets_layout(firmware: &Firmware, file: &[u8]) -> bool {
    let Image::Sh68f90a(image) = firmware.image() else {
        return false;
    };
    let old = via_build_date(file);
    old.is_some() && old != via_build_date(image.firmware())
}

/// Finds QMK's build timestamp (e.g., `2026-12-19-16:41:07`), present only in firmware with
/// VIA, and returns the date (the only part VIA compares).
fn via_build_date(flash: &[u8]) -> Option<&[u8]> {
    const PATTERN: &[u8] = b"2000-00-00-00:00:00";
    const DATE_LEN: usize = 10;
    let timestamp = flash.windows(PATTERN.len()).find(|window| {
        window.starts_with(b"20")
            && window.iter().zip(PATTERN).all(|(byte, pattern)| {
                byte == pattern || pattern.is_ascii_digit() && byte.is_ascii_digit()
            })
    })?;
    Some(&timestamp[..DATE_LEN])
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsError {
    NotSettings,
    StockFirmware,
    Backup(ImageError),
    NotSaved,
    TwoStores,
    OtherKeyboard,
    Overlap,
    Incompatible,
}

impl fmt::Display for SettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotSettings => write!(f, "This is not a settings file"),
            Self::StockFirmware => write!(f, "Settings can only be copied into QMK firmware"),
            Self::Backup(error) => write!(f, "Invalid backup: {error}"),
            Self::NotSaved => write!(f, "The backup has no saved QMK settings"),
            Self::TwoStores => write!(f, "The backup has settings from two different keymaps"),
            Self::OtherKeyboard => write!(f, "The settings are from a different keyboard"),
            Self::Overlap => write!(
                f,
                "The firmware does not leave enough room for these settings"
            ),
            Self::Incompatible => write!(f, "The new firmware cannot load these settings"),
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
