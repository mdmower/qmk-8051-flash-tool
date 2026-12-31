// SPDX-License-Identifier: GPL-3.0-or-later

//! Tests for reading QMK settings from CH555 keyboards and merging them into new firmware.

use flash_core::firmware::{Firmware, Image};
use flash_core::image::ch555::{BACKUP_SIZE, CODE_SIZE};
use flash_core::image::{Format, Kind};
use flash_core::settings::{self, DataFlash, SettingsError};
use flash_core::{Cause, UsbId, connected, operation};

use crate::images::{
    SettingsRecord, ch555_loaded_settings, ch555_qmk, ch555_running, filler, keyboard,
    put_build_date, put_ch555_slot,
};
use crate::sim::World;
use crate::sim::ch555::RawRead;

const STORE: usize = 0xDF80;
/// EEPROM offset of VIA's build date.
const VIA_MAGIC: usize = 37;
const ARRANGEMENT: u32 = 0xE121_2111;

fn id() -> UsbId {
    keyboard("k580").qmk_id
}

fn eeprom() -> Vec<u8> {
    let mut eeprom = filler(2048, 5);
    eeprom[VIA_MAGIC..VIA_MAGIC + 3].copy_from_slice(&[0x26, 0x12, 0x19]);
    eeprom
}

/// Builds a `via` image with the given build `date` and VIA layout `arrangement`.
fn via_image(date: &str, arrangement: u32) -> Vec<u8> {
    let mut image = ch555_qmk(id(), 0x3000);
    let mut record = SettingsRecord::matching(&eeprom(), STORE as u16);
    record.arrangement = arrangement;
    record.via_magic = VIA_MAGIC as u16;
    record.put(&mut image);
    put_build_date(&mut image, date);
    image
}

/// Creates a simulated keyboard running `image` with saved settings in both the EEPROM store and
/// data flash.
fn running(image: &[u8]) -> World {
    let world = ch555_running(image, id(), false);
    put_ch555_slot(&mut world.ch555().flash, STORE, &eeprom(), Some(1));
    world
}

fn back_up(world: &World) -> Vec<u8> {
    operation::back_up(&mut world.clone(), &mut |_| {})
        .unwrap()
        .flash
}

fn firmware(image: &[u8]) -> Firmware {
    Firmware::parse(image, Format::Binary).unwrap()
}

fn data(firmware: &Firmware) -> &[u8] {
    let Image::Ch555(image) = firmware.image() else {
        panic!("not a CH555 image");
    };
    image.data()
}

/// Returns the settings that `firmware` would load, if any.
fn loaded(firmware: &Firmware) -> Option<Vec<u8>> {
    let mut flash = data(firmware).to_vec();
    flash.resize(CODE_SIZE, 0);
    ch555_loaded_settings(&flash, STORE)
}

#[test]
fn backs_up_code_and_data_flash() {
    let world = running(&via_image("2026-12-19", ARRANGEMENT));
    let keyboard = connected::find(&mut world.clone()).unwrap();
    operation::check_backup(&mut world.clone(), &keyboard).unwrap();
    let backup = back_up(&world);
    assert!(backup == world.flash()[..BACKUP_SIZE]);
    let backup = firmware(&backup);
    assert_eq!((backup.kind(), backup.is_qmk()), (Kind::Backup, true));
    assert_eq!(world.usb_id(), Some(id()));
}

#[test]
fn rereads_settings_saved_during_a_backup() {
    for address in [CODE_SIZE + 0x10, STORE + 0x10] {
        let world = running(&via_image("2026-12-19", ARRANGEMENT));
        world.ch555().saves_during_read = Some((address, 1));
        let backup = back_up(&world);
        assert!(backup == world.flash()[..BACKUP_SIZE]);
    }

    let world = running(&via_image("2026-12-19", ARRANGEMENT));
    world.ch555().saves_during_read = Some((CODE_SIZE, 10));
    let error = operation::back_up(&mut world.clone(), &mut |_| {})
        .err()
        .unwrap();
    assert!(matches!(error.cause, Cause::ReadsDiffer), "{error}");
}

#[test]
fn detects_firmware_too_old_to_read() {
    for raw_read in [RawRead::NoReply, RawRead::RefusedWithEcho, RawRead::Refused] {
        let world = running(&ch555_qmk(id(), 0x3000));
        world.ch555().raw_read = raw_read;
        let keyboard = connected::find(&mut world.clone()).unwrap();
        let result = operation::check_backup(&mut world.clone(), &keyboard);
        assert!(matches!(result, Err(Cause::OldFirmware)), "{raw_read:?}");
        let error = operation::back_up(&mut world.clone(), &mut |_| {})
            .err()
            .unwrap();
        assert!(matches!(error.cause, Cause::OldFirmware), "{raw_read:?}");
    }
}

/// Other programs sharing the raw HID interface (such as VIA) can generate input reports that the
/// backup also receives.
#[test]
fn ignores_replies_meant_for_another_program() {
    let world = running(&via_image("2026-12-19", ARRANGEMENT));
    world.ch555().foreign_reports = 3;
    let keyboard = connected::find(&mut world.clone()).unwrap();
    operation::check_backup(&mut world.clone(), &keyboard).unwrap();
    let backup = back_up(&world);
    assert!(backup == world.flash()[..BACKUP_SIZE]);
    assert_eq!(world.ch555().foreign_reports, 0);
}

#[test]
fn reports_a_keyboard_that_stops_replying() {
    let world = running(&via_image("2026-12-19", ARRANGEMENT));
    world.ch555().raw_replies_left = Some(1);
    let error = operation::back_up(&mut world.clone(), &mut |_| {})
        .err()
        .unwrap();
    let text = error.to_string();
    assert!(
        text.contains("no reply to a read of 28 bytes at 0x0000"),
        "{text}"
    );
}

/// The app retries after any failure other than old firmware, since the OS may not have been ready
/// to open the device.
#[test]
fn reports_an_open_failure_as_a_usb_error() {
    let world = running(&ch555_qmk(id(), 0x3000));
    world.fail_opens(1);
    let keyboard = connected::find(&mut world.clone()).unwrap();
    let result = operation::check_backup(&mut world.clone(), &keyboard);
    assert!(matches!(result, Err(Cause::Usb(_))), "{result:?}");
    operation::check_backup(&mut world.clone(), &keyboard).unwrap();
}

#[test]
fn keeps_the_via_layout_if_the_new_firmware_stores_it_the_same_way() {
    let file = back_up(&running(&via_image("2026-12-19", ARRANGEMENT)));
    let new = firmware(&via_image("2026-12-28", ARRANGEMENT));
    let merged = settings::merge(&new, &file).unwrap();
    let mut expected = eeprom();
    expected[VIA_MAGIC + 2] = 0x28;
    assert_eq!(loaded(&merged), Some(expected));
    assert!(data(&merged)[..0x3000] == *data(&new));
    assert_eq!(settings::notices(&merged, &file), Vec::<&str>::new());

    // A saved date that does not match the firmware that wrote the layout.
    let file_from_other_build = back_up(&running(&via_image("2026-12-20", ARRANGEMENT)));
    let merged = settings::merge(&new, &file_from_other_build).unwrap();
    assert_eq!(loaded(&merged), Some(eeprom()));
    assert!(settings::via_resets_layout(&merged, &file_from_other_build));
}

#[test]
fn resets_the_via_layout_if_the_new_firmware_stores_it_differently() {
    let file = back_up(&running(&via_image("2026-12-19", ARRANGEMENT)));
    let mut expected = eeprom();
    expected[VIA_MAGIC..VIA_MAGIC + 3].fill(0xFF);
    // Also test a build from the same day, whose layout VIA would otherwise keep.
    for date in ["2026-12-28", "2026-12-19"] {
        let new = firmware(&via_image(date, ARRANGEMENT ^ 1));
        let merged = settings::merge(&new, &file).unwrap();
        assert_eq!(loaded(&merged), Some(expected.clone()), "{date}");
        assert!(settings::via_resets_layout(&merged, &file), "{date}");
    }
}

#[test]
fn copies_only_data_flash_from_a_keymap_without_a_store() {
    let world = ch555_running(&ch555_qmk(id(), 0x3000), id(), false);
    let file = back_up(&world);
    let new = firmware(&via_image("2026-12-28", ARRANGEMENT));
    let merged = settings::merge(&new, &file).unwrap();
    assert!(data(&merged) == data(&new));
    let data_flash = world.flash()[CODE_SIZE..BACKUP_SIZE].to_vec();
    assert_eq!(settings::data_flash(&merged), DataFlash::Write(data_flash));
}

#[test]
fn replaces_the_settings_in_a_backup() {
    let world = running(&via_image("2026-12-19", ARRANGEMENT));
    let backup = firmware(&back_up(&world));
    let reset = settings::reset(&backup).unwrap();
    assert_eq!(reset.kind(), Kind::Backup);
    assert!(data(&reset)[..0x3000] == world.flash()[..0x3000]);
    assert!(data(&reset)[0x3000..].iter().all(|&byte| byte == 0));
    let data_flash = world.flash()[CODE_SIZE..BACKUP_SIZE].to_vec();
    assert_eq!(settings::data_flash(&backup), DataFlash::Write(data_flash));
    assert_eq!(settings::data_flash(&reset), DataFlash::Erase);

    // Firmware ignores settings that do not begin with its EEPROM magic number.
    let mut other = eeprom();
    other[100..200].copy_from_slice(&filler(100, 9));
    put_ch555_slot(&mut world.ch555().flash, STORE, &other, None);
    put_ch555_slot(&mut world.ch555().flash, STORE + 2048 + 64, &other, Some(2));
    let merged = settings::merge(&backup, &back_up(&world)).unwrap();
    assert_eq!(merged.kind(), Kind::Backup);
    assert_eq!(loaded(&merged), Some(other));
}

#[test]
fn removes_the_settings_from_firmware_cut_from_a_backup() {
    let world = running(&via_image("2026-12-19", ARRANGEMENT));
    let cut = firmware(&back_up(&world)[..CODE_SIZE]);
    assert_eq!(cut.kind(), Kind::Firmware);
    assert!(loaded(&cut).is_some());
    let reset = settings::reset(&cut).unwrap();
    assert_eq!(loaded(&reset), None);
    assert!(data(&reset)[..STORE] == data(&cut)[..STORE]);

    let release = firmware(&via_image("2026-12-19", ARRANGEMENT));
    assert!(data(&settings::reset(&release).unwrap()) == data(&release));
}

#[test]
fn rejects_settings_it_cannot_copy() {
    let file = back_up(&running(&via_image("2026-12-19", ARRANGEMENT)));
    let image = via_image("2026-12-28", ARRANGEMENT);
    assert_eq!(
        settings::merge(&firmware(&image), &image).err(),
        Some(SettingsError::NotSettings)
    );
    let large = firmware(&ch555_qmk(id(), STORE + 64));
    assert_eq!(
        settings::merge(&large, &file).err(),
        Some(SettingsError::Overlap)
    );
    let other = firmware(&ch555_qmk(keyboard("k582").qmk_id, 0x3000));
    assert_eq!(
        settings::merge(&other, &file).err(),
        Some(SettingsError::OtherKeyboard)
    );
}
