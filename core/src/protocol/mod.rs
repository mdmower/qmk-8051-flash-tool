// SPDX-License-Identifier: GPL-3.0-or-later

//! Protocols for reading and writing flash on each keyboard type. These match the scripts in
//! `qmk-8051`'s `util` directory, so keep fixes in sync between the two.

pub mod evision;
pub mod sinowealth;
pub mod stock;
pub mod wch;

use std::time::Duration;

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
