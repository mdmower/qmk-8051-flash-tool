// SPDX-License-Identifier: GPL-3.0-or-later

//! Settings for SH68F90A keyboards, extracted from a full flash backup.

use super::{SettingsError, store_sum};
use crate::image::Format;
use crate::image::sh68f90a::{Image, MARKER};

const SECTOR: usize = 512;
/// Last sector boundary below the marker. Every keymap's store ends here, though its size
/// varies by keymap.
const STORE_END: usize = MARKER / SECTOR * SECTOR;
const HEADER_LEN: usize = 16;

/// A slot, with its header in the last 16 bytes.
struct Slot {
    address: usize,
    sectors: usize,
}

/// Returns the image with the backup's newest settings written into the store's first slot. If
/// the new firmware expects a different size or layout, it ignores them and falls back to
/// defaults.
pub fn merge(image: &Image, backup: &[u8]) -> Result<Image, SettingsError> {
    let backup = Image::parse(backup, Format::Binary).map_err(SettingsError::Backup)?;
    let slot = newest_slot(backup.firmware())?;
    let len = slot.sectors * SECTOR;
    let store = STORE_END - 2 * len..STORE_END;
    let mut merged = image.clone();
    let firmware = merged.firmware_mut();
    if firmware[store.clone()].iter().any(|&byte| byte != 0) {
        return Err(SettingsError::Overlap);
    }
    firmware[store.start..store.start + len]
        .copy_from_slice(&backup.firmware()[slot.address..slot.address + len]);
    Ok(merged)
}

/// Finds the slot the backed-up firmware would load. Since the store size is unknown, this
/// checks every possible size.
fn newest_slot(firmware: &[u8]) -> Result<Slot, SettingsError> {
    let mut newest = None;
    for sectors in 1..=STORE_END / (2 * SECTOR) {
        let first = sequence_number(firmware, sectors, 0);
        let second = sequence_number(firmware, sectors, 1);
        let slots_back = match (first, second) {
            (None, None) => continue,
            (Some(_), None) => 2,
            (None, Some(_)) => 1,
            // Sequence numbers wrap around after 0xFFFF.
            (Some(first), Some(second)) => match first.wrapping_sub(second) {
                1..0x8000 => 2,
                _ => 1,
            },
        };
        if newest.is_some() {
            return Err(SettingsError::TwoStores);
        }
        newest = Some(Slot {
            address: STORE_END - slots_back * sectors * SECTOR,
            sectors,
        });
    }
    newest.ok_or(SettingsError::NotSaved)
}

/// Returns the slot's sequence number, or `None` if the slot is invalid.
fn sequence_number(firmware: &[u8], sectors: usize, slot: usize) -> Option<u16> {
    let len = sectors * SECTOR;
    let address = STORE_END - (2 - slot) * len;
    let (data, header) = firmware[address..address + len].split_at(len - HEADER_LEN);
    let le16 = |at: usize| u16::from_le_bytes([header[at], header[at + 1]]);
    let sum = header[..HEADER_LEN - 1]
        .iter()
        .fold(0u8, |sum, &byte| sum.wrapping_add(byte));
    let valid = header.starts_with(b"QE")
        && header[HEADER_LEN - 1] == 0xA5
        && usize::from(header[9]) == sectors
        && sum == 0xFF
        && store_sum(data) == le16(4);
    valid.then(|| le16(2))
}
