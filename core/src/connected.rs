// SPDX-License-Identifier: GPL-3.0-or-later

//! Supported keyboards connected to the computer and what each is running.

use std::fmt;

use crate::error::Cause;
use crate::host::{Host, UsbDevice, UsbId};
use crate::keyboard::{KEYBOARDS, Keyboard, Mcu};
use crate::protocol::{evision, sinowealth, wch};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Running {
    Stock,
    Qmk,
    /// Only CH555 keyboards have this bootloader, and only until QMK replaces it.
    EvisionBootloader,
    WchBootloader,
    SinowealthBootloader,
}

impl Running {
    pub fn is_bootloader(self) -> bool {
        !matches!(self, Self::Stock | Self::Qmk)
    }
}

impl fmt::Display for Running {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Stock => "stock firmware",
            Self::Qmk => "QMK",
            Self::EvisionBootloader => "Evision bootloader",
            Self::WchBootloader => "WCH bootloader",
            Self::SinowealthBootloader => "Sinowealth bootloader",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Connected {
    pub device: UsbDevice,
    pub running: Running,
    pub mcu: Mcu,
    /// Possible keyboards. Only QMK identifies the exact model.
    pub keyboards: Vec<&'static Keyboard>,
}

impl Connected {
    /// Returns `None` if the device is not a supported keyboard.
    pub fn identify(device: UsbDevice) -> Option<Self> {
        let (running, mcu) = identify(device.id)?;
        let keyboards = KEYBOARDS
            .iter()
            .filter(|keyboard| match running {
                Running::Stock => keyboard.stock_id == device.id,
                Running::Qmk => keyboard.qmk_id == device.id,
                _ => keyboard.mcu == mcu,
            })
            .collect();
        Some(Self {
            device,
            running,
            mcu,
            keyboards,
        })
    }

    /// Returns the keyboard model if the firmware identifies it. Only QMK does; every stock
    /// firmware and bootloader USB ID is shared with other keyboards, including unsupported ones.
    pub fn model(&self) -> Option<&'static Keyboard> {
        match (self.running, self.keyboards.as_slice()) {
            (Running::Qmk, [model]) => Some(model),
            _ => None,
        }
    }
}

fn identify(id: UsbId) -> Option<(Running, Mcu)> {
    match id {
        evision::BOOTLOADER_ID => return Some((Running::EvisionBootloader, Mcu::Ch555)),
        wch::BOOTLOADER_ID => return Some((Running::WchBootloader, Mcu::Ch555)),
        sinowealth::BOOTLOADER_ID => return Some((Running::SinowealthBootloader, Mcu::Sh68f90a)),
        _ => {}
    }
    KEYBOARDS.iter().find_map(|keyboard| {
        if keyboard.stock_id == id {
            Some((Running::Stock, keyboard.mcu))
        } else if keyboard.qmk_id == id {
            Some((Running::Qmk, keyboard.mcu))
        } else {
            None
        }
    })
}

pub fn list(host: &mut dyn Host) -> Vec<Connected> {
    let devices = host.devices().into_iter();
    devices.filter_map(Connected::identify).collect()
}

/// Returns the only connected keyboard. Fails if more than one is connected, since
/// bootloaders and stock firmware do not identify the keyboard.
pub fn find(host: &mut dyn Host) -> Result<Connected, Cause> {
    let mut found = list(host);
    match found.len() {
        0 => Err(Cause::NoKeyboard),
        1 => Ok(found.remove(0)),
        _ => Err(Cause::SeveralFound(
            found.into_iter().map(|keyboard| keyboard.device).collect(),
        )),
    }
}
