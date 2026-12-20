// SPDX-License-Identifier: GPL-3.0-or-later

//! User-facing errors and suggested next steps.

use std::fmt;
use std::io;
use std::path::Path;

use flash_core::firmware::FirmwareError;
use flash_core::settings::SettingsError;
use flash_core::{Cause, Error, KeyboardState};

const UDEV_HELP: &str = "Install the udev rules so you can access the keyboard: \
    https://github.com/mdmower/qmk-8051#prerequisites";
const WINUSB_HELP: &str = "Install the driver with Zadig: \
    https://github.com/mdmower/qmk-8051/blob/mcs51/docs/wch_isp_bootloader.md";

#[derive(Debug)]
pub struct Failure {
    pub message: String,
    pub help: Vec<String>,
}

impl Failure {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            help: Vec::new(),
        }
    }

    pub fn file(path: &Path, error: &dyn fmt::Display) -> Self {
        Self::new(format!("{}: {error}", path.display()))
    }

    /// Describes a failure to copy settings into the firmware. `option` is the command-line
    /// option that requested it.
    pub fn settings(path: &Path, error: &SettingsError, option: &str) -> Self {
        let failure = Self::file(path, error);
        match error {
            SettingsError::Incompatible => failure.with_help(format!(
                "Nothing was written to the keyboard. To flash anyway without these settings, run \
                 the command again without {option}."
            )),
            _ => failure,
        }
    }

    fn with_help(mut self, help: impl Into<String>) -> Self {
        self.help.push(help.into());
        self
    }

    /// Describes a failed flash. `retry` is the command to try again.
    pub fn flash(error: &Error, retry: &str) -> Self {
        let failure = Self::from(&error.cause);
        match error.keyboard {
            KeyboardState::Unchanged => failure.with_help(
                "Nothing was written. If the keyboard isn't working, unplug it and plug it back in.",
            ),
            KeyboardState::NeedsFlash => failure.with_help(format!(
                "The keyboard won't work until it's flashed. To try again, run:\n  {retry}"
            )),
            KeyboardState::FirstPageIncomplete => failure.with_help(format!(
                "Don't unplug the keyboard, or it might not start again. To try again, run:\n  {retry}"
            )),
            KeyboardState::Written => failure.with_help(
                "The firmware was written, but the keyboard didn't restart. Unplug it and plug it \
                 back in.",
            ),
        }
    }
}

impl From<&Cause> for Failure {
    fn from(cause: &Cause) -> Self {
        let failure = Self::new(cause.to_string());
        match cause {
            Cause::NoKeyboard => {
                failure.with_help("If the keyboard has a wireless mode switch, set it to OFF.")
            }
            Cause::InBootloader => {
                failure.with_help("Unplug the keyboard, plug it back in, and try again.")
            }
            Cause::Usb(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                failure.with_help(UDEV_HELP)
            }
            Cause::Usb(error) if cfg!(windows) && error.kind() == io::ErrorKind::Unsupported => {
                failure.with_help(WINUSB_HELP)
            }
            _ => failure,
        }
    }
}

impl From<Cause> for Failure {
    fn from(cause: Cause) -> Self {
        Self::from(&cause)
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self::from(&error.cause)
    }
}

impl From<FirmwareError> for Failure {
    fn from(error: FirmwareError) -> Self {
        Self::new(error.to_string())
    }
}

impl From<SettingsError> for Failure {
    fn from(error: SettingsError) -> Self {
        Self::new(error.to_string())
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Error: {}", self.message)?;
        for help in &self.help {
            write!(f, "\n{help}")?;
        }
        Ok(())
    }
}
