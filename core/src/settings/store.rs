// SPDX-License-Identifier: GPL-3.0-or-later

//! Two-slot store for QMK's EEPROM in code flash. The store ends at a fixed MCU-specific address,
//! and each slot holds the EEPROM data followed by a header. The firmware writes the header last
//! and, on startup, loads its EEPROM contents from the valid slot with the higher sequence number.

use super::SettingsError;
use super::record::Record;
use crate::image::sh68f90a::MARKER;
use crate::keyboard::Mcu;

pub(super) const MAGIC: &[u8] = b"QE";
const SEQUENCE: usize = 2;
const SUM: usize = 4;
const CHECK: usize = 6;
pub(super) const LAYOUT: usize = 7;
const UNITS: usize = 9;
const VALID: u8 = 0xA5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Format {
    /// End address of the second slot.
    pub end: usize,
    /// Flash page or sector size; slot lengths are multiples of this unit.
    unit: usize,
    header_len: usize,
    /// Whether header byte 9 counts units for the entire slot rather than just the EEPROM data.
    counts_header: bool,
}

/// CH555 layout: 64-byte pages, a separate header page after the EEPROM, placed at the end of the
/// firmware region.
pub(crate) const CH555: Format = Format {
    end: 0xF000,
    unit: 64,
    header_len: 64,
    counts_header: false,
};

/// SH68F90A layout: 512-byte sectors, with the header in the last 16 bytes of each slot, ending at
/// the last sector boundary below the bootloader marker.
pub(crate) const SH68F90A: Format = Format {
    end: MARKER / 512 * 512,
    unit: 512,
    header_len: 16,
    counts_header: true,
};

/// A single EEPROM slot in the firmware region: `len` bytes starting at `address`, ending with its
/// header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Slot {
    pub address: usize,
    pub len: usize,
}

impl Format {
    pub fn for_mcu(mcu: Mcu) -> Self {
        match mcu {
            Mcu::Ch555 => CH555,
            Mcu::Sh68f90a => SH68F90A,
        }
    }

    /// Returns the byte length of one slot holding `size` bytes of EEPROM.
    pub fn slot_len(self, size: usize) -> usize {
        size + self.header_len
    }

    /// Returns the starting address of the first slot.
    pub fn start(self, slot_len: usize) -> usize {
        self.end - 2 * slot_len
    }

    /// Returns the store described by `record`, if `record` matches this format.
    pub fn store(self, record: &Record) -> Option<usize> {
        let slot_len = self.slot_len(record.size);
        let is_valid = record.size != 0
            && slot_len.is_multiple_of(self.unit)
            && 2 * slot_len <= self.end
            && record.store_address == self.start(slot_len);
        is_valid.then_some(slot_len)
    }

    /// Finds the active slot that the firmware in `flash` (the firmware region) would load. Uses
    /// the embedded settings record when present; otherwise tries every possible slot length and
    /// fails if more than one length yields a valid slot.
    pub fn newest(self, flash: &[u8]) -> Result<Option<Slot>, SettingsError> {
        if let Some(record) = Record::find(flash)
            && let Some(slot_len) = self.store(&record)
        {
            return Ok(self.newest_of_len(flash, slot_len, Some(record.layout)));
        }
        let mut found = None;
        let mut slot_len = self.unit;
        while 2 * slot_len <= self.end {
            if slot_len > self.header_len
                && let Some(slot) = self.newest_of_len(flash, slot_len, None)
            {
                if found.is_some() {
                    return Err(SettingsError::TwoStores);
                }
                found = Some(slot);
            }
            slot_len += self.unit;
        }
        Ok(found)
    }

    fn newest_of_len(self, flash: &[u8], slot_len: usize, layout: Option<u16>) -> Option<Slot> {
        let first = self.start(slot_len);
        let second = first + slot_len;
        let sequence = |address| {
            self.sequence(
                flash,
                Slot {
                    address,
                    len: slot_len,
                },
                layout,
            )
        };
        // The firmware compares sequence numbers modulo 2^16.
        let address = match (sequence(first), sequence(second)) {
            (None, None) => return None,
            (Some(_), None) => first,
            (None, Some(_)) => second,
            (Some(first_sequence), Some(second_sequence)) => {
                if first_sequence.wrapping_sub(second_sequence) as i16 > 0 {
                    first
                } else {
                    second
                }
            }
        };
        Some(Slot {
            address,
            len: slot_len,
        })
    }

    /// Returns the sequence number of `slot` if the firmware would accept it as valid.
    fn sequence(self, flash: &[u8], slot: Slot, layout: Option<u16>) -> Option<u16> {
        let bytes = flash.get(slot.address..slot.address + slot.len)?;
        let (data, header) = bytes.split_at(slot.len - self.header_len);
        let units = if self.counts_header {
            slot.len
        } else {
            data.len()
        } / self.unit;
        let is_valid = header.starts_with(MAGIC)
            && header[self.header_len - 1] == VALID
            && header[CHECK] == check(header)
            && usize::from(header[UNITS]) == units
            && le16(header, SUM) == sum(data)
            && layout.is_none_or(|layout| le16(header, LAYOUT) == layout);
        is_valid.then(|| le16(header, SEQUENCE))
    }

    /// Updates the slot's checksum and check byte after modifying its EEPROM data.
    pub fn reseal(self, slot: &mut [u8]) {
        let (data, header) = slot.split_at_mut(slot.len() - self.header_len);
        header[SUM..SUM + 2].copy_from_slice(&sum(data).to_le_bytes());
        header[CHECK] = check(header);
    }
}

/// Computes the firmware's EEPROM checksum.
fn sum(data: &[u8]) -> u16 {
    data.iter().fold(0u16, |sum, &byte| {
        sum.rotate_left(1).wrapping_add(byte.into())
    })
}

/// 0xFF minus the sum of all header bytes except the check byte and the last byte.
fn check(header: &[u8]) -> u8 {
    let sum = header[..header.len() - 1]
        .iter()
        .enumerate()
        .filter(|&(index, _)| index != CHECK)
        .fold(0u8, |sum, (_, &byte)| sum.wrapping_add(byte));
    0xFF - sum
}

fn le16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}
