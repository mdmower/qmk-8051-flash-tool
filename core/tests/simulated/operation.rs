// SPDX-License-Identifier: GPL-3.0-or-later

use std::cell::RefCell;
use std::io;
use std::rc::Rc;

use flash_core::image::Format;
use flash_core::protocol::{evision, sinowealth, wch};
use flash_core::recording::{Log, RecordingHost};
use flash_core::settings::DataFlash;
use flash_core::{
    Cause, Connected, DriverProblem, Event, Firmware, KEYBOARDS, KeyboardState, UsbDevice,
    connected, operation,
};

use crate::images::{
    ch555_chip, ch555_qmk, ch555_running, ch555_stock, keyboard, sh68f90a_firmware,
    sh68f90a_running, sinowealth_bootloader,
};
use crate::pull_the_cable_at_every_request;
use crate::sim::sh68f90a::Sh68f90a;
use crate::sim::{Chip, Fault, Request, World};

fn k580_firmware() -> Firmware {
    let image = ch555_qmk(keyboard("k580").qmk_id, 0x3000);
    Firmware::parse(&image, Format::Binary).unwrap()
}

fn found(world: &World) -> Connected {
    connected::find(&mut world.clone()).unwrap()
}

fn k580_in_bootloader() -> World {
    let id = keyboard("k580").qmk_id;
    let world = ch555_running(&ch555_qmk(id, 0x3000), id, true);
    world.press_fn_esc();
    world
}

#[test]
fn identifies_firmware_for_every_keyboard() {
    for keyboard in &KEYBOARDS {
        let image = match keyboard.mcu {
            flash_core::Mcu::Ch555 => ch555_qmk(keyboard.qmk_id, 0x3000),
            flash_core::Mcu::Sh68f90a => sh68f90a_firmware(keyboard.qmk_id, 0x8000),
        };
        let firmware = Firmware::parse(&image, Format::Binary).unwrap();
        assert_eq!(firmware.keyboards(), [keyboard]);
        assert!(firmware.is_qmk());
    }
    let stock = Firmware::parse(&ch555_stock(), Format::Binary).unwrap();
    assert_eq!(stock.keyboards().len(), 6);
    assert!(!stock.is_qmk());
}

#[test]
fn driver_problems_block_only_keyboards_that_need_the_wch_bootloader() {
    let k580 = keyboard("k580");
    let k668 = keyboard("k668");
    for (id, not_installed, emulated) in [
        (k580.stock_id, true, true),
        (evision::BOOTLOADER_ID, true, true),
        (k580.qmk_id, true, true),
        (wch::BOOTLOADER_ID, false, true),
        (k668.stock_id, false, false),
        (k668.qmk_id, false, false),
        (sinowealth::BOOTLOADER_ID, false, false),
    ] {
        let device = UsbDevice {
            id,
            port: "1-1".to_owned(),
        };
        let keyboard = Connected::identify(device).unwrap();
        let blocks = |problem: DriverProblem| problem.blocks(&keyboard);
        assert_eq!(blocks(DriverProblem::NotInstalled), not_installed, "{id}");
        assert_eq!(blocks(DriverProblem::Emulated), emulated, "{id}");
    }
}

/// Flashes `world` while cutting power during each of the first `failures` attempts, returning the
/// retry count and final result.
fn flash_with_failures(world: &World, failures: usize) -> (usize, Result<(), flash_core::Error>) {
    let mut retries = 0;
    let mut report = |event| match event {
        Event::Erasing if retries < failures => world.fail_at(10, Fault::During),
        Event::Retrying { .. } => {
            retries += 1;
            world.clear_fault();
            world.replug();
        }
        _ => {}
    };
    let result = operation::flash(
        &mut world.clone(),
        &found(world),
        &k580_firmware(),
        &DataFlash::Keep,
        &mut report,
    );
    (retries, result)
}

#[test]
fn retries_a_failed_flash_twice() {
    for failures in 0..=2 {
        let world = k580_in_bootloader();
        let (retries, result) = flash_with_failures(&world, failures);
        result.unwrap();
        assert_eq!(retries, failures);
        assert_eq!(world.usb_id(), Some(keyboard("k580").qmk_id));
    }
    let (retries, result) = flash_with_failures(&k580_in_bootloader(), 3);
    assert_eq!(retries, 2);
    assert_eq!(result.unwrap_err().keyboard, KeyboardState::NeedsFlash);
}

/// Flashes `firmware` and repeats the configured cable disconnect at the same request during the
/// first automatic retry.
fn flash_pulling_the_cable_twice(
    world: &World,
    firmware: &Firmware,
) -> Result<(), flash_core::Error> {
    let fault = world.fault();
    let mut retries = 0;
    let mut report = |event| {
        if let Event::Retrying { .. } = event {
            retries += 1;
            world.replug();
            if let Some((index, fault)) = fault.filter(|_| retries == 1) {
                world.fail_at(index, fault);
            }
        }
    };
    operation::flash(
        &mut world.clone(),
        &found(world),
        firmware,
        &DataFlash::Keep,
        &mut report,
    )
}

#[test]
fn recovers_from_a_cable_pulled_in_two_attempts() {
    let k580 = keyboard("k580").qmk_id;
    let image = ch555_qmk(k580, 0x0B05);
    let k580_firmware = Firmware::parse(&image, Format::Binary).unwrap();
    let k580_world = || {
        let world = ch555_running(&ch555_qmk(k580, 0x3000), k580, true);
        world.ch555().firmware.push((image.clone(), k580));
        world.press_fn_esc();
        world
    };
    let k580_retry = |world: &World| {
        if world.usb_id() == Some(k580) {
            world.press_fn_esc();
        }
        flash_pulling_the_cable_twice(world, &k580_firmware)
    };
    let k580_runs = |world: &World| {
        assert!(world.flash().starts_with(&image));
        world.replug();
        assert_eq!(world.usb_id(), Some(k580));
    };
    pull_the_cable_at_every_request(
        &k580_world,
        &|world| flash_pulling_the_cable_twice(world, &k580_firmware),
        &k580_retry,
        &k580_runs,
    );

    let k668 = keyboard("k668").qmk_id;
    let qmk = sh68f90a_firmware(k668, 0x2000);
    let k668_firmware = Firmware::parse(&qmk, Format::Binary).unwrap();
    let k668_world = || {
        let world = sh68f90a_running(&sh68f90a_firmware(k668, 0x8000), k668);
        world.sh68f90a().firmware.push((qmk.clone(), k668));
        world
    };
    let k668_flash = |world: &World| flash_pulling_the_cable_twice(world, &k668_firmware);
    let k668_runs = |world: &World| {
        assert!(world.sh68f90a().backup_form().starts_with(&qmk));
        world.replug();
        assert_eq!(world.usb_id(), Some(k668));
    };
    pull_the_cable_at_every_request(&k668_world, &k668_flash, &k668_flash, &k668_runs);
}

/// The second and third attempts fail before erasing, so the keyboard still needs the flash started
/// by the first attempt.
#[test]
fn keeps_the_state_of_an_earlier_attempt() {
    let world = k580_in_bootloader();
    let mut retries = 0;
    let mut report = |event| match event {
        Event::Erasing => world.fail_at(10, Fault::During),
        Event::Retrying { .. } => {
            retries += 1;
            world.replug();
            world.fail_at(0, Fault::Before);
        }
        _ => {}
    };
    let result = operation::flash(
        &mut world.clone(),
        &found(&world),
        &k580_firmware(),
        &DataFlash::Keep,
        &mut report,
    );
    assert_eq!(result.unwrap_err().keyboard, KeyboardState::NeedsFlash);
    assert_eq!(retries, 2);
}

/// A keyboard already in bootloader mode may be there from an earlier failed flash, so replugging
/// might not boot its firmware.
#[test]
fn reports_a_keyboard_that_was_already_in_the_bootloader() {
    let world = k580_in_bootloader();
    world.take_requests();
    world.fail_at(0, Fault::Stall);
    let error = operation::flash(
        &mut world.clone(),
        &found(&world),
        &k580_firmware(),
        &DataFlash::Keep,
        &mut |_| {},
    )
    .unwrap_err();
    assert_eq!(error.keyboard, KeyboardState::AlreadyInBootloader);
    let help = error.help("run it again.").join("\n");
    assert!(help.contains("stays in bootloader mode"), "{help}");
    assert!(help.contains("To try again, run it again."), "{help}");
}

/// If a retry fails on the erase request, the incomplete first page from the first attempt may not
/// have been erased, so the keyboard still must not be unplugged.
#[test]
fn keeps_an_incomplete_first_page_until_a_retry_writes() {
    let world = k580_in_bootloader();
    world.take_requests();
    operation::flash(
        &mut world.clone(),
        &found(&world),
        &k580_firmware(),
        &DataFlash::Keep,
        &mut |_| {},
    )
    .unwrap();
    let first_page = world
        .take_requests()
        .iter()
        .position(|request| matches!(request, Request::BulkWrite(data) if data[0] == 0xA5 && data[3..7] == [0; 4]))
        .unwrap();

    let world = k580_in_bootloader();
    world.take_requests();
    world.fail_at(first_page, Fault::Stall);
    let mut retries = 0;
    let mut report = |event| {
        if let Event::Retrying { .. } = event {
            retries += 1;
            // Requests 0-7 are the write/read pairs for READ_CONFIG (twice), IDENTIFY, and SET_KEY;
            // request 8 is the erase.
            world.take_requests();
            world.fail_at(8, Fault::Stall);
        }
    };
    let error = operation::flash(
        &mut world.clone(),
        &found(&world),
        &k580_firmware(),
        &DataFlash::Keep,
        &mut report,
    )
    .unwrap_err();
    assert_eq!(retries, 2);
    assert_eq!(
        error.keyboard,
        KeyboardState::FirstPageIncomplete,
        "{error}"
    );
}

#[test]
fn does_not_retry_with_another_keyboard() {
    let id = keyboard("k580").qmk_id;
    let world = ch555_running(&ch555_qmk(id, 0x3000), id, false);
    // The checker reports an error, so flashing falls back to a replug.
    world.ch555().known_bootloader = false;
    world.press_fn_esc();
    let mut other = ch555_chip(false);
    other.uid[0] ^= 1;
    // Zeroing the first two bytes makes power-up enter the bootloader while leaving the rest of
    // code flash populated, so an unintended erase would alter it.
    other.flash[..2].fill(0);
    let before = other.flash.clone();
    let mut other = Some(other);
    let mut report = |event| match event {
        Event::Replug => {
            let other = world.add("1-9", Chip::Ch555(other.take().unwrap()));
            world.schedule_replug(other, "1-1");
        }
        Event::Retrying { .. } => panic!("retried"),
        _ => {}
    };
    let error = operation::flash(
        &mut world.clone(),
        &found(&world),
        &k580_firmware(),
        &DataFlash::Keep,
        &mut report,
    )
    .unwrap_err();
    assert!(matches!(error.cause, Cause::OtherKeyboard), "{error}");
    assert!(world.flash_of(1) == before);
}

#[test]
fn does_not_write_firmware_for_another_keyboard() {
    let keyboard = keyboard("k668");
    let world = sh68f90a_running(&sh68f90a_firmware(keyboard.qmk_id, 0x8000), keyboard.qmk_id);
    let result = operation::flash(
        &mut world.clone(),
        &found(&world),
        &k580_firmware(),
        &DataFlash::Keep,
        &mut |_| {},
    );
    let error = result.unwrap_err();
    assert!(matches!(error.cause, Cause::WrongFirmware), "{error}");
    assert_eq!(world.take_requests(), []);
}

#[test]
fn does_not_flash_a_keyboard_that_moved_to_another_port() {
    let k668 = keyboard("k668");
    let world = sh68f90a_running(&sh68f90a_firmware(k668.stock_id, 0x8000), k668.stock_id);
    let keyboard = found(&world);
    world.replug_into("1-2");
    let qmk = sh68f90a_firmware(k668.qmk_id, 0x8000);
    let firmware = Firmware::parse(&qmk, Format::Binary).unwrap();
    let error = operation::flash(
        &mut world.clone(),
        &keyboard,
        &firmware,
        &DataFlash::Keep,
        &mut |_| {},
    )
    .unwrap_err();
    assert!(matches!(error.cause, Cause::OtherPort), "{error}");
    assert_eq!(error.keyboard, KeyboardState::Unchanged);
    assert_eq!(world.take_requests(), []);
}

#[test]
fn retries_with_the_same_wch_bootloader_at_another_port() {
    let world = k580_in_bootloader();
    let mut retries = 0;
    let mut report = |event| match event {
        Event::Erasing if retries == 0 => world.fail_at(10, Fault::During),
        Event::Retrying { .. } => {
            retries += 1;
            world.clear_fault();
            world.replug_into("1-2");
        }
        _ => {}
    };
    operation::flash(
        &mut world.clone(),
        &found(&world),
        &k580_firmware(),
        &DataFlash::Keep,
        &mut report,
    )
    .unwrap();
    assert_eq!(retries, 1);
    assert_eq!(world.usb_id(), Some(keyboard("k580").qmk_id));
}

#[test]
fn does_not_retry_with_a_sinowealth_bootloader_at_another_port() {
    let k668 = keyboard("k668");
    let qmk = sh68f90a_firmware(k668.qmk_id, 0x8000);
    let world = sh68f90a_running(&qmk, k668.qmk_id);
    let mut retries = 0;
    let mut report = |event| match event {
        Event::Erasing => world.fail_at(3, Fault::During),
        Event::Retrying { .. } => {
            retries += 1;
            world.clear_fault();
            world.replug_into("1-2");
            world.take_requests();
        }
        _ => {}
    };
    let firmware = Firmware::parse(&qmk, Format::Binary).unwrap();
    let error = operation::flash(
        &mut world.clone(),
        &found(&world),
        &firmware,
        &DataFlash::Keep,
        &mut report,
    )
    .unwrap_err();
    assert!(matches!(error.cause, Cause::OtherPort), "{error}");
    assert_eq!(error.keyboard, KeyboardState::NeedsFlash);
    assert_eq!(retries, 1);
    assert_eq!(world.take_requests(), []);
}

/// A keyboard with erased flash can only boot into its bootloader, so a device running firmware on
/// the same port must be a different keyboard.
#[test]
fn does_not_retry_with_a_keyboard_running_firmware() {
    let k668 = keyboard("k668");
    let qmk = sh68f90a_firmware(k668.qmk_id, 0x8000);
    let world = sh68f90a_running(&qmk, k668.qmk_id);
    let stock = sh68f90a_firmware(k668.stock_id, 0x8000);
    let other = Sh68f90a::new(&stock, k668.stock_id, &sinowealth_bootloader());
    let before = other.flash.clone();
    let mut other = Some(other);
    let mut report = |event| match event {
        Event::Erasing => world.fail_at(3, Fault::During),
        Event::Retrying { .. } => {
            world.clear_fault();
            world.add("1-1", Chip::Sh68f90a(other.take().unwrap()));
        }
        _ => {}
    };
    let firmware = Firmware::parse(&qmk, Format::Binary).unwrap();
    let error = operation::flash(
        &mut world.clone(),
        &found(&world),
        &firmware,
        &DataFlash::Keep,
        &mut report,
    )
    .unwrap_err();
    assert_eq!(error.keyboard, KeyboardState::NeedsFlash);
    assert!(other.is_none());
    assert!(world.flash_of(1) == before);
}

#[test]
fn does_not_retry_with_another_wch_bootloader() {
    for port in ["1-1", "1-2"] {
        let world = k580_in_bootloader();
        let mut other = ch555_chip(true);
        other.uid[0] ^= 1;
        // Power-up enters the bootloader with the rest of code flash still populated, so an
        // unintended erase would alter it.
        other.flash[..2].fill(0);
        let before = other.flash.clone();
        let mut other = Some(other);
        let mut report = |event| match event {
            Event::Erasing => world.fail_at(10, Fault::During),
            Event::Retrying { .. } => {
                world.clear_fault();
                world.add(port, Chip::Ch555(other.take().unwrap()));
            }
            _ => {}
        };
        let error = operation::flash(
            &mut world.clone(),
            &found(&world),
            &k580_firmware(),
            &DataFlash::Keep,
            &mut report,
        )
        .unwrap_err();
        assert!(
            matches!(error.cause, Cause::OtherKeyboard),
            "{port}: {error}"
        );
        assert_eq!(error.keyboard, KeyboardState::NeedsFlash);
        assert!(world.flash_of(1) == before);
    }
}

#[derive(Clone, Default)]
struct Buffer(Rc<RefCell<Vec<u8>>>);

impl io::Write for Buffer {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn records_every_request() {
    let world = k580_in_bootloader();
    let buffer = Buffer::default();
    let mut host = world.clone();
    let mut host = RecordingHost::new(&mut host, Log::new(buffer.clone()));
    operation::flash(
        &mut host,
        &found(&world),
        &k580_firmware(),
        &DataFlash::Keep,
        &mut |_| {},
    )
    .unwrap();

    let log = String::from_utf8(buffer.0.borrow().clone()).unwrap();
    // The log also contains the final read, which fails because the keyboard restarted.
    let requests = log
        .lines()
        .filter(|line| line.contains("  write ") || line.contains("  read: "))
        .filter(|line| !line.contains("failed"));
    assert_eq!(requests.count(), world.take_requests().len());
    assert!(log.contains("  connected: 4348:55e0 at 1-1\n"));
    assert!(log.contains("  disconnected: 4348:55e0 at 1-1\n"));
    assert!(log.contains("  write A7 02 00 1F 00\n"));
}
