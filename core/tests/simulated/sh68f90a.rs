// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::Duration;

use flash_core::firmware::{self, Firmware};
use flash_core::image::Format;
use flash_core::image::sh68f90a::{FIRMWARE_SIZE, Image};
use flash_core::protocol::{Target, sinowealth};
use flash_core::settings::DataFlash;
use flash_core::settings::{self, SettingsError};
use flash_core::{Cause, Error, KeyboardState, UsbId};
use flash_core::{connected, operation};

use crate::images::{
    SettingsRecord, filler, keyboard, put_build_date, put_settings_slot, put_settings_slot_with,
    sh68f90a_firmware, sh68f90a_loaded_settings, sh68f90a_running, sinowealth_bootloader,
};
use crate::sim::sh68f90a::Sh68f90a;
use crate::sim::{Chip, Fault, World};
use crate::{pull_the_cable_at_every_request, pull_the_cable_during_backups};

fn stock_id() -> UsbId {
    keyboard("k668").stock_id
}

fn qmk_id() -> UsbId {
    keyboard("k668").qmk_id
}

fn qmk() -> Vec<u8> {
    sh68f90a_firmware(qmk_id(), 0xD800)
}

fn image() -> Image {
    Image::parse(&qmk(), Format::Binary).unwrap()
}

fn stock_world() -> World {
    let world = sh68f90a_running(&sh68f90a_firmware(stock_id(), 0xE800), stock_id());
    world.sh68f90a().firmware.push((qmk(), qmk_id()));
    world
}

fn flash(world: &World) -> Result<(), Error> {
    sinowealth::flash(
        &mut world.clone(),
        &image(),
        qmk_id(),
        &mut Target::default(),
        &mut |_| {},
    )
}

fn assert_runs_qmk(world: &World) {
    let backup = world.sh68f90a().backup_form();
    assert!(backup[..FIRMWARE_SIZE] == qmk());
    assert!(backup[FIRMWARE_SIZE..] == sinowealth_bootloader());
    world.replug();
    assert_eq!(world.usb_id(), Some(qmk_id()));
}

#[test]
fn backs_up_without_changing_the_flash() {
    let world = stock_world();
    let before = world.flash();
    let backup = sinowealth::back_up(&mut world.clone(), &mut |_| {}).unwrap();
    assert!(backup.restarted);
    assert!(backup.flash == world.sh68f90a().backup_form());
    assert!(world.flash() == before);
    assert_eq!(world.usb_id(), Some(stock_id()));
}

#[test]
fn does_not_back_up_from_the_bootloader() {
    let world = stock_world();
    world.fail_at(12, crate::sim::Fault::After);
    flash(&world).unwrap_err();
    world.clear_fault();
    world.replug();
    assert_eq!(world.usb_id(), Some(sinowealth::BOOTLOADER_ID));
    world.take_requests();
    let error = sinowealth::back_up(&mut world.clone(), &mut |_| {})
        .err()
        .unwrap();
    assert!(matches!(error.cause, Cause::InBootloader));
    assert_eq!(world.take_requests(), []);
}

#[test]
fn restarts_the_firmware_after_a_failed_backup() {
    let world = stock_world();
    let before = world.flash();
    world.fail_at(5, crate::sim::Fault::Stall);
    let error = sinowealth::back_up(&mut world.clone(), &mut |_| {})
        .err()
        .unwrap();
    assert_eq!(error.keyboard, KeyboardState::Unchanged);
    assert!(world.flash() == before);
    assert_eq!(world.usb_id(), Some(stock_id()));
}

#[test]
fn flashes_and_restores() {
    let world = stock_world();
    let backup = sinowealth::back_up(&mut world.clone(), &mut |_| {}).unwrap();
    flash(&world).unwrap();
    assert_runs_qmk(&world);

    let stock = Image::parse(&backup.flash, Format::Binary).unwrap();
    sinowealth::flash(
        &mut world.clone(),
        &stock,
        stock_id(),
        &mut Target::default(),
        &mut |_| {},
    )
    .unwrap();
    assert!(world.sh68f90a().backup_form() == backup.flash);
    assert_eq!(world.usb_id(), Some(stock_id()));
}

#[test]
fn flash_recovers_from_a_pulled_cable() {
    pull_the_cable_at_every_request(&stock_world, &flash, &flash, &assert_runs_qmk);
}

#[test]
fn backup_recovers_from_a_pulled_cable() {
    pull_the_cable_during_backups(&stock_world, 1);
}

#[test]
fn stock_restore_recovers_from_a_pulled_cable() {
    let stock = stock_world().sh68f90a().backup_form();
    let qmk_world = || {
        let world = sh68f90a_running(&qmk(), qmk_id());
        let firmware = stock[..FIRMWARE_SIZE].to_vec();
        world.sh68f90a().firmware.push((firmware, stock_id()));
        world
    };
    let restore = |world: &World| {
        sinowealth::flash(
            &mut world.clone(),
            &Image::parse(&stock, Format::Binary).unwrap(),
            stock_id(),
            &mut Target::default(),
            &mut |_| {},
        )
    };
    let expected = |world: &World| {
        assert!(world.sh68f90a().backup_form() == stock);
        world.replug();
        assert_eq!(world.usb_id(), Some(stock_id()));
    };
    pull_the_cable_at_every_request(&qmk_world, &restore, &restore, &expected);
}

/// Returns a simulated keyboard stuck in bootloader mode after a flash interrupted during erase.
fn bootloader_world() -> World {
    let world = stock_world();
    world.fail_at(3, Fault::During);
    flash(&world).unwrap_err();
    world.clear_fault();
    world.replug();
    assert_eq!(world.usb_id(), Some(sinowealth::BOOTLOADER_ID));
    world
}

#[test]
fn flash_from_the_bootloader_recovers_from_a_pulled_cable() {
    let firmware = Firmware::parse(&qmk(), Format::Binary).unwrap();
    let flash = |world: &World| {
        let keyboard = connected::find(&mut world.clone()).unwrap();
        operation::flash(
            &mut world.clone(),
            &keyboard,
            &firmware,
            &DataFlash::Keep,
            &mut |_| {},
        )
    };
    pull_the_cable_at_every_request(&bootloader_world, &flash, &flash, &assert_runs_qmk);
}

#[test]
fn does_not_enable_firmware_that_differs() {
    let world = stock_world();
    world.sh68f90a().corrupt_address = Some(0x3456);
    let error = flash(&world).unwrap_err();
    assert!(matches!(error.cause, Cause::Mismatch { address: 0x3456 }));
    assert_eq!(error.keyboard, KeyboardState::NeedsFlash);
    world.replug();
    assert_eq!(world.usb_id(), Some(sinowealth::BOOTLOADER_ID));
    flash(&world).unwrap();
    assert_runs_qmk(&world);
}

#[test]
fn does_not_erase_behind_an_unknown_bootloader() {
    let firmware = sh68f90a_firmware(stock_id(), 0xE800);
    let chip = Sh68f90a::new(&firmware, stock_id(), &[0x80; 0x1000]);
    let world = World::new(Chip::Sh68f90a(chip));
    let before = world.flash();
    let error = flash(&world).unwrap_err();
    assert!(matches!(error.cause, Cause::UnexpectedReply(_)));
    assert_eq!(error.keyboard, KeyboardState::Unchanged);
    assert!(world.flash() == before);
    let error = sinowealth::back_up(&mut world.clone(), &mut |_| {})
        .err()
        .unwrap();
    assert!(matches!(error.cause, Cause::InBootloader));
    world.replug();
    let error = sinowealth::back_up(&mut world.clone(), &mut |_| {})
        .err()
        .unwrap();
    assert!(matches!(error.cause, Cause::UnexpectedReply(_)));
    assert!(world.flash() == before);
}

#[test]
fn does_not_back_up_behind_an_unknown_page_report() {
    let firmware = sh68f90a_firmware(stock_id(), 0xE800);
    let mut bootloader = sinowealth_bootloader();
    bootloader[0x098F] ^= 1;
    let chip = Sh68f90a::new(&firmware, stock_id(), &bootloader);
    let world = World::new(Chip::Sh68f90a(chip));
    let error = sinowealth::back_up(&mut world.clone(), &mut |_| {})
        .err()
        .unwrap();
    assert!(matches!(error.cause, Cause::UnexpectedReply(_)));
    assert_eq!(error.keyboard, KeyboardState::Unchanged);
}

#[test]
fn waits_for_a_computer_that_detects_keyboards_slowly() {
    let world = stock_world();
    world.set_detection_time(Duration::from_secs(8));
    let backup = sinowealth::back_up(&mut world.clone(), &mut |_| {}).unwrap();
    assert!(backup.restarted);
    flash(&world).unwrap();
    assert_runs_qmk(&world);
}

#[test]
fn reports_firmware_that_does_not_start() {
    let world = stock_world();
    world.sh68f90a().firmware.truncate(1);
    let error = flash(&world).unwrap_err();
    assert!(matches!(error.cause, Cause::DidNotAppear(id) if id == qmk_id()));
    assert_eq!(error.keyboard, KeyboardState::Written);
}

#[test]
fn refuses_several_keyboards() {
    let world = stock_world();
    let other = keyboard("k761_pro").qmk_id;
    let chip = Sh68f90a::new(
        &sh68f90a_firmware(other, 0x4000),
        other,
        &sinowealth_bootloader(),
    );
    world.add("1-2", Chip::Sh68f90a(chip));
    let error = flash(&world).unwrap_err();
    assert!(matches!(error.cause, Cause::SeveralFound(_)));
    assert_eq!(world.take_requests(), []);
}

fn backup_with_slots(slots: &[(usize, usize, u16)]) -> Vec<u8> {
    let mut firmware = qmk();
    for &(sectors, slot, sequence) in slots {
        put_settings_slot(&mut firmware, sectors, slot, sequence);
    }
    firmware.extend(sinowealth_bootloader());
    firmware
}

#[test]
fn copies_the_newest_settings_slot() {
    // The slots in the backup as (sectors, slot, sequence number), and the address of the newest
    // one.
    let cases = [
        (vec![(4, 0, 7)], 0xDE00),
        (vec![(4, 1, 7)], 0xE600),
        (vec![(4, 0, 8), (4, 1, 7)], 0xDE00),
        (vec![(4, 0, 7), (4, 1, 8)], 0xE600),
        (vec![(4, 0, 0), (4, 1, 0xFFFF)], 0xDE00),
        (vec![(1, 0, 3)], 0xEA00),
    ];
    for (slots, newest) in cases {
        let backup = backup_with_slots(&slots);
        let merged = merge(&qmk(), &backup).unwrap();
        let len = slots[0].0 * 512;
        let start = 0xEE00 - 2 * len;
        assert!(merged[start..start + len] == backup[newest..newest + len]);
        let mut rest = merged;
        rest[start..start + len].fill(0);
        assert!(rest == qmk());
    }
}

/// Merges settings from `backup` into `firmware` and returns the resulting firmware region.
fn merge(firmware: &[u8], backup: &[u8]) -> Result<Vec<u8>, SettingsError> {
    let firmware = Firmware::parse(firmware, Format::Binary).unwrap();
    let merged = settings::merge(&firmware, backup)?;
    let firmware::Image::Sh68f90a(image) = merged.image() else {
        panic!("not an SH68F90A image");
    };
    Ok(image.firmware().to_vec())
}

#[test]
fn rejects_settings_it_cannot_copy() {
    assert_eq!(
        merge(&qmk(), &backup_with_slots(&[])),
        Err(SettingsError::NotSaved)
    );

    let mut damaged = backup_with_slots(&[(4, 0, 7)]);
    damaged[0xE000] ^= 1;
    assert_eq!(merge(&qmk(), &damaged), Err(SettingsError::NotSaved));

    let large = sh68f90a_firmware(qmk_id(), 0xE000);
    assert_eq!(
        merge(&large, &backup_with_slots(&[(4, 0, 7)])),
        Err(SettingsError::Overlap)
    );

    let two_stores = backup_with_slots(&[(4, 0, 7), (1, 1, 3)]);
    assert_eq!(merge(&qmk(), &two_stores), Err(SettingsError::TwoStores));

    assert_eq!(merge(&qmk(), &[]), Err(SettingsError::NotSettings));
    assert_eq!(merge(&qmk(), &qmk()), Err(SettingsError::NotSettings));
}

#[test]
fn replaces_the_settings_in_a_backup() {
    let backup = backup_with_slots(&[(4, 1, 7)]);
    let other = backup_with_slots(&[(4, 0, 9)]);
    let merged = merge(&backup, &other).unwrap();
    assert!(merged == other[..FIRMWARE_SIZE]);

    let firmware = Firmware::parse(&backup, Format::Binary).unwrap();
    let reset = settings::reset(&firmware).unwrap();
    let firmware::Image::Sh68f90a(image) = reset.image() else {
        panic!("not an SH68F90A image");
    };
    assert!(image.firmware() == qmk());
}

/// EEPROM offset of VIA's build date.
const VIA_MAGIC: usize = 37;
const ARRANGEMENT: u32 = 0xE121_2111;

fn eeprom() -> Vec<u8> {
    let mut eeprom = filler(2032, 5);
    eeprom[VIA_MAGIC..VIA_MAGIC + 3].copy_from_slice(&[0x26, 0x12, 0x19]);
    eeprom
}

/// Builds a `via` image with the given build `date` and VIA layout `arrangement`.
fn via_image(date: &str, arrangement: u32) -> Vec<u8> {
    let mut image = qmk();
    let mut record = SettingsRecord::matching(&eeprom(), 0xDE00);
    record.arrangement = arrangement;
    record.via_magic = VIA_MAGIC as u16;
    record.put(&mut image);
    put_build_date(&mut image, date);
    image
}

/// Produces a backup from a keyboard running a `via` image built on `date` with saved settings.
fn via_backup(date: &str) -> Vec<u8> {
    let mut firmware = via_image(date, ARRANGEMENT);
    put_settings_slot_with(&mut firmware, 0, 1, &eeprom());
    let world = sh68f90a_running(&firmware, qmk_id());
    sinowealth::back_up(&mut world.clone(), &mut |_| {})
        .unwrap()
        .flash
}

#[test]
fn keeps_the_via_layout_if_the_new_firmware_stores_it_the_same_way() {
    let file = via_backup("2026-12-19");
    let new = Firmware::parse(&via_image("2026-12-28", ARRANGEMENT), Format::Binary).unwrap();
    let merged = settings::merge(&new, &file).unwrap();
    let firmware::Image::Sh68f90a(image) = merged.image() else {
        panic!("not an SH68F90A image");
    };
    let mut expected = eeprom();
    expected[VIA_MAGIC + 2] = 0x28;
    assert_eq!(
        sh68f90a_loaded_settings(image.firmware(), 4),
        Some(expected)
    );
    assert!(image.firmware()[..0xDE00] == via_image("2026-12-28", ARRANGEMENT)[..0xDE00]);
    assert_eq!(settings::notices(&merged, &file), Vec::<&str>::new());

    // A saved date that does not match the firmware that wrote the layout.
    let mut file = via_backup("2026-12-19");
    put_build_date(&mut file, "2026-12-20");
    let merged = settings::merge(&new, &file).unwrap();
    let firmware::Image::Sh68f90a(image) = merged.image() else {
        panic!("not an SH68F90A image");
    };
    assert_eq!(
        sh68f90a_loaded_settings(image.firmware(), 4),
        Some(eeprom())
    );
    assert!(settings::via_resets_layout(&merged, &file));
}

#[test]
fn resets_the_via_layout_if_the_new_firmware_stores_it_differently() {
    let file = via_backup("2026-12-19");
    let mut expected = eeprom();
    expected[VIA_MAGIC..VIA_MAGIC + 3].fill(0xFF);
    // Also test a build from the same day, whose layout VIA would otherwise keep.
    for date in ["2026-12-28", "2026-12-19"] {
        let new = Firmware::parse(&via_image(date, ARRANGEMENT ^ 1), Format::Binary).unwrap();
        let merged = settings::merge(&new, &file).unwrap();
        let firmware::Image::Sh68f90a(image) = merged.image() else {
            panic!("not an SH68F90A image");
        };
        let loaded = sh68f90a_loaded_settings(image.firmware(), 4);
        assert_eq!(loaded, Some(expected.clone()), "{date}");
        assert!(settings::via_resets_layout(&merged, &file), "{date}");
    }
}
