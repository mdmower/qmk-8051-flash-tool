// SPDX-License-Identifier: GPL-3.0-or-later

use std::io;
use std::time::Duration;

use flash_core::image::ch555::{
    BACKUP_SIZE, CODE_SIZE, DATA_FLASH_SIZE, FLASH_SIZE, Image, check_stock_backup,
};
use flash_core::keyboard::CH555_STOCK_ID;
use flash_core::protocol::{Target, evision, stock, wch};
use flash_core::settings::DataFlash;
use flash_core::{Cause, Error, Event, Host, KeyboardState, UsbId};
use sha2::{Digest, Sha256};

use crate::images::{
    SettingsRecord, ch555_chip, ch555_loaded_settings, ch555_qmk, ch555_running, ch555_stock,
    filler, keyboard, put_ch555_slot,
};
use crate::sim::ch555::{RawRead, crc_register, is_mismatch_at};
use crate::sim::{Chip, Fault, Request, World};
use crate::{
    on_replug, pull_the_cable_at_every_request, pull_the_cable_at_some_requests,
    pull_the_cable_during_backups,
};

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

/// A keyboard with an unknown WCH bootloader version, causing the checker to report an error and
/// forcing a replug.
fn replug_world() -> World {
    let world = bootloader_world(false);
    world.ch555().known_bootloader = false;
    world
}

fn image() -> Image {
    Image::parse(&ch555_qmk(qmk_id(), IMAGE_LEN)).unwrap()
}

fn install(world: &World) -> Result<(), Error> {
    evision::install(
        &mut world.clone(),
        &image(),
        &DataFlash::Keep,
        qmk_id(),
        &mut Target::default(),
        &mut on_replug(world),
    )
}

fn update(world: &World) -> Result<(), Error> {
    wch::flash(
        &mut world.clone(),
        &image(),
        &DataFlash::Keep,
        qmk_id(),
        &mut Target::default(),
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
fn checker_is_the_published_file() {
    let sha256: String = Sha256::digest(wch::CHECKER)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(
        sha256,
        "fab4640e6635fdbeca0f44a7a0f5f03e37e243429a91f6a9c61502b979e2d3c8"
    );
}

#[test]
fn simulated_checker_computes_crc32() {
    assert_eq!(!crc_register(b"123456789"), 0xCBF4_3926);
}

/// Fails the test if a replug is requested.
fn no_replug(event: Event) {
    assert_ne!(event, Event::Replug);
}

#[test]
fn flashes_without_a_replug_through_the_checker() {
    let world = bootloader_world(false);
    wch::flash(
        &mut world.clone(),
        &image(),
        &DataFlash::Keep,
        qmk_id(),
        &mut Target::default(),
        &mut no_replug,
    )
    .unwrap();
    assert_runs_qmk(&world);

    let world = stock_world(false);
    evision::install(
        &mut world.clone(),
        &image(),
        &DataFlash::Keep,
        qmk_id(),
        &mut Target::default(),
        &mut no_replug,
    )
    .unwrap();
    assert_runs_qmk(&world);
}

#[test]
fn falls_back_to_a_replug_after_an_error_from_the_checker() {
    for reason in [
        "wrong CRC-32",
        "unknown bootloader version",
        "the first page did not read back as written",
    ] {
        let world = bootloader_world(false);
        match reason {
            "wrong CRC-32" => world.ch555().corrupt_address = Some(0x0400),
            "unknown bootloader version" => world.ch555().known_bootloader = false,
            _ => {}
        }
        let events = world.clone();
        let mut details = Vec::new();
        let mut replugs = 0;
        wch::flash(
            &mut world.clone(),
            &image(),
            &DataFlash::Keep,
            qmk_id(),
            &mut Target::default(),
            &mut |event| match event {
                // The checker writes the first page after this.
                Event::Checking if reason.starts_with("the first page") => {
                    events.ch555().corrupt_address = Some(0x0010);
                }
                Event::Replug => {
                    replugs += 1;
                    events.schedule_replug(0, "1-1");
                }
                Event::Detail(detail) => details.push(detail),
                _ => {}
            },
        )
        .unwrap();
        assert_eq!(replugs, 1, "{reason}");
        let error = format!("The checker found an error: {reason}");
        assert!(
            details.iter().any(|detail| detail.starts_with(&error)),
            "{details:?}"
        );
        assert_runs_qmk(&world);
    }
}

#[test]
fn asks_to_release_held_keys_after_the_checker() {
    let world = bootloader_world(false);
    world.ch555().esc_held = 2;
    let mut releases = 0;
    wch::flash(
        &mut world.clone(),
        &image(),
        &DataFlash::Keep,
        qmk_id(),
        &mut Target::default(),
        &mut |event| {
            no_replug(event.clone());
            if event == Event::ReleaseKeys {
                releases += 1;
            }
        },
    )
    .unwrap();
    assert_eq!(releases, 2);
    assert_runs_qmk(&world);

    let world = bootloader_world(false);
    world.ch555().esc_held = 6;
    let error = update(&world).unwrap_err();
    assert!(matches!(error.cause, Cause::BootloaderReturned), "{error}");
    assert_eq!(error.keyboard, KeyboardState::Written);
    assert_runs_qmk(&world);
}

#[test]
fn needs_a_replug_if_the_image_uses_the_checker_space() {
    let long = ch555_qmk(qmk_id(), CODE_SIZE);
    let world = bootloader_world(false);
    world.ch555().firmware.push((long.clone(), qmk_id()));
    let image = Image::parse(&long).unwrap();
    let mut details = Vec::new();
    let events = world.clone();
    wch::flash(
        &mut world.clone(),
        &image,
        &DataFlash::Keep,
        qmk_id(),
        &mut Target::default(),
        &mut |event| match event {
            Event::Replug => events.schedule_replug(0, "1-1"),
            Event::Detail(detail) => details.push(detail),
            _ => {}
        },
    )
    .unwrap();
    assert!(
        details
            .iter()
            .any(|detail| detail.ends_with("uses 0xEE80-0xEFFF")),
        "{details:?}"
    );
    assert_holds(&world, &image);
}

#[test]
fn moves_the_newest_settings_to_the_first_slot() {
    const STORE: usize = 0xDF80;
    const SLOT: usize = 2048 + 64;
    let (older, newer) = (filler(2048, 7), filler(2048, 8));
    let mut code = ch555_qmk(qmk_id(), 0x3000);
    SettingsRecord::matching(&older, STORE as u16).put(&mut code);
    for (first, second, loaded) in [
        (Some(4), Some(5), &newer),
        (Some(5), Some(4), &older),
        (None, Some(5), &newer),
        (Some(0xFFFF), Some(0), &newer),
        (Some(0), Some(0xFFFF), &older),
    ] {
        let mut flash = code.clone();
        flash.resize(CODE_SIZE, 0);
        let first_data = if first.is_some() { &older } else { &newer };
        put_ch555_slot(&mut flash, STORE, first_data, first);
        put_ch555_slot(&mut flash, STORE + SLOT, &newer, second);
        if first.is_none() {
            // An interrupted save to the first slot that stopped before writing its header.
            flash[STORE + SLOT - 64..STORE + SLOT].fill(0);
        }
        assert!(ch555_loaded_settings(&flash, STORE) == Some(loaded.clone()));
        let image = Image::parse(&flash).unwrap();

        let world = bootloader_world(false);
        world.ch555().firmware.push((code.clone(), qmk_id()));
        let mut moved = false;
        wch::flash(
            &mut world.clone(),
            &image,
            &DataFlash::Keep,
            qmk_id(),
            &mut Target::default(),
            &mut |event| {
                moved |= matches!(&event, Event::Detail(detail) if detail.starts_with("Moved"));
                no_replug(event);
            },
        )
        .unwrap();
        assert_eq!(moved, std::ptr::eq(loaded, &newer));
        let written = world.flash();
        assert!(written[..STORE] == flash[..STORE]);
        assert!(
            written[STORE + SLOT..CODE_SIZE]
                .iter()
                .all(|&byte| byte == 0)
        );
        assert!(ch555_loaded_settings(&written, STORE) == Some(loaded.clone()));
        assert_eq!(world.usb_id(), Some(qmk_id()));
    }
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

/// Lighting software sharing the stock HID interface can trigger unrelated input reports; the
/// backup ignores them and re-sends its read request.
#[test]
fn ignores_stock_replies_for_other_reads() {
    let world = stock_world(true);
    world.ch555().foreign_reports = 2;
    let backup = stock::back_up(&mut world.clone(), &mut |_| {}).unwrap();
    assert!(backup == ch555_stock());
    assert_eq!(world.ch555().foreign_reports, 0);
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
    for (reads_after_jump, state) in [
        (true, KeyboardState::Written),
        (false, KeyboardState::Unconfirmed),
    ] {
        let world = bootloader_world(reads_after_jump);
        world.ch555().firmware.clear();
        let error = update(&world).unwrap_err();
        assert!(matches!(error.cause, Cause::DidNotAppear(id) if id == qmk_id()));
        assert_eq!(error.keyboard, state);
        assert_holds(&world, &image());
    }
}

#[test]
fn reports_firmware_with_another_usb_id() {
    let other = keyboard("k582").qmk_id;
    let world = bootloader_world(false);
    world.ch555().firmware = vec![(ch555_qmk(qmk_id(), IMAGE_LEN), other)];
    let error = update(&world).unwrap_err();
    assert!(
        matches!(error.cause, Cause::OtherId { expected, found } if expected == qmk_id() && found == other),
        "{error}"
    );
    assert_eq!(error.keyboard, KeyboardState::Written);
    assert_holds(&world, &image());
}

#[test]
fn checks_the_data_flash_length_before_erasing() {
    let world = bootloader_world(true);
    let before = world.flash();
    let error = wch::flash(
        &mut world.clone(),
        &image(),
        &DataFlash::Write(vec![0; DATA_FLASH_SIZE - 1]),
        qmk_id(),
        &mut Target::default(),
        &mut no_replug,
    )
    .unwrap_err();
    assert_eq!(error.keyboard, KeyboardState::Unchanged);
    assert!(world.flash() == before);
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

/// Returns a simulated keyboard stuck in the Evision bootloader after stock firmware erased its
/// boot marker.
fn evision_bootloader_world(reads_after_jump: bool) -> World {
    let world = stock_world(reads_after_jump);
    world.fail_at(0, Fault::After);
    install(&world).unwrap_err();
    world.clear_fault();
    world.replug();
    assert_eq!(world.usb_id(), Some(evision::BOOTLOADER_ID));
    world
}

#[test]
fn install_from_the_evision_bootloader_recovers_from_a_pulled_cable() {
    let retry = |world: &World| match world.usb_id() {
        Some(id) if id == qmk_id() => Ok(()),
        _ => install(world),
    };
    for reads_after_jump in [true, false] {
        pull_the_cable_at_every_request(
            &|| evision_bootloader_world(reads_after_jump),
            &install,
            &retry,
            &assert_runs_qmk,
        );
    }
}

#[test]
fn replug_after_the_checker_recovers_from_a_pulled_cable() {
    let retry = |world: &World| {
        if world.usb_id() == Some(qmk_id()) {
            world.press_fn_esc();
        }
        update(world)
    };
    pull_the_cable_at_every_request(&replug_world, &update, &retry, &assert_runs_qmk);
}

#[test]
fn backup_recovers_from_a_pulled_cable() {
    pull_the_cable_during_backups(&|| stock_world(false), 97);
    let running = || ch555_running(&ch555_qmk(qmk_id(), IMAGE_LEN), qmk_id(), false);
    pull_the_cable_during_backups(&running, 97);
}

fn restore_stock(world: &World) -> Result<(), Error> {
    wch::flash(
        &mut world.clone(),
        &Image::parse(&ch555_stock()).unwrap(),
        &DataFlash::Erase,
        CH555_STOCK_ID,
        &mut Target::default(),
        &mut on_replug(world),
    )
}

#[test]
fn stock_restore_recovers_from_a_pulled_cable() {
    let retry = |world: &World| match world.usb_id() {
        Some(id) if id == CH555_STOCK_ID => Ok(()),
        Some(id) if id == qmk_id() => {
            world.press_fn_esc();
            restore_stock(world)
        }
        _ => restore_stock(world),
    };
    let expected = |world: &World| {
        let mut stock = ch555_stock();
        stock[CODE_SIZE..BACKUP_SIZE].fill(0);
        assert!(world.flash() == stock);
        world.replug();
        assert_eq!(world.usb_id(), Some(CH555_STOCK_ID));
    };
    for reads_after_jump in [true, false] {
        pull_the_cable_at_some_requests(
            &|| bootloader_world(reads_after_jump),
            &restore_stock,
            &retry,
            &expected,
            97,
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
            &DataFlash::Keep,
            CH555_STOCK_ID,
            &mut Target::default(),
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
    let world = replug_world();
    let events = world.clone();
    wch::flash(
        &mut world.clone(),
        &image(),
        &DataFlash::Keep,
        qmk_id(),
        &mut Target::default(),
        &mut |event| {
            if event == Event::Replug {
                events.schedule_replug(0, "2-4");
            }
        },
    )
    .unwrap();
    assert_runs_qmk(&world);
}

#[test]
fn does_not_write_to_another_keyboard_after_the_replug() {
    let world = replug_world();
    let mut other = ch555_chip(false);
    other.uid[0] ^= 0xFF;
    // Zeroing the first two bytes makes power-up enter the bootloader while leaving the rest of
    // code flash populated, so an unintended erase would alter it.
    other.flash[..2].fill(0);
    let other_flash = other.flash.clone();
    let events = world.clone();
    let other = std::cell::Cell::new(Some(other));
    let error = wch::flash(
        &mut world.clone(),
        &image(),
        &DataFlash::Keep,
        qmk_id(),
        &mut Target::default(),
        &mut |event| {
            if event == Event::Replug {
                let index = events.add("1-9", Chip::Ch555(other.take().unwrap()));
                events.schedule_replug(index, "1-1");
            }
        },
    )
    .unwrap_err();
    assert!(matches!(error.cause, Cause::OtherKeyboard), "{error}");
    assert_eq!(error.keyboard, KeyboardState::NeedsFlash);
    assert!(world.flash_of(1) == other_flash);
}

#[test]
fn reports_a_missing_replug() {
    let world = replug_world();
    let error = wch::flash(
        &mut world.clone(),
        &image(),
        &DataFlash::Keep,
        qmk_id(),
        &mut Target::default(),
        &mut |_| {},
    )
    .unwrap_err();
    assert!(matches!(error.cause, Cause::NotReplugged));
    assert_eq!(error.keyboard, KeyboardState::NeedsFlash);
    world.replug();
    update(&world).unwrap();
    assert_runs_qmk(&world);
}

#[test]
fn falls_back_to_a_replug_if_the_bootloader_rejects_the_image_for_the_checker() {
    let world = bootloader_world(false);
    world.ch555().rejected_programs = 1;
    let events = world.clone();
    let mut details = Vec::new();
    let mut replugs = 0;
    wch::flash(
        &mut world.clone(),
        &image(),
        &DataFlash::Keep,
        qmk_id(),
        &mut Target::default(),
        &mut |event| match event {
            Event::Replug => {
                replugs += 1;
                events.schedule_replug(0, "1-1");
            }
            Event::Detail(detail) => details.push(detail),
            _ => {}
        },
    )
    .unwrap();
    assert_eq!(replugs, 1);
    let rejected = "The bootloader rejected the image for the checker";
    assert!(
        details.iter().any(|detail| detail == rejected),
        "{details:?}"
    );
    assert_runs_qmk(&world);
}

#[test]
fn reports_a_rejected_write() {
    let world = bootloader_world(true);
    world.ch555().rejected_programs = 1;
    let error = update(&world).unwrap_err();
    assert!(
        matches!(error.cause, Cause::UnexpectedReply(ref text) if text.starts_with("command A5")),
        "{error}"
    );
    assert_eq!(error.keyboard, KeyboardState::NeedsFlash);
    update(&world).unwrap();
    assert_runs_qmk(&world);
}

#[test]
fn does_not_write_to_another_keyboard_after_the_checker() {
    let world = replug_world();
    let events = world.clone();
    let error = wch::flash(
        &mut world.clone(),
        &image(),
        &DataFlash::Keep,
        qmk_id(),
        &mut Target::default(),
        &mut |event| {
            if event == Event::Checking {
                events.ch555().uid[0] ^= 0xFF;
                events.take_requests();
            }
        },
    )
    .unwrap_err();
    assert!(matches!(error.cause, Cause::OtherKeyboard), "{error}");
    let erases = world
        .take_requests()
        .iter()
        .filter(|request| matches!(request, Request::BulkWrite(packet) if packet[0] == 0xA4))
        .count();
    assert_eq!(erases, 0);
}

#[test]
fn refuses_several_bootloaders_after_the_replug() {
    let world = replug_world();
    let mut other = ch555_chip(false);
    other.uid[0] ^= 0xFF;
    other.flash[..CODE_SIZE].fill(0);
    let data = image().data().to_vec();
    other.flash[..data.len()].copy_from_slice(&data);
    other.firmware.push((data, qmk_id()));
    let other_flash = other.flash.clone();
    let other = world.add("1-9", Chip::Ch555(other));
    let events = world.clone();
    let error = wch::flash(
        &mut world.clone(),
        &image(),
        &DataFlash::Keep,
        qmk_id(),
        &mut Target::default(),
        &mut |event| {
            if event == Event::Replug {
                events.schedule_replug(0, "1-1");
                // Have the second keyboard enter bootloader mode while the target keyboard
                // reconnects.
                events.schedule_fn_esc(other, Duration::from_secs(10));
            }
        },
    )
    .unwrap_err();
    assert!(
        matches!(error.cause, Cause::SeveralFound(ref found) if found.len() == 2),
        "{error}"
    );
    assert_eq!(error.keyboard, KeyboardState::NeedsFlash);
    assert!(world.flash_of(other) == other_flash);
}

#[test]
fn reports_a_keyboard_running_firmware_after_the_replug() {
    for port in ["1-1", "2-1"] {
        let world = replug_world();
        let other = world.add("1-9", Chip::Ch555(ch555_chip(true)));
        let other_flash = world.flash_of(other);
        let events = world.clone();
        let error = wch::flash(
            &mut world.clone(),
            &image(),
            &DataFlash::Keep,
            qmk_id(),
            &mut Target::default(),
            &mut |event| {
                if event == Event::Replug {
                    events.schedule_replug(other, port);
                }
            },
        )
        .unwrap_err();
        assert!(
            matches!(error.cause, Cause::DidNotAppear(id) if id == wch::BOOTLOADER_ID),
            "{port}: {error}"
        );
        assert_eq!(error.keyboard, KeyboardState::NeedsFlash);
        assert!(world.flash_of(other) == other_flash);
    }
}

/// If the firmware does not enumerate after the checker finishes, the user is prompted to replug
/// and may connect the keyboard to a different port.
#[test]
fn accepts_firmware_at_another_port_after_the_checker() {
    let world = bootloader_world(false);
    world.set_detection_time(Duration::from_secs(40));
    let events = world.clone();
    let mut replugs = 0;
    wch::flash(
        &mut world.clone(),
        &image(),
        &DataFlash::Keep,
        qmk_id(),
        &mut Target::default(),
        &mut |event| {
            if event == Event::Replug {
                replugs += 1;
                events.set_detection_time(Duration::from_secs(1));
                events.schedule_replug(0, "2-4");
            }
        },
    )
    .unwrap();
    assert_eq!(replugs, 1);
    assert_runs_qmk(&world);
}

/// Holding Esc at power-up makes QMK enter the WCH bootloader. Here Esc is held during the
/// post-checker replug, so the bootloader comes up with no checker result and the tool resets the
/// chip again.
#[test]
fn resets_again_if_esc_is_held_during_the_replug_after_the_checker() {
    let world = bootloader_world(false);
    world.set_detection_time(Duration::from_secs(40));
    let events = world.clone();
    let mut releases = 0;
    wch::flash(
        &mut world.clone(),
        &image(),
        &DataFlash::Keep,
        qmk_id(),
        &mut Target::default(),
        &mut |event| match event {
            Event::Replug => {
                events.set_detection_time(Duration::from_secs(1));
                events.ch555().esc_held = 1;
                events.schedule_replug(0, "1-1");
            }
            Event::ReleaseKeys => releases += 1,
            _ => {}
        },
    )
    .unwrap();
    assert_eq!(releases, 1);
    assert_runs_qmk(&world);
}

#[test]
fn flashes_after_esc_is_held_at_plug_in() {
    let old = ch555_qmk(qmk_id(), 0x2000);
    let world = ch555_running(&old, qmk_id(), false);
    world
        .ch555()
        .firmware
        .push((image().data().to_vec(), qmk_id()));
    world.ch555().esc_held = 1;
    world.replug();
    assert_eq!(world.usb_id(), Some(wch::BOOTLOADER_ID));
    update(&world).unwrap();
    assert_runs_qmk(&world);
}

/// On real keyboards, the first READ_CONFIG reply after the bootloader starts can contain bytes
/// from earlier replies instead of the UID. Flashing should use the UID that the next two replies
/// agree on.
#[test]
fn ignores_a_stale_uid_in_the_first_reply() {
    for uid in [None, Some([0x9F, 0, 0, 0, 0, 0, 0, 0])] {
        let world = bootloader_world(true);
        // The stale bytes sum to 0xBF, so a key derived from them still passes SET_KEY with this
        // UID.
        if let Some(uid) = uid {
            world.ch555().uid = uid;
        }
        world.ch555().stale_uid = 1;
        update(&world).unwrap();
        assert_runs_qmk(&world);
    }
}

#[test]
fn stops_before_erasing_if_the_replies_do_not_agree_on_the_uid() {
    let world = bootloader_world(true);
    world.ch555().stale_uid = 2;
    let before = world.flash();
    let error = update(&world).unwrap_err();
    assert!(
        matches!(error.cause, Cause::UnexpectedReply(ref text) if text.contains("different UID")),
        "{error}"
    );
    assert_eq!(error.keyboard, KeyboardState::Unchanged);
    assert!(world.flash() == before);
}

/// Once the checker writes the first page, it erases itself. Because the firmware image is already
/// complete, it still boots if power is cut during that self-erase.
#[test]
fn starts_the_firmware_after_a_power_cut_while_the_checker_erases_itself() {
    let world = bootloader_world(false);
    world.ch555().power_fails_in_self_erase = true;
    let events = world.clone();
    let mut checking = false;
    let error = wch::flash(
        &mut world.clone(),
        &image(),
        &DataFlash::Keep,
        qmk_id(),
        &mut Target::default(),
        &mut |event| {
            if event == Event::Checking && !checking {
                checking = true;
                // The next request is END, which resets the chip to run the checker.
                events.fail_at(0, Fault::During);
            }
        },
    )
    .unwrap_err();
    world.clear_fault();
    assert_eq!(error.keyboard, KeyboardState::Unconfirmed);
    let checker = &world.flash()[0xEE80..CODE_SIZE];
    assert!(checker.iter().any(|&byte| byte != 0));
    world.replug();
    assert_eq!(world.usb_id(), Some(qmk_id()));
    world.press_fn_esc();
    update(&world).unwrap();
    assert_runs_qmk(&world);
}

/// A reply that was not ready before disconnect is never delivered.
#[test]
fn simulated_keyboard_drops_a_reply_after_an_unplug() {
    let mut world = bootloader_world(true);
    let device = world.devices().remove(0);
    let mut bulk = world.open_bulk(&device).unwrap();
    let timeout = Duration::from_secs(30);
    bulk.write(&[0xA7, 2, 0, 0x1F, 0], timeout).unwrap();
    bulk.read(timeout).unwrap();
    world.schedule_replug(0, "1-1");
    bulk.write(&[0xA4, 1, 0, 60], timeout).unwrap();
    let error = bulk.read(timeout).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotConnected);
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

#[test]
fn reports_stock_firmware_that_did_not_start_the_evision_bootloader() {
    let world = stock_world(true);
    let before = world.flash();
    world.fail_at(0, Fault::Stall);
    let error = install(&world).unwrap_err();
    assert!(matches!(error.cause, Cause::Usb(_)), "{error}");
    assert_eq!(error.keyboard, KeyboardState::Unchanged);
    assert!(world.flash() == before);
    assert_eq!(world.usb_id(), Some(CH555_STOCK_ID));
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

fn data_flash() -> Vec<u8> {
    filler(DATA_FLASH_SIZE, 11)
}

fn update_with(world: &World, data_flash: &DataFlash) -> Result<(), Error> {
    wch::flash(
        &mut world.clone(),
        &image(),
        data_flash,
        qmk_id(),
        &mut Target::default(),
        &mut on_replug(world),
    )
}

fn assert_runs_qmk_with(world: &World, data_flash: &[u8]) {
    let flash = world.flash();
    let (code, rest) = flash.split_at(CODE_SIZE);
    let (written, empty) = code.split_at(image().data().len());
    assert!(written == image().data());
    assert!(empty.iter().all(|&byte| byte == 0));
    assert!(rest[..DATA_FLASH_SIZE] == *data_flash);
    assert!(rest[DATA_FLASH_SIZE..] == ch555_stock()[BACKUP_SIZE..]);
    world.replug();
    assert_eq!(world.usb_id(), Some(qmk_id()));
}

/// Counts the raw HID flash-read requests in `requests`.
fn raw_reads(requests: &[Request]) -> usize {
    let is_read = |request: &&Request| matches!(request, Request::Write(report) if report.len() == 33 && report[1] == 0x82);
    requests.iter().filter(is_read).count()
}

#[test]
fn writes_and_verifies_data_flash() {
    let cases = [
        (DataFlash::Write(data_flash()), data_flash()),
        (DataFlash::Erase, vec![0; DATA_FLASH_SIZE]),
    ];
    for reads_after_jump in [true, false] {
        for (data_flash, expected) in &cases {
            let world = bootloader_world(reads_after_jump);
            wch::flash(
                &mut world.clone(),
                &image(),
                data_flash,
                qmk_id(),
                &mut Target::default(),
                &mut no_replug,
            )
            .unwrap();
            // When the bootloader cannot read flash, the firmware reads data flash back over raw
            // HID: one probe request followed by 28-byte chunks.
            let reads = raw_reads(&world.take_requests());
            assert_eq!(reads, if reads_after_jump { 0 } else { 1 + 37 });
            assert_runs_qmk_with(&world, expected);
        }
    }
}

#[test]
fn reports_data_flash_that_does_not_match() {
    let corrupt = CODE_SIZE + 0x20;
    for (reads_after_jump, state) in [
        (true, KeyboardState::NeedsFlash),
        (false, KeyboardState::Started),
    ] {
        let world = bootloader_world(reads_after_jump);
        world.ch555().corrupt_address = Some(corrupt);
        let error = update_with(&world, &DataFlash::Write(data_flash())).unwrap_err();
        let Cause::DataFlashMismatch { address } = error.cause else {
            panic!("{error}");
        };
        assert!((address..address + 56).contains(&corrupt), "{error}");
        assert_eq!(error.keyboard, state);
    }
}

#[test]
fn does_not_check_data_flash_with_firmware_that_cannot_read_it() {
    let world = bootloader_world(false);
    world.ch555().raw_read = RawRead::NoReply;
    let mut details = Vec::new();
    wch::flash(
        &mut world.clone(),
        &image(),
        &DataFlash::Write(data_flash()),
        qmk_id(),
        &mut Target::default(),
        &mut |event| {
            if let Event::Detail(detail) = event {
                details.push(detail);
            }
        },
    )
    .unwrap();
    assert!(details.iter().any(|detail| detail.contains("not checked")));
    assert_runs_qmk_with(&world, &data_flash());
}

#[test]
fn data_flash_write_recovers_from_a_pulled_cable() {
    let write = |world: &World| update_with(world, &DataFlash::Write(data_flash()));
    let retry = |world: &World| {
        if world.usb_id() == Some(qmk_id()) {
            world.press_fn_esc();
        }
        write(world)
    };
    for reads_after_jump in [true, false] {
        pull_the_cable_at_every_request(
            &|| bootloader_world(reads_after_jump),
            &write,
            &retry,
            &|world| assert_runs_qmk_with(world, &data_flash()),
        );
    }
}
