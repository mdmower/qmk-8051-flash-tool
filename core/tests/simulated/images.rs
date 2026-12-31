// SPDX-License-Identifier: GPL-3.0-or-later

use std::io::{Cursor, Write};

use flash_core::image::ch555;
use flash_core::image::sh68f90a::{self, FIRMWARE_SIZE, MARKER};
use flash_core::protocol::evision::STEPPING_STONE;
use flash_core::{KEYBOARDS, Keyboard, UsbId};

use super::sim::sh68f90a::Sh68f90a;
use super::sim::{Chip, World, ch555::Ch555};

pub fn keyboard(target: &str) -> &'static Keyboard {
    KEYBOARDS
        .iter()
        .find(|keyboard| keyboard.target == target)
        .unwrap()
}

/// Returns non-repeating data that never contains any opcode or descriptor the image checks
/// look for.
pub fn filler(len: usize, seed: u32) -> Vec<u8> {
    let mut state = seed;
    (0..len)
        .map(|_| {
            state = state.wrapping_mul(0x0019_660D).wrapping_add(0x3C6E_F35F);
            (state >> 24) as u8 | 0x80
        })
        .collect()
}

fn device_descriptor(id: UsbId) -> [u8; 18] {
    let [vendor_low, vendor_high] = id.vendor.to_le_bytes();
    let [product_low, product_high] = id.product.to_le_bytes();
    [
        0x12,
        0x01,
        0x10,
        0x01,
        0x00,
        0x00,
        0x00,
        0x40,
        vendor_low,
        vendor_high,
        product_low,
        product_high,
        0x00,
        0x01,
        0x01,
        0x02,
        0x03,
        0x01,
    ]
}

fn put(flash: &mut [u8], address: usize, data: &[u8]) {
    flash[address..address + data.len()].copy_from_slice(data);
}

/// Embeds QMK's build timestamp (present only in VIA keymaps) into `image`.
pub fn put_build_date(image: &mut [u8], date: &str) {
    put(image, 0x0400, format!("{date}-16:41:07").as_bytes());
}

pub fn ch555_qmk(id: UsbId, len: usize) -> Vec<u8> {
    let mut image = filler(len, u32::from(id.product));
    put(&mut image, 0, &[0x02, 0x01, 0x00]);
    for vector in (0x0003..0x005C).step_by(8) {
        put(&mut image, vector, &[0x02, 0x01, 0x00]);
    }
    put(&mut image, 0x0100, &[0xC2, 0x95, 0x12, 0xF4, 0x00]);
    put(&mut image, 0x0200, &device_descriptor(id));
    image
}

pub fn ch555_stock() -> Vec<u8> {
    let mut flash = filler(ch555::FLASH_SIZE, 1);
    put(&mut flash, 0, &[0x02, 0x14, 0x21]);
    put(&mut flash, 0x10E0, &[0x45, 0x0C, 0x87, 0x76]);
    flash[0x27C0..0x2800].fill(0);
    put(&mut flash, 0x27C0, &[0xAA, 0x55, 0x33, 0xCC]);
    put(
        &mut flash,
        0x7000,
        &device_descriptor(keyboard("k580").stock_id),
    );
    flash[0xE280..0xF000].fill(0);
    flash
}

pub fn sinowealth_bootloader() -> Vec<u8> {
    let mut bootloader = filler(sh68f90a::FLASH_SIZE - FIRMWARE_SIZE, 2);
    put(&mut bootloader, 0, &[0xC2, 0xAF, 0x75, 0x81, 0x70]);
    let report = [
        0x06, 0x00, 0xFF, 0x09, 0x01, 0xA1, 0x01, 0x85, 0x06, 0x15, 0x00, 0x25, 0xFF, 0x19, 0x01,
        0x29, 0x02, 0x75, 0x08, 0x96, 0x01, 0x08, 0xB1, 0x02, 0xC0,
    ];
    put(&mut bootloader, 0x098F, &report);
    bootloader
}

pub fn sh68f90a_firmware(id: UsbId, len: usize) -> Vec<u8> {
    let mut image = filler(len, u32::from(id.product));
    image.resize(FIRMWARE_SIZE, 0);
    put(&mut image, 0, &[0x02, 0x01, 0x00]);
    put(
        &mut image,
        0x0100,
        &[0xC2, 0xAF, 0x75, 0xF0, 0xA5, 0x74, 0x5A, 0x02, 0xFF, 0x00],
    );
    put(&mut image, 0x0200, &device_descriptor(id));
    for address in (0x10F0..FIRMWARE_SIZE).step_by(0x2000) {
        put(&mut image, address, &[0xA5; 24]);
    }
    assert!(len < MARKER);
    image
}

pub fn intel_hex(data: &[u8]) -> Vec<u8> {
    let mut text = String::new();
    for (index, chunk) in data.chunks(16).enumerate() {
        let [high, low] = ((index * 16) as u16).to_be_bytes();
        let mut record = vec![chunk.len() as u8, high, low, 0];
        record.extend_from_slice(chunk);
        let sum = record.iter().fold(0u8, |sum, &byte| sum.wrapping_add(byte));
        record.push(sum.wrapping_neg());
        text.push(':');
        for byte in record {
            text += &format!("{byte:02X}");
        }
        text.push('\n');
    }
    text += ":00000001FF\n";
    text.into_bytes()
}

pub fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, contents) in files {
        zip.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(contents).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

/// Returns a zip matching the layout of a K580 release.
pub fn k580_release(default: &[u8], via: &[u8]) -> Vec<u8> {
    zip(&[
        ("redragon_k580_via.bin", via),
        ("redragon_k580_default.bin", default),
        ("redragon_k580_via.json", b"{}"),
        ("util/evision_wch_stone.bin", STEPPING_STONE),
        ("util/wch_isp.py", b"#!/usr/bin/env python3"),
    ])
}

/// Checksum of the settings data, verified by QMK on load.
pub fn settings_sum(data: &[u8]) -> u16 {
    data.iter().fold(0, |sum, &byte| {
        let doubled = u32::from(sum) * 2;
        (doubled as u16 + (doubled >> 16) as u16).wrapping_add(byte.into())
    })
}

/// Layout number in the header of every simulated settings slot.
pub const SETTINGS_LAYOUT: u16 = 0x0125;

/// Record embedded in QMK firmware describing the settings it loads.
#[derive(Clone, Copy)]
pub struct SettingsRecord {
    pub format: u8,
    pub size: u16,
    pub store_address: u16,
    pub layout: u16,
    pub magic: u16,
    pub keyboard_data_version: u32,
    pub arrangement: u32,
    pub via_magic: u16,
}

impl SettingsRecord {
    /// Returns a record for firmware that will load all of these settings.
    pub fn matching(eeprom: &[u8], store_address: u16) -> Self {
        Self {
            format: 2,
            size: eeprom.len() as u16,
            store_address,
            layout: SETTINGS_LAYOUT,
            magic: u16::from_le_bytes([eeprom[0], eeprom[1]]),
            keyboard_data_version: u32::from_le_bytes(eeprom[15..19].try_into().unwrap()),
            arrangement: 0,
            via_magic: 0,
        }
    }

    pub fn put(&self, image: &mut [u8]) {
        let mut record = b"QEEPROM".to_vec();
        record.push(self.format);
        for value in [self.size, self.store_address, self.layout, self.magic] {
            record.extend(value.to_le_bytes());
        }
        record.extend(self.keyboard_data_version.to_le_bytes());
        record.extend(self.arrangement.to_le_bytes());
        record.extend(self.via_magic.to_le_bytes());
        put(image, 0x0300, &record);
    }
}

/// End address of the SH68F90A settings store.
const STORE_END: usize = 0xEE00;

pub fn put_settings_slot(firmware: &mut [u8], sectors: usize, slot: usize, sequence: u16) {
    let data = filler(sectors * 512 - 16, u32::from(sequence));
    put_settings_slot_with(firmware, slot, sequence, &data);
}

/// Writes `data` into an SH68F90A settings slot (`data.len() + 16` must be a multiple of 512
/// bytes).
pub fn put_settings_slot_with(firmware: &mut [u8], slot: usize, sequence: u16, data: &[u8]) {
    let len = data.len() + 16;
    let sectors = len / 512;
    assert_eq!(len % 512, 0);
    let address = STORE_END - (2 - slot) * len;
    let mut header = [0; 16];
    header[..2].copy_from_slice(b"QE");
    header[2..4].copy_from_slice(&sequence.to_le_bytes());
    header[4..6].copy_from_slice(&settings_sum(data).to_le_bytes());
    header[7..9].copy_from_slice(&SETTINGS_LAYOUT.to_le_bytes());
    header[9] = sectors as u8;
    header[6] = 0xFF - header.iter().fold(0u8, |sum, &byte| sum.wrapping_add(byte));
    header[15] = 0xA5;
    put(firmware, address, data);
    put(firmware, address + len - 16, &header);
}

/// Returns the settings that SH68F90A firmware would load when each slot spans `sectors` sectors:
/// the slot with a valid header and the higher sequence number (compared modulo 2^16).
pub fn sh68f90a_loaded_settings(firmware: &[u8], sectors: usize) -> Option<Vec<u8>> {
    let len = sectors * 512;
    let slot = |index: usize| {
        let address = STORE_END - (2 - index) * len;
        let (data, header) = firmware[address..address + len].split_at(len - 16);
        let sum = header[..15]
            .iter()
            .fold(0u8, |sum, &byte| sum.wrapping_add(byte));
        let valid = header[..2] == *b"QE"
            && header[15] == 0xA5
            && sum == 0xFF
            && header[7..9] == SETTINGS_LAYOUT.to_le_bytes()
            && usize::from(header[9]) == sectors
            && header[4..6] == settings_sum(data).to_le_bytes();
        valid.then(|| (u16::from_le_bytes([header[2], header[3]]), data.to_vec()))
    };
    match (slot(0), slot(1)) {
        (Some((first, data)), Some((second, _))) if (first.wrapping_sub(second) as i16) > 0 => {
            Some(data)
        }
        (Some((_, data)), None) | (_, Some((_, data))) => Some(data),
        (None, None) => None,
    }
}

/// Writes a CH555 settings slot (data followed by a 64-byte header) at `address`, writing the
/// header only when `sequence` is given.
pub fn put_ch555_slot(flash: &mut [u8], address: usize, data: &[u8], sequence: Option<u16>) {
    put(flash, address, data);
    let Some(sequence) = sequence else {
        return;
    };
    let mut header = [0; 64];
    header[..2].copy_from_slice(b"QE");
    header[2..4].copy_from_slice(&sequence.to_le_bytes());
    header[4..6].copy_from_slice(&settings_sum(data).to_le_bytes());
    header[7..9].copy_from_slice(&SETTINGS_LAYOUT.to_le_bytes());
    header[9] = (data.len() / 64) as u8;
    header[6] = 0xFF - header.iter().fold(0u8, |sum, &byte| sum.wrapping_add(byte));
    header[63] = 0xA5;
    put(flash, address + data.len(), &header);
}

/// Returns the settings that CH555 firmware would load from a 2048-byte store at `address`: the
/// slot with a valid header and the higher sequence number (compared modulo 2^16).
pub fn ch555_loaded_settings(flash: &[u8], address: usize) -> Option<Vec<u8>> {
    const SIZE: usize = 2048;
    let slot = |index: usize| {
        let data = &flash[address + index * (SIZE + 64)..][..SIZE];
        let header = &flash[address + index * (SIZE + 64) + SIZE..][..64];
        let sum = header[..63]
            .iter()
            .fold(0u8, |sum, &byte| sum.wrapping_add(byte));
        let valid = header[..2] == *b"QE"
            && header[63] == 0xA5
            && sum == 0xFF
            && header[7..9] == SETTINGS_LAYOUT.to_le_bytes()
            && usize::from(header[9]) == SIZE / 64
            && header[4..6] == settings_sum(data).to_le_bytes();
        valid.then(|| (u16::from_le_bytes([header[2], header[3]]), data.to_vec()))
    };
    match (slot(0), slot(1)) {
        (Some((first, data)), Some((second, _))) if (first.wrapping_sub(second) as i16) > 0 => {
            Some(data)
        }
        (Some((_, data)), None) | (_, Some((_, data))) => Some(data),
        (None, None) => None,
    }
}

const UID: [u8; 8] = [0x12, 0x34, 0x56, 0x78, 0x00, 0x00, 0x9A, 0xBC];

pub fn ch555_chip(reads_after_jump: bool) -> Ch555 {
    Ch555::new(ch555_stock(), reads_after_jump, UID)
}

pub fn ch555_running(image: &[u8], id: UsbId, reads_after_jump: bool) -> World {
    let mut chip = ch555_chip(reads_after_jump);
    chip.flash[..ch555::CODE_SIZE].fill(0);
    put(&mut chip.flash, 0, image);
    chip.firmware.push((image.to_vec(), id));
    World::new(Chip::Ch555(chip))
}

pub fn sh68f90a_running(firmware: &[u8], id: UsbId) -> World {
    let chip = Sh68f90a::new(firmware, id, &sinowealth_bootloader());
    World::new(Chip::Sh68f90a(chip))
}
