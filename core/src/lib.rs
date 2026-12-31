// SPDX-License-Identifier: GPL-3.0-or-later

//! OS- and UI-independent core of QMK-8051 Flash Tool: the keyboard table, image validation,
//! bootloader protocols, and copying saved settings into a new image. All USB access and timing
//! go through the `Host` trait, allowing tests to run the protocols against simulated
//! keyboards.

pub mod connected;
pub mod error;
pub mod files;
pub mod firmware;
pub mod host;
pub mod image;
pub mod keyboard;
pub mod operation;
pub mod protocol;
pub mod recording;
pub mod release;
pub mod settings;
pub mod shell;

pub use connected::{Connected, Running};
pub use error::{Cause, DriverProblem, Error, KeyboardState, MissingDll};
pub use firmware::Firmware;
pub use host::{BulkDevice, HidChannel, HidDevice, Host, UsbDevice, UsbId};
pub use keyboard::{KEYBOARDS, Keyboard, Mcu};
pub use protocol::Event;
pub use release::{FirmwareFile, Release};
