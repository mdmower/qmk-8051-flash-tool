// SPDX-License-Identifier: GPL-3.0-or-later

//! Checks settings copied into new firmware against the record embedded in the image (defined
//! in `eeprom_code_flash_record.h` in `qmk-8051`). Older firmware and firmware without a
//! code-flash settings store have no record.

use super::store::{LAYOUT, MAGIC};
use crate::image::find;

/// Magic prefix and format number at the start of a settings record. Only format 2 is supported,
/// since no release used format 1.
const MARKER: &[u8] = b"QEEPROM\x02";
const FIELDS_LEN: usize = 18;

/// Offsets of QMK's magic number and the keyboard data version in the EEPROM.
const EEPROM_MAGIC: usize = 0;
const EEPROM_KEYBOARD_DATA_VERSION: usize = 15;

pub struct Record {
    pub(super) size: usize,
    pub(super) store_address: usize,
    pub(super) layout: u16,
    magic: u16,
    /// 0 if the firmware has no keyboard data.
    keyboard_data_version: u32,
    /// Identifier for VIA's layout format; builds sharing the same nonzero value store keymaps and
    /// macros at the same offsets with the same keycodes. 0 when VIA is disabled.
    pub(super) arrangement: u32,
    /// EEPROM offset of the build date VIA checks on startup, or 0 when VIA is disabled.
    pub(super) via_magic: usize,
}

impl Record {
    /// Returns `None` if the firmware has no record or the record format is unknown.
    pub fn find(firmware: &[u8]) -> Option<Self> {
        let start = find(firmware, MARKER)? + MARKER.len();
        let fields = firmware.get(start..start + FIELDS_LEN)?;
        Some(Self {
            size: le16(fields, 0)?.into(),
            store_address: le16(fields, 2)?.into(),
            layout: le16(fields, 4)?,
            magic: le16(fields, 6)?,
            keyboard_data_version: le32(fields, 8)?,
            arrangement: le32(fields, 12)?,
            via_magic: le16(fields, 16)?.into(),
        })
    }

    /// Returns whether the firmware will load the settings in the first store slot without
    /// resetting all of them.
    pub fn loads_settings(&self, firmware: &[u8]) -> bool {
        // If the settings size differs, the header will be at a different offset.
        let header = firmware
            .get(self.store_address + self.size..)
            .unwrap_or_default();
        header.starts_with(MAGIC)
            && le16(header, LAYOUT) == Some(self.layout)
            && le16(firmware, self.store_address + EEPROM_MAGIC) == Some(self.magic)
    }

    /// Returns whether the firmware will reset keyboard data (such as lighting) while keeping
    /// the rest of the settings.
    pub fn resets_keyboard_data(&self, firmware: &[u8]) -> bool {
        self.keyboard_data_version != 0
            && le32(firmware, self.store_address + EEPROM_KEYBOARD_DATA_VERSION)
                != Some(self.keyboard_data_version)
    }
}

fn le16(bytes: &[u8], at: usize) -> Option<u16> {
    let bytes = bytes.get(at..)?.first_chunk()?;
    Some(u16::from_le_bytes(*bytes))
}

fn le32(bytes: &[u8], at: usize) -> Option<u32> {
    let bytes = bytes.get(at..)?.first_chunk()?;
    Some(u32::from_le_bytes(*bytes))
}
