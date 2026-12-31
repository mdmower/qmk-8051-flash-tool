// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::Duration;

use flash_core::firmware::{self, Firmware};
use flash_core::image::Format;
use flash_core::image::sh68f90a::{FIRMWARE_SIZE, Image};
use flash_core::protocol::{Target, sinowealth};
use flash_core::settings::{self, SettingsError};
use flash_core::{Cause, Error, KeyboardState, UsbId};

use crate::images::{
    keyboard, put_settings_slot, sh68f90a_firmware, sh68f90a_running, sinowealth_bootloader,
};
use crate::pull_the_cable_at_every_request;
use crate::sim::sh68f90a::Sh68f90a;
use crate::sim::{Chip, World};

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
