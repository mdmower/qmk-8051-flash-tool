// SPDX-License-Identifier: GPL-3.0-or-later

//! Backs up and flashes supported keyboards, choosing the right protocols for each
//! keyboard's MCU and current state.

use std::time::Duration;

use crate::connected::{self, Connected, Running};
use crate::error::{Cause, Error, KeyboardState};
use crate::firmware::{Firmware, Image};
use crate::host::{Host, POLL_INTERVAL};
use crate::keyboard::Mcu;
use crate::protocol::{Event, Target, evision, sinowealth, stock, wch};
use crate::settings::{self, DataFlash};

const ATTEMPTS: usize = 3;
/// How long to wait for the keyboard before retrying.
const RETRY_TIMEOUT: Duration = Duration::from_secs(60);

pub struct Backup {
    pub flash: Vec<u8>,
    /// False if the keyboard needs a replug to start its firmware.
    pub restarted: bool,
}

/// Checks whether the connected keyboard can be backed up, returning the reason if not.
pub fn check_backup(host: &mut dyn Host, keyboard: &Connected) -> Result<(), Cause> {
    match (keyboard.mcu, keyboard.running) {
        (_, running) if running.is_bootloader() => Err(Cause::InBootloader),
        (Mcu::Ch555, Running::Qmk) => settings::ch555::check_readable(host, &keyboard.device),
        _ => Ok(()),
    }
}

/// Reads the keyboard's flash into a backup. Most backups cover the full 64 KB, but on CH555
/// keyboards running QMK they contain only the firmware region and data flash.
pub fn back_up(host: &mut dyn Host, report: &mut dyn FnMut(Event)) -> Result<Backup, Error> {
    let unchanged = |cause: Cause| cause.with(KeyboardState::Unchanged);
    let keyboard = connected::find(host).map_err(unchanged)?;
    if keyboard.running.is_bootloader() {
        return Err(unchanged(Cause::InBootloader));
    }
    match keyboard.mcu {
        Mcu::Ch555 if keyboard.running == Running::Qmk => Ok(Backup {
            flash: settings::ch555::back_up(host, report)?,
            restarted: true,
        }),
        Mcu::Ch555 => Ok(Backup {
            flash: stock::back_up(host, report)?,
            restarted: true,
        }),
        Mcu::Sh68f90a => {
            let backup = sinowealth::back_up(host, report)?;
            Ok(Backup {
                flash: backup.flash,
                restarted: backup.restarted,
            })
        }
    }
}

/// Checks that the firmware is a possible match for this keyboard. Stock firmware and
/// bootloaders only narrow down the model, so the user still has to verify it against the
/// label.
pub fn check_match(firmware: &Firmware, keyboard: &Connected) -> Result<(), Cause> {
    let matches = firmware
        .keyboards()
        .iter()
        .any(|for_keyboard| keyboard.keyboards.contains(for_keyboard));
    if matches {
        Ok(())
    } else {
        Err(Cause::WrongFirmware)
    }
}

/// Fails if the connected keyboard no longer matches `expected`, which the caller found before
/// prompting the user. Because bootloaders and stock firmware don't identify the specific keyboard,
/// a device on the same port with the same USB ID counts as unchanged.
pub fn check_unchanged(host: &mut dyn Host, expected: &Connected) -> Result<(), Cause> {
    let keyboard = connected::find(host)?;
    if keyboard == *expected {
        Ok(())
    } else if keyboard.device.port != expected.device.port {
        Err(Cause::OtherPort)
    } else {
        Err(Cause::OtherKeyboard)
    }
}

/// Returns whether the user must trigger the bootloader on the keyboard (Fn+Esc) before
/// calling `flash`. Only CH555 keyboards running QMK need this; on all others, `flash`
/// enters the bootloader itself.
pub fn needs_bootloader_key(keyboard: &Connected) -> bool {
    keyboard.mcu == Mcu::Ch555 && keyboard.running == Running::Qmk
}

/// Flashes firmware to `keyboard` (for an initial install, update, or restore), writing
/// `data_flash` as well on CH555 keyboards. `keyboard` is the device the caller checked; it may
/// have entered its bootloader since then, as long as it is still on the same port. Retries
/// automatically if a failure occurs after flash has been erased, since the user may not have
/// another keyboard to trigger a retry.
pub fn flash(
    host: &mut dyn Host,
    keyboard: &Connected,
    firmware: &Firmware,
    data_flash: &DataFlash,
    report: &mut dyn FnMut(Event),
) -> Result<(), Error> {
    let mut target = Target::at_port(&keyboard.device.port);
    let mut attempts_left = ATTEMPTS;
    let mut state = if keyboard.running.is_bootloader() {
        KeyboardState::AlreadyInBootloader
    } else {
        KeyboardState::Unchanged
    };
    loop {
        let mut has_written = false;
        let result = flash_once(host, firmware, data_flash, &mut target, &mut |event| {
            has_written |= matches!(event, Event::Writing { .. });
            report(event);
        });
        let mut error = match result {
            Ok(()) => return Ok(()),
            Err(error) => error,
        };
        // If an attempt fails before writing, keep the keyboard's prior state.
        if error.keyboard == KeyboardState::Unchanged {
            error.keyboard = state;
        }
        // A failed erase request may never have reached the keyboard, so an incomplete first page
        // from an earlier attempt remains incomplete until this attempt begins writing.
        if state == KeyboardState::FirstPageIncomplete
            && error.keyboard == KeyboardState::NeedsFlash
            && !has_written
        {
            error.keyboard = state;
        }
        state = error.keyboard;
        attempts_left -= 1;
        let is_erased = matches!(
            error.keyboard,
            KeyboardState::NeedsFlash | KeyboardState::FirstPageIncomplete
        );
        if attempts_left == 0 || !is_erased || !can_retry(&error.cause) {
            return Err(error);
        }
        report(Event::Retrying {
            error: error.to_string(),
            attempts_left,
        });
        match wait_until_ready(host, firmware, &target) {
            Ok(true) => {}
            Ok(false) => return Err(error),
            Err(cause) => return Err(cause.with(error.keyboard)),
        }
    }
}

/// Retrying could write to the wrong keyboard if a different one is connected.
fn can_retry(cause: &Cause) -> bool {
    !matches!(
        cause,
        Cause::OtherKeyboard | Cause::SeveralFound(_) | Cause::WrongFirmware
    )
}

/// Waits for the keyboard to reappear in bootloader mode. A keyboard with erased flash can only
/// start its bootloader, so a device running firmware must be a different keyboard. Returns
/// `Ok(false)` on timeout, or an error if `target.check` rejects the bootloader.
fn wait_until_ready(
    host: &mut dyn Host,
    firmware: &Firmware,
    target: &Target,
) -> Result<bool, Cause> {
    let deadline = host.now() + RETRY_TIMEOUT;
    while host.now() < deadline {
        // Also gives a disconnecting keyboard time to disappear.
        host.sleep(4 * POLL_INTERVAL);
        let Ok(keyboard) = connected::find(host) else {
            continue;
        };
        if keyboard.running.is_bootloader() && check_match(firmware, &keyboard).is_ok() {
            return target.check(&keyboard.device).map(|()| true);
        }
    }
    Ok(false)
}

fn flash_once(
    host: &mut dyn Host,
    firmware: &Firmware,
    data_flash: &DataFlash,
    target: &mut Target,
    report: &mut dyn FnMut(Event),
) -> Result<(), Error> {
    let unchanged = |cause: Cause| cause.with(KeyboardState::Unchanged);
    let keyboard = connected::find(host).map_err(unchanged)?;
    target.accept(&keyboard.device).map_err(unchanged)?;
    check_match(firmware, &keyboard).map_err(unchanged)?;
    let id = firmware.usb_id();
    match firmware.image() {
        Image::Ch555(image) if keyboard.running == Running::WchBootloader => {
            wch::flash(host, image, data_flash, id, target, report)
        }
        Image::Ch555(image) => evision::install(host, image, data_flash, id, target, report),
        Image::Sh68f90a(image) => sinowealth::flash(host, image, id, target, report),
    }
}
