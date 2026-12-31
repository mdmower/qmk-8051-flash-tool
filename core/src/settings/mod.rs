// SPDX-License-Identifier: GPL-3.0-or-later

//! Preserves saved QMK settings when flashing new firmware. QMK stores its EEPROM in a two-slot
//! region near the end of code flash, which every flash erases; this module copies that store from
//! a backup into the new image. CH555 keyboards also keep lighting and other settings in data
//! flash, whose handling is determined by `data_flash`.

pub mod ch555;
mod record;
pub(crate) mod store;

use std::fmt;

use crate::connected::{Connected, Running};
use crate::error::{Cause, Error, KeyboardState};
use crate::firmware::{Firmware, Image};
use crate::host::Host;
use crate::image::{Format, ImageError, Kind};
use crate::keyboard::Mcu;
use crate::operation;
use crate::protocol::Event;
use record::Record;

/// Action to take on a CH555 keyboard's data flash (other MCUs have no data flash).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DataFlash {
    Keep,
    Erase,
    Write(Vec<u8>),
}

/// Settings read from a keyboard running QMK.
pub struct SavedSettings {
    /// Keyboard backup bytes that can be passed to `merge` as a settings file.
    pub file: Vec<u8>,
    /// False if the keyboard needs a replug to start its firmware.
    pub restarted: bool,
}

/// Checks whether the connected keyboard's settings can be read, returning the reason if not.
pub fn check_readable(host: &mut dyn Host, keyboard: &Connected) -> Result<(), Cause> {
    match keyboard.running {
        Running::Qmk => operation::check_backup(host, keyboard),
        Running::Stock => Err(Cause::NoQmkSettings),
        _ => Err(Cause::InBootloader),
    }
}

/// Reads a settings backup from the connected keyboard (which must be running QMK).
pub fn back_up(host: &mut dyn Host, report: &mut dyn FnMut(Event)) -> Result<SavedSettings, Error> {
    let unchanged = |cause: Cause| cause.with(KeyboardState::Unchanged);
    let keyboard = crate::connected::find(host).map_err(unchanged)?;
    match keyboard.running {
        Running::Qmk => {}
        Running::Stock => return Err(unchanged(Cause::NoQmkSettings)),
        _ => return Err(unchanged(Cause::InBootloader)),
    }
    let backup = operation::back_up(host, report)?;
    Ok(SavedSettings {
        file: backup.flash,
        restarted: backup.restarted,
    })
}

/// Returns a copy of `firmware` with any existing settings replaced by those from `file`, which
/// must be a QMK backup. When both builds share the same VIA layout arrangement, the new firmware's
/// build date is written into the saved layout so VIA keeps it. Fails if an embedded settings
/// record indicates the firmware will not load the backup's settings.
pub fn merge(firmware: &Firmware, file: &[u8]) -> Result<Firmware, SettingsError> {
    let saved = settings_file(firmware, file)?;
    let source = contents(saved.image());
    let format = store::Format::for_mcu(firmware.mcu());
    let Some(slot) = format.newest(source)? else {
        // On CH555, settings may reside only in data flash.
        return match firmware.mcu() {
            Mcu::Ch555 => Ok(with_data_flash(&reset(firmware)?, &saved)),
            Mcu::Sh68f90a => Err(SettingsError::NotSaved),
        };
    };
    let mut data = without_settings(firmware)?;
    let address = format.start(slot.len);
    let end = address + slot.len;
    if data.len() < end {
        data.resize(end, 0);
    }
    if data[address..format.end.min(data.len())]
        .iter()
        .any(|&byte| byte != 0)
    {
        return Err(SettingsError::Overlap);
    }
    data[address..end].copy_from_slice(&source[slot.address..slot.address + slot.len]);
    keep_via_layout(&mut data, address, slot.len, source, format);
    let merged = with_data_flash(&with_contents(firmware, data)?, &saved);
    let merged_contents = contents(merged.image());
    if Record::find(merged_contents).is_some_and(|record| !record.loads_settings(merged_contents)) {
        return Err(SettingsError::Incompatible);
    }
    Ok(merged)
}

/// Returns a copy of `firmware` stripped of saved settings so the keyboard starts with defaults.
pub fn reset(firmware: &Firmware) -> Result<Firmware, SettingsError> {
    if !firmware.is_qmk() {
        return Err(SettingsError::StockFirmware);
    }
    let reset = with_contents(firmware, without_settings(firmware)?)?;
    Ok(match reset.image() {
        Image::Ch555(image) => reset.with_image(Image::Ch555(image.with_data_flash(None))),
        Image::Sh68f90a(_) => reset,
    })
}

/// Determines what to do with data flash when flashing `firmware` without keeping the keyboard's
/// current settings. QMK images carrying data flash contents (from a backup or `merge`) write those
/// contents; any other CH555 firmware erases data flash.
pub fn data_flash(firmware: &Firmware) -> DataFlash {
    match firmware.image() {
        Image::Ch555(image) => match image.data_flash() {
            Some(data) if firmware.is_qmk() => DataFlash::Write(data.to_vec()),
            _ => DataFlash::Erase,
        },
        Image::Sh68f90a(_) => DataFlash::Keep,
    }
}

/// Copies the data flash contents from `saved` (a CH555 backup) into `firmware`.
fn with_data_flash(firmware: &Firmware, saved: &Firmware) -> Firmware {
    match (firmware.image(), saved.image()) {
        (Image::Ch555(image), Image::Ch555(saved)) => {
            firmware.with_image(Image::Ch555(image.with_data_flash(saved.data_flash())))
        }
        _ => firmware.clone(),
    }
}

/// Parses `file` as a backup of the keyboard targeted by `firmware`.
fn settings_file(firmware: &Firmware, file: &[u8]) -> Result<Firmware, SettingsError> {
    if !firmware.is_qmk() {
        return Err(SettingsError::StockFirmware);
    }
    let saved = Firmware::parse(file, Format::Binary).map_err(|_| SettingsError::NotSettings)?;
    if saved.kind() != Kind::Backup || !saved.is_qmk() {
        return Err(SettingsError::NotSettings);
    }
    if saved.usb_id() != firmware.usb_id() {
        return Err(SettingsError::OtherKeyboard);
    }
    Ok(saved)
}

/// Returns the firmware region of `firmware` with any settings store zeroed out. Even a plain
/// firmware file can contain a store if it was cut from a backup.
fn without_settings(firmware: &Firmware) -> Result<Vec<u8>, SettingsError> {
    let mut data = contents(firmware.image()).to_vec();
    let format = store::Format::for_mcu(firmware.mcu());
    let slot_len = match Record::find(&data) {
        Some(record) => format.store(&record),
        None => format.newest(&data)?.map(|slot| slot.len),
    };
    let end = format.end.min(data.len());
    if let Some(slot_len) = slot_len
        && let Some(store) = data.get_mut(format.start(slot_len)..end)
    {
        store.fill(0);
    }
    Ok(data)
}

fn with_contents(firmware: &Firmware, data: Vec<u8>) -> Result<Firmware, SettingsError> {
    let image = match firmware.image() {
        Image::Ch555(image) => Image::Ch555(image.with_data(data).map_err(SettingsError::Backup)?),
        Image::Sh68f90a(image) => {
            Image::Sh68f90a(image.with_firmware(data).map_err(SettingsError::Backup)?)
        }
    };
    Ok(firmware.with_image(image))
}

/// Replaces the VIA build date in the slot at `address` with the build date from `data` so VIA
/// preserves the saved layout, provided `source` and `data` share the same VIA layout arrangement.
/// Leaves the saved date unchanged if it does not already match `source`, since VIA would reset the
/// layout anyway. When the arrangements differ, invalidates the saved date so VIA resets the
/// layout.
fn keep_via_layout(
    data: &mut [u8],
    address: usize,
    slot_len: usize,
    source: &[u8],
    format: store::Format,
) {
    let (Some(old), Some(new)) = (Record::find(source), Record::find(data)) else {
        return;
    };
    let is_same = old.arrangement != 0
        && old.arrangement == new.arrangement
        && format.slot_len(new.size) == slot_len;
    let (Some(old_date), Some(new_date)) = (via_date(source), via_date(data)) else {
        return;
    };
    let at = address + new.via_magic;
    let end = at + new_date.len();
    if new.via_magic == 0 || end > address + new.size.min(slot_len) {
        return;
    }
    if is_same {
        if data[at..end] != old_date {
            return;
        }
        data[at..end].copy_from_slice(&new_date);
    } else {
        // VIA's magic only encodes the build date (year, month, day), so a different build from the
        // same day would otherwise keep an incompatible layout.
        data[at..end].fill(0xFF);
    }
    format.reseal(&mut data[address..address + slot_len]);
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
            "This firmware won't keep your VIA key layout and macros. To save them, export your \
             layout in VIA first.",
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

/// Reports whether `merged` (returned by `merge`) will lose the VIA key layout and macros from
/// `file` on boot. VIA resets them whenever their saved build date differs from the firmware's own,
/// while keeping all other settings. Non-VIA firmware does not keep them at all.
pub fn via_resets_layout(merged: &Firmware, file: &[u8]) -> bool {
    if via_date(file).is_none() {
        return false;
    }
    let merged = contents(merged.image());
    let Some(new_date) = via_date(merged) else {
        return true;
    };
    match Record::find(merged).filter(|record| record.via_magic != 0) {
        Some(record) => {
            let at = record.store_address + record.via_magic;
            merged.get(at..at + new_date.len()) != Some(&new_date)
        }
        None => via_date(file) != Some(new_date),
    }
}

/// Extracts QMK's build timestamp (e.g., `2026-12-19-16:41:07`), which is only embedded in VIA
/// builds, and encodes the date in VIA's format: two-digit year, month, and day as three BCD bytes.
fn via_date(flash: &[u8]) -> Option<[u8; 3]> {
    const PATTERN: &[u8] = b"2000-00-00-00:00:00";
    let timestamp = flash.windows(PATTERN.len()).find(|window| {
        window.starts_with(b"20")
            && window.iter().zip(PATTERN).all(|(byte, pattern)| {
                byte == pattern || pattern.is_ascii_digit() && byte.is_ascii_digit()
            })
    })?;
    let bcd = |at: usize| (timestamp[at] & 0x0F) << 4 | timestamp[at + 1] & 0x0F;
    Some([bcd(2), bcd(5), bcd(8)])
}

fn contents(image: &Image) -> &[u8] {
    match image {
        Image::Ch555(image) => image.data(),
        Image::Sh68f90a(image) => image.firmware(),
    }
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
            Self::NotSettings => write!(f, "This is not a backup of a keyboard running QMK"),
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
