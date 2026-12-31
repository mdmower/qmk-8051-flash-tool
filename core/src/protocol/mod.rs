// SPDX-License-Identifier: GPL-3.0-or-later

//! Protocols for reading and writing flash on each keyboard type. These match the scripts in
//! `qmk-8051`'s `util` directory, so keep fixes in sync between the two.

pub mod evision;
pub mod sinowealth;
pub mod stock;
pub mod wch;

use std::time::Duration;

use crate::error::Cause;
use crate::host::UsbDevice;

/// Identifies the keyboard being flashed. Because bootloaders and stock firmware don't uniquely
/// identify a keyboard, flashing is locked to one USB port. Once a WCH bootloader reports its chip
/// UID, that UID is used instead: a WCH bootloader is accepted on any port, and the WCH protocol
/// verifies its UID before writing.
#[derive(Clone, Debug, Default)]
pub struct Target {
    /// Starts as `None` when the caller doesn't restrict the port, and is filled in once a protocol
    /// finds the keyboard.
    port: Option<String>,
    uid: Option<[u8; 8]>,
}

impl Target {
    pub(crate) fn at_port(port: &str) -> Self {
        Self {
            port: Some(port.to_owned()),
            uid: None,
        }
    }

    /// Returns `Err(Cause::OtherPort)` if the target is locked to another port, unless `device` is
    /// a WCH bootloader and the UID is already known.
    pub(crate) fn check(&self, device: &UsbDevice) -> Result<(), Cause> {
        match &self.port {
            // Any port is fine here; the WCH protocol verifies the UID before writing.
            _ if self.uid.is_some() && device.id == wch::BOOTLOADER_ID => Ok(()),
            Some(port) if *port != device.port => Err(Cause::OtherPort),
            _ => Ok(()),
        }
    }

    /// Calls `check`, then locks the target to `device.port` if no port is set yet.
    pub(crate) fn accept(&mut self, device: &UsbDevice) -> Result<(), Cause> {
        self.check(device)?;
        self.port.get_or_insert_with(|| device.port.clone());
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    StartingBootloader,
    Reading {
        done: usize,
        total: usize,
    },
    Erasing,
    Writing {
        done: usize,
        total: usize,
    },
    Verifying {
        done: usize,
        total: usize,
    },
    /// The user needs to unplug the keyboard and plug it back in.
    Replug,
    /// The keyboard is restarting into its firmware.
    StartingFirmware,
    /// The keyboard is restarting to verify the image and start the firmware.
    Checking,
    /// The firmware entered the bootloader again, likely because a key is held down. The keyboard
    /// will reset again shortly.
    ReleaseKeys,
    /// An attempt failed; another will start once the keyboard is ready.
    Retrying {
        error: String,
        attempts_left: usize,
    },
    Detail(String),
}

impl Event {
    /// Returns the step name and optional progress for this event, or `None` for non-step events.
    pub fn step(&self) -> Option<(&'static str, Option<(usize, usize)>)> {
        match *self {
            Self::StartingBootloader => Some(("Starting the bootloader", None)),
            Self::Reading { done, total } => Some(("Reading", Some((done, total)))),
            Self::Erasing => Some(("Erasing", None)),
            Self::Writing { done, total } => Some(("Writing", Some((done, total)))),
            Self::Verifying { done, total } => Some(("Verifying", Some((done, total)))),
            Self::StartingFirmware => Some(("Starting the firmware", None)),
            Self::Checking => Some(("Checking and starting the firmware", None)),
            Self::Replug | Self::ReleaseKeys | Self::Retrying { .. } | Self::Detail(_) => None,
        }
    }
}

/// How long to wait for a keyboard to appear on USB after restarting.
pub const FIRMWARE_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) fn hex(bytes: &[u8]) -> String {
    let bytes: Vec<_> = bytes.iter().map(|byte| format!("{byte:02X}")).collect();
    bytes.join(" ")
}
