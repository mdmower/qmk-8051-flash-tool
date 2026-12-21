// SPDX-License-Identifier: GPL-3.0-or-later

//! Backs up and flashes supported keyboards, choosing the right protocols for each
//! keyboard's MCU and current state.

use std::time::Duration;

use crate::connected::{self, Connected, Running};
use crate::error::{Cause, Error, KeyboardState};
use crate::firmware::{Firmware, Image};
use crate::host::{Host, POLL_INTERVAL};
use crate::keyboard::Mcu;
use crate::protocol::{Event, evision, sinowealth, stock, wch};

const ATTEMPTS: usize = 3;
/// How long to wait for the keyboard before retrying.
const RETRY_TIMEOUT: Duration = Duration::from_secs(60);

pub struct Backup {
    pub flash: Vec<u8>,
    /// False if the keyboard needs a replug to start its firmware.
    pub restarted: bool,
}

/// Reads the full 64 KB flash. CH555 keyboards only support this while running stock firmware.
pub fn back_up(host: &mut dyn Host, report: &mut dyn FnMut(Event)) -> Result<Backup, Error> {
    let unchanged = |cause: Cause| cause.with(KeyboardState::Unchanged);
    let keyboard = connected::find(host).map_err(unchanged)?;
    if keyboard.running.is_bootloader() {
        return Err(unchanged(Cause::InBootloader));
    }
    match keyboard.mcu {
        Mcu::Ch555 if keyboard.running != Running::Stock => Err(unchanged(Cause::CannotReadFlash)),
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

/// Returns whether the user must trigger the bootloader on the keyboard (Fn+Esc) before
/// calling `flash`. Only CH555 keyboards running QMK need this; on all others, `flash`
/// enters the bootloader itself.
pub fn needs_bootloader_key(keyboard: &Connected) -> bool {
    keyboard.mcu == Mcu::Ch555 && keyboard.running == Running::Qmk
}

/// Writes firmware to the connected keyboard (initial install, update, or restore). If
/// flashing fails after the flash has been erased, retries automatically, since the user
/// may have no other keyboard to try again.
pub fn flash(
    host: &mut dyn Host,
    firmware: &Firmware,
    report: &mut dyn FnMut(Event),
) -> Result<(), Error> {
    let mut attempts_left = ATTEMPTS;
    let mut keyboard = KeyboardState::Unchanged;
    loop {
        let mut error = match flash_once(host, firmware, report) {
            Ok(()) => return Ok(()),
            Err(error) => error,
        };
        // A retry that fails before writing leaves the keyboard in the previous attempt's state.
        if error.keyboard == KeyboardState::Unchanged {
            error.keyboard = keyboard;
        }
        keyboard = error.keyboard;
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
        if !wait_until_ready(host, firmware) {
            return Err(error);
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

/// Waits for a keyboard that `flash_once` can write to.
fn wait_until_ready(host: &mut dyn Host, firmware: &Firmware) -> bool {
    let deadline = host.now() + RETRY_TIMEOUT;
    while host.now() < deadline {
        // Also gives a disconnecting keyboard time to disappear.
        host.sleep(4 * POLL_INTERVAL);
        let is_ready = connected::find(host).is_ok_and(|keyboard| {
            check_match(firmware, &keyboard).is_ok() && !needs_bootloader_key(&keyboard)
        });
        if is_ready {
            return true;
        }
    }
    false
}

fn flash_once(
    host: &mut dyn Host,
    firmware: &Firmware,
    report: &mut dyn FnMut(Event),
) -> Result<(), Error> {
    let unchanged = |cause: Cause| cause.with(KeyboardState::Unchanged);
    let keyboard = connected::find(host).map_err(unchanged)?;
    check_match(firmware, &keyboard).map_err(unchanged)?;
    let id = firmware.usb_id();
    match firmware.image() {
        Image::Ch555(image) if keyboard.running == Running::WchBootloader => {
            wch::flash(host, image, id, report)
        }
        Image::Ch555(image) => evision::install(host, image, id, report),
        Image::Sh68f90a(image) => sinowealth::flash(host, image, id, report),
    }
}
