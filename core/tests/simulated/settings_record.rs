// SPDX-License-Identifier: GPL-3.0-or-later

//! Tests checking saved settings against the record in new firmware.

use flash_core::firmware::Firmware;
use flash_core::image::Format;
use flash_core::settings::{self, SettingsError};

use crate::images::{
    SETTINGS_LAYOUT, SettingsRecord, ch555_qmk, ch555_running, filler, keyboard, put_settings_slot,
    sh68f90a_firmware, sinowealth_bootloader,
};
use crate::sim::ch555::Store;

/// A settings file and firmware for the same keyboard.
struct Saved {
    file: Vec<u8>,
    eeprom: Vec<u8>,
    image: Vec<u8>,
    store_address: u16,
    /// Size and address of an alternate settings store that fits this keyboard.
    other_size: (u16, u16),
}

fn k668() -> Saved {
    let image = sh68f90a_firmware(keyboard("k668").qmk_id, 0xD800);
    let mut file = image.clone();
    put_settings_slot(&mut file, 4, 0, 7);
    file.extend(sinowealth_bootloader());
    Saved {
        file,
        eeprom: filler(2032, 7),
        image,
        store_address: 0xDE00,
        other_size: (496, 0xEA00),
    }
}

fn k580() -> Saved {
    let id = keyboard("k580").qmk_id;
    let image = ch555_qmk(id, 0x3000);
    let eeprom = filler(2048, 5);
    let mut world = ch555_running(&image, id, false);
    world.ch555().store = Some(Store {
        address: 0xDF80,
        layout: SETTINGS_LAYOUT,
        eeprom: eeprom.clone(),
        changes: false,
    });
    Saved {
        file: settings::back_up(&mut world, &mut |_| {}).unwrap().file,
        eeprom,
        image,
        store_address: 0xDF80,
        other_size: (1024, 0xE780),
    }
}

/// Merges `saved` into firmware whose record matches it except for `change`. Returns whether
/// the firmware will reset keyboard data.
fn merge(saved: &Saved, change: impl Fn(&mut SettingsRecord)) -> Result<bool, SettingsError> {
    let mut record = SettingsRecord::matching(&saved.eeprom, saved.store_address);
    change(&mut record);
    let mut image = saved.image.clone();
    record.put(&mut image);
    let firmware = Firmware::parse(&image, Format::Binary).unwrap();
    let merged = settings::merge(&firmware, &saved.file)?;
    Ok(settings::resets_keyboard_data(&merged))
}

#[test]
fn accepts_settings_that_match_the_record() {
    for saved in [k668(), k580()] {
        assert_eq!(merge(&saved, |_| {}), Ok(false));
    }
}

#[test]
fn rejects_settings_the_firmware_would_not_load() {
    for saved in [k668(), k580()] {
        let incompatible = Err(SettingsError::Incompatible);
        let (size, store_address) = saved.other_size;
        let resized = |record: &mut SettingsRecord| {
            record.size = size;
            record.store_address = store_address;
        };
        assert_eq!(merge(&saved, resized), incompatible);
        assert_eq!(merge(&saved, |record| record.layout ^= 1), incompatible);
        assert_eq!(
            merge(&saved, |record| record.layout ^= 0x0100),
            incompatible
        );
        assert_eq!(merge(&saved, |record| record.magic ^= 1), incompatible);
    }
}

#[test]
fn reports_a_reset_of_the_keyboard_data() {
    for saved in [k668(), k580()] {
        let version = |version| {
            merge(&saved, move |record| {
                record.keyboard_data_version = version;
            })
        };
        assert_eq!(version(12), Ok(true));
        // The firmware has no keyboard data to reset.
        assert_eq!(version(0), Ok(false));
    }
}

#[test]
fn ignores_records_in_another_format() {
    for saved in [k668(), k580()] {
        for format in [1, 3] {
            let other_format = |record: &mut SettingsRecord| {
                record.format = format;
                record.magic ^= 1;
            };
            assert_eq!(merge(&saved, other_format), Ok(false));
        }
    }
}
