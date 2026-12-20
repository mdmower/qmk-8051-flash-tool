// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::Duration;

use flash_core::image::ch555::{CODE_SIZE, FLASH_SIZE, Image, check_stock_backup};
use flash_core::keyboard::CH555_STOCK_ID;
use flash_core::protocol::{evision, stock, wch};
use flash_core::{Cause, Error, Event, KeyboardState, UsbId};
use sha2::{Digest, Sha256};

use crate::images::{ch555_chip, ch555_qmk, ch555_running, ch555_stock, keyboard};
use crate::sim::ch555::is_mismatch_at;
use crate::sim::{Chip, Request, World};
use crate::{on_replug, pull_the_cable_at_every_request};

const IMAGE_LEN: usize = 0x0B05;

fn qmk_id() -> UsbId {
    keyboard("k580").qmk_id
}

fn stock_world(reads_after_jump: bool) -> World {
    let mut chip = ch555_chip(reads_after_jump);
    chip.firmware
        .push((ch555_qmk(qmk_id(), IMAGE_LEN), qmk_id()));
    World::new(Chip::Ch555(chip))
}

fn bootloader_world(reads_after_jump: bool) -> World {
    let old = ch555_qmk(qmk_id(), 0x2000);
    let world = ch555_running(&old, qmk_id(), reads_after_jump);
    world
        .ch555()
        .firmware
        .push((ch555_qmk(qmk_id(), IMAGE_LEN), qmk_id()));
    world.press_fn_esc();
    world
}

fn image() -> Image {
    Image::parse(&ch555_qmk(qmk_id(), IMAGE_LEN)).unwrap()
}

fn install(world: &World) -> Result<(), Error> {
    evision::install(
        &mut world.clone(),
        &image(),
        qmk_id(),
        &mut on_replug(world),
    )
}

fn update(world: &World) -> Result<(), Error> {
    wch::flash(
        &mut world.clone(),
        &image(),
        qmk_id(),
        &mut on_replug(world),
    )
}

fn assert_holds(world: &World, image: &Image) {
    let flash = world.flash();
    let (code, above) = flash.split_at(CODE_SIZE);
    let (written, rest) = code.split_at(image.data().len());
    assert!(written == image.data());
    assert!(rest.iter().all(|&byte| byte == 0));
    assert!(above == &ch555_stock()[CODE_SIZE..]);
}

fn assert_runs_qmk(world: &World) {
    assert_holds(world, &image());
    world.replug();
    assert_eq!(world.usb_id(), Some(qmk_id()));
}

#[test]
fn stepping_stone_is_the_published_file() {
    let sha256: String = Sha256::digest(evision::STEPPING_STONE)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(
        sha256,
        "3bb0e9e04aec56abee870eddfaf8c93a4cb73937e09fac2a12f305a94ee73735"
    );
}

#[test]
fn backs_up_stock_firmware() {
    let world = stock_world(true);
    let backup = stock::back_up(&mut world.clone(), &mut |_| {}).unwrap();
    assert_eq!(backup.len(), FLASH_SIZE);
    assert!(backup == ch555_stock());
    assert_eq!(check_stock_backup(&backup), Ok(()));
    assert!(world.flash() == ch555_stock());
}

#[test]
fn rejects_a_backup_whose_reads_differ() {
    let world = stock_world(true);
    let mut host = world.clone();
    let error = stock::back_up(&mut host, &mut |event| {
        if matches!(
            event,
            Event::Reading {
                done: FLASH_SIZE,
                ..
            }
        ) {
            world.ch555().flash[0x5000] ^= 1;
        }
    })
    .unwrap_err();
    assert!(matches!(error.cause, Cause::ReadsDiffer));
    assert_eq!(error.keyboard, KeyboardState::Unchanged);
}

#[test]
fn repeats_a_read_whose_reply_is_lost() {
    let world = stock_world(true);
    world.ch555().lost_replies = 2;
    let backup = stock::back_up(&mut world.clone(), &mut |_| {}).unwrap();
    assert!(backup == ch555_stock());

    world.ch555().lost_replies = 3;
    let error = stock::back_up(&mut world.clone(), &mut |_| {}).unwrap_err();
    assert!(matches!(error.cause, Cause::UnexpectedReply(_)), "{error}");
    assert_eq!(error.keyboard, KeyboardState::Unchanged);
}

#[test]
fn waits_for_a_computer_that_detects_keyboards_slowly() {
    for reads_after_jump in [true, false] {
        let world = stock_world(reads_after_jump);
        world.set_detection_time(Duration::from_secs(10));
        install(&world).unwrap();
        assert_runs_qmk(&world);
    }
}

#[test]
fn reports_firmware_that_does_not_start() {
    let world = bootloader_world(true);
    world.ch555().firmware.clear();
    let error = update(&world).unwrap_err();
    assert!(matches!(error.cause, Cause::DidNotAppear(id) if id == qmk_id()));
    assert_eq!(error.keyboard, KeyboardState::Written);
    assert_holds(&world, &image());
}

#[test]
fn installs_over_stock_firmware() {
    for reads_after_jump in [true, false] {
        let world = stock_world(reads_after_jump);
        install(&world).unwrap();
        assert_runs_qmk(&world);
    }
}

#[test]
fn install_recovers_from_a_pulled_cable() {
    let retry = |world: &World| match world.usb_id() {
        Some(id) if id == qmk_id() => Ok(()),
        _ => install(world),
    };
    for reads_after_jump in [true, false] {
        pull_the_cable_at_every_request(
            &|| stock_world(reads_after_jump),
            &install,
            &retry,
            &assert_runs_qmk,
        );
    }
}

#[test]
fn update_recovers_from_a_pulled_cable() {
    for reads_after_jump in [true, false] {
        let retry = |world: &World| {
            if world.usb_id() == Some(qmk_id()) {
                world.press_fn_esc();
            }
            update(world)
        };
        pull_the_cable_at_every_request(
            &|| bootloader_world(reads_after_jump),
            &update,
            &retry,
            &assert_runs_qmk,
        );
    }
}

#[test]
fn restores_stock_firmware() {
    for reads_after_jump in [true, false] {
        let world = bootloader_world(reads_after_jump);
        let backup = Image::parse(&ch555_stock()).unwrap();
        wch::flash(
            &mut world.clone(),
            &backup,
            CH555_STOCK_ID,
            &mut on_replug(&world),
        )
        .unwrap();
        assert!(world.flash() == ch555_stock());
        world.replug();
        assert_eq!(world.usb_id(), Some(CH555_STOCK_ID));
    }
}

#[test]
fn accepts_a_replug_at_another_port() {
    let world = bootloader_world(false);
    let events = world.clone();
    wch::flash(&mut world.clone(), &image(), qmk_id(), &mut |event| {
        if event == Event::Replug {
            events.schedule_replug(0, "2-4");
        }
    })
    .unwrap();
    assert_runs_qmk(&world);
}

#[test]
fn does_not_write_to_another_keyboard_after_the_replug() {
    let world = bootloader_world(false);
    let mut other = ch555_chip(false);
    other.uid[0] ^= 0xFF;
    other.flash[..CODE_SIZE].fill(0);
    let other_flash = other.flash.clone();
    let events = world.clone();
    let other = std::cell::Cell::new(Some(other));
    let error = wch::flash(&mut world.clone(), &image(), qmk_id(), &mut |event| {
        if event == Event::Replug {
            let index = events.add("1-9", Chip::Ch555(other.take().unwrap()));
            events.schedule_replug(index, "1-1");
        }
    })
    .unwrap_err();
    assert!(matches!(error.cause, Cause::OtherKeyboard), "{error}");
    assert_eq!(error.keyboard, KeyboardState::NeedsFlash);
    assert!(world.flash_of(1) == other_flash);
}

#[test]
fn reports_a_missing_replug() {
    let world = bootloader_world(false);
    let error = wch::flash(&mut world.clone(), &image(), qmk_id(), &mut |_| {}).unwrap_err();
    assert!(matches!(error.cause, Cause::NotReplugged));
    assert_eq!(error.keyboard, KeyboardState::NeedsFlash);
    world.replug();
    update(&world).unwrap();
    assert_runs_qmk(&world);
}

#[test]
fn stops_at_a_mismatch_before_the_first_page() {
    let world = bootloader_world(true);
    world.ch555().corrupt_address = Some(0x0400);
    let error = update(&world).unwrap_err();
    assert!(is_mismatch_at(&error.cause, 0x0400), "{error}");
    assert_eq!(error.keyboard, KeyboardState::NeedsFlash);
    assert!(world.flash()[..64].iter().all(|&byte| byte == 0));
}

#[test]
fn reports_a_mismatch_in_the_first_page() {
    let world = bootloader_world(true);
    world.ch555().corrupt_address = Some(0x0010);
    let error = update(&world).unwrap_err();
    assert!(is_mismatch_at(&error.cause, 0x0010), "{error}");
    assert_eq!(error.keyboard, KeyboardState::FirstPageIncomplete);
    update(&world).unwrap();
    assert_runs_qmk(&world);
}

#[test]
fn does_not_erase_behind_an_unknown_evision_bootloader() {
    let world = stock_world(true);
    world.ch555().fingerprint = [0; 4];
    let error = install(&world).unwrap_err();
    assert!(matches!(error.cause, Cause::UnexpectedReply(_)), "{error}");
    let commands = evision_commands(&world.take_requests());
    assert_eq!(commands, [0x01]);
}

#[test]
fn does_not_start_a_stepping_stone_with_a_wrong_checksum() {
    let world = stock_world(true);
    world.ch555().corrupt_address = Some(0x2900);
    let error = install(&world).unwrap_err();
    assert!(matches!(error.cause, Cause::UnexpectedReply(_)), "{error}");
    assert_eq!(error.keyboard, KeyboardState::NeedsFlash);
    let commands = evision_commands(&world.take_requests());
    assert_eq!(commands, [0x01, 0x02, 0x03, 0x04]);
    install(&world).unwrap();
    assert_runs_qmk(&world);
}

fn evision_commands(requests: &[Request]) -> Vec<u8> {
    requests
        .iter()
        .filter_map(|request| match request {
            Request::SetFeature(report) if report[2..4] == [0xAA, 0x55] => Some(report[1]),
            _ => None,
        })
        .collect()
}

#[test]
fn refuses_several_keyboards() {
    let world = stock_world(true);
    world.add("1-2", Chip::Ch555(ch555_chip(true)));
    for error in [
        install(&world).unwrap_err(),
        stock::back_up(&mut world.clone(), &mut |_| {}).unwrap_err(),
    ] {
        assert!(matches!(error.cause, Cause::SeveralFound(ref found) if found.len() == 2));
        assert_eq!(error.keyboard, KeyboardState::Unchanged);
    }
    assert_eq!(world.take_requests(), []);
}
