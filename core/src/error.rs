// SPDX-License-Identifier: GPL-3.0-or-later

use std::fmt;
use std::io;

use crate::host::{UsbDevice, UsbId};

#[derive(Debug)]
pub enum Cause {
    NoKeyboard,
    NotFound(Vec<UsbId>),
    SeveralFound(Vec<UsbDevice>),
    DidNotAppear(UsbId),
    NotReplugged,
    OtherKeyboard,
    InBootloader,
    /// Flash cannot be read from CH555 keyboards once QMK replaces the stock firmware.
    CannotReadFlash,
    WrongFirmware,
    ReadsDiffer,
    NoQmkSettings,
    NoStoreCommands,
    UnexpectedReply(String),
    Mismatch {
        address: usize,
    },
    Usb(io::Error),
}

impl Cause {
    pub(crate) fn with(self, keyboard: KeyboardState) -> Error {
        Error {
            cause: self,
            keyboard,
        }
    }
}

impl From<io::Error> for Cause {
    fn from(error: io::Error) -> Self {
        Self::Usb(error)
    }
}

impl fmt::Display for Cause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoKeyboard => write!(f, "No supported keyboard found"),
            Self::NotFound(ids) => {
                let ids: Vec<_> = ids.iter().map(UsbId::to_string).collect();
                write!(f, "No keyboard found ({})", ids.join(", "))
            }
            Self::SeveralFound(devices) => {
                let devices: Vec<_> = devices
                    .iter()
                    .map(|device| format!("{} at {}", device.id, device.port))
                    .collect();
                write!(
                    f,
                    "Multiple keyboards found ({}). Unplug all but the one you want to use.",
                    devices.join(", ")
                )
            }
            Self::DidNotAppear(id) => write!(f, "{id} did not appear"),
            Self::NotReplugged => write!(f, "The keyboard was not unplugged and plugged back in"),
            Self::OtherKeyboard => write!(f, "A different keyboard was plugged in"),
            Self::InBootloader => write!(f, "The keyboard is already in bootloader mode"),
            Self::CannotReadFlash => write!(
                f,
                "This keyboard can only be backed up while running stock firmware"
            ),
            Self::WrongFirmware => write!(f, "This firmware is for a different keyboard"),
            Self::ReadsDiffer => write!(f, "Reading the flash twice returned different data"),
            Self::NoQmkSettings => write!(
                f,
                "The keyboard is running stock firmware, so it has no QMK settings to keep"
            ),
            Self::NoStoreCommands => write!(f, "This firmware cannot back up its settings"),
            Self::UnexpectedReply(reply) => write!(f, "Unexpected reply: {reply}"),
            Self::Mismatch { address } => {
                write!(f, "The flash does not match the image at 0x{address:04X}")
            }
            Self::Usb(error) => write!(f, "USB error: {error}"),
        }
    }
}

/// Keyboard state after a failed operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyboardState {
    /// Nothing was written. After a replug, the keyboard starts as it did before.
    Unchanged,
    /// Flash does not contain a complete firmware image. The keyboard stays in the bootloader (or
    /// enters it after a replug) until a flash completes.
    NeedsFlash,
    /// The first page of a CH555 keyboard is being written. Unplugging now can leave the keyboard
    /// unable to boot either the firmware or the bootloader, so the flash must be retried without
    /// replugging.
    FirstPageIncomplete,
    /// The firmware is complete, but the keyboard did not start it before the timeout. A replug
    /// will start it.
    Written,
}

#[derive(Debug)]
pub struct Error {
    pub cause: Cause,
    pub keyboard: KeyboardState,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.cause.fmt(f)
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.cause {
            Cause::Usb(error) => Some(error),
            _ => None,
        }
    }
}
