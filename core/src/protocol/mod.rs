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
    /// An attempt failed; another will start once the keyboard is ready.
    Retrying {
        error: String,
        attempts_left: usize,
    },
    Detail(String),
}

/// How long to wait for a keyboard to appear on USB after restarting.
pub const FIRMWARE_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) fn hex(bytes: &[u8]) -> String {
    let bytes: Vec<_> = bytes.iter().map(|byte| format!("{byte:02X}")).collect();
    bytes.join(" ")
}
