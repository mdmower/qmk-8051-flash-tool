// SPDX-License-Identifier: GPL-3.0-or-later

use flash_core::image::ch555::Image;
use flash_core::settings::{self, SettingsError, ch555};
use flash_core::{Cause, UsbId, connected};

use crate::images::{ch555_qmk, ch555_running, filler, keyboard, settings_sum};
use crate::sim::World;
use crate::sim::ch555::Store;

const STORE_ADDRESS: u16 = 0xDF80;
const LAYOUT: u16 = 0x0125;

fn id() -> UsbId {
    keyboard("k580").qmk_id
}

fn macro_world() -> World {
    let world = ch555_running(&ch555_qmk(id(), 0x3000), id(), false);
    world.ch555().store = Some(Store {
        address: STORE_ADDRESS,
        layout: LAYOUT,
        eeprom: filler(2048, 5),
        changes: false,
    });
    world
}

#[test]
fn reads_and_merges_settings() {
    let world = macro_world();
    let settings = ch555::read(&mut world.clone()).unwrap();
    let image = Image::parse(&ch555_qmk(id(), 0x9E16)).unwrap();
    let merged = ch555::merge(&image, &settings).unwrap();

    let data = merged.data();
    let store = usize::from(STORE_ADDRESS);
    assert!(data[..image.data().len()] == *image.data());
    assert!(data[image.data().len()..store].iter().all(|&b| b == 0));
    assert!(data[store..store + 2048] == filler(2048, 5));
    let header = &data[store + 2048..];
    assert_eq!(header.len(), 64);
    assert_eq!(header[..4], *b"QE\x01\x00");
    assert_eq!(header[4..6], settings_sum(&filler(2048, 5)).to_le_bytes());
    assert_eq!(header[7..10], [0x25, 0x01, 32]);
    assert_eq!(header[63], 0xA5);
    let sum = header[..63].iter().fold(0u8, |sum, &b| sum.wrapping_add(b));
    assert_eq!(sum, 0xFF);
}

#[test]
fn rejects_settings_that_change_between_reads() {
    let world = macro_world();
    world.ch555().store.as_mut().unwrap().changes = true;
    let error = ch555::read(&mut world.clone()).unwrap_err();
    assert!(matches!(error.cause, Cause::ReadsDiffer), "{error}");
}

#[test]
fn knows_which_keymaps_can_back_up_settings() {
    let with_commands = macro_world();
    let without_commands = ch555_running(&ch555_qmk(id(), 0x3000), id(), false);
    for (mut world, expected) in [(with_commands, true), (without_commands, false)] {
        let keyboard = connected::find(&mut world).unwrap();
        assert_eq!(settings::can_back_up(&mut world, &keyboard), expected);
    }
}

#[test]
fn reports_firmware_without_store_commands() {
    let world = ch555_running(&ch555_qmk(id(), 0x3000), id(), false);
    let error = ch555::read(&mut world.clone()).unwrap_err();
    assert!(matches!(error.cause, Cause::NoStoreCommands));
}

#[test]
fn rejects_images_that_cannot_hold_the_settings() {
    let settings = ch555::read(&mut macro_world()).unwrap();
    let large = Image::parse(&ch555_qmk(id(), usize::from(STORE_ADDRESS) + 1)).unwrap();
    assert_eq!(ch555::merge(&large, &settings), Err(SettingsError::Overlap));
    let other = Image::parse(&ch555_qmk(keyboard("k582").qmk_id, 0x3000)).unwrap();
    assert_eq!(
        ch555::merge(&other, &settings),
        Err(SettingsError::OtherKeyboard)
    );
}
