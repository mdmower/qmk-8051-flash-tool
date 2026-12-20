// SPDX-License-Identifier: GPL-3.0-or-later

//! Settings for CH555 keymaps that define `REDRAGON_STORE_COMMANDS` (such as the K580's `macro`
//! keymap). Because the WCH bootloader cannot read back flash contents, these are read over raw
//! HID while QMK is running.

use std::io;
use std::time::Duration;

use super::{SettingsError, store_sum};
use crate::error::{Cause, Error, KeyboardState};
use crate::host::{HidChannel, HidDevice, Host, UsbId, find_only};
use crate::image::ch555::{CODE_SIZE, Image, PAGE};
use crate::keyboard::{KEYBOARDS, Mcu};

const REPORT_LEN: usize = 32;
const STORE_INFO: u8 = 0x80;
const STORE_READ: u8 = 0x81;
const REFUSED: u8 = 0xFF;
const CHUNK: usize = REPORT_LEN - 4;
const REPLY_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    usb_id: UsbId,
    store_address: usize,
    /// The firmware ignores a store if its layout or size does not match.
    layout: u16,
    eeprom: Vec<u8>,
}

pub fn read(host: &mut dyn Host) -> Result<Settings, Error> {
    read_settings(host).map_err(|cause| cause.with(KeyboardState::Unchanged))
}

fn read_settings(host: &mut dyn Host) -> Result<Settings, Cause> {
    let ids: Vec<_> = KEYBOARDS
        .iter()
        .filter(|keyboard| keyboard.mcu == Mcu::Ch555)
        .map(|keyboard| keyboard.qmk_id)
        .collect();
    let device = find_only(host, &ids)?;
    let mut hid = host.open_hid(&device, HidChannel::Raw)?;
    let info = command(host, hid.as_mut(), &[STORE_INFO])?;
    if info[0] == REFUSED {
        return Err(Cause::NoStoreCommands);
    }
    let le16 = |at: usize| u16::from_le_bytes([info[at], info[at + 1]]);
    let size = usize::from(le16(2));
    let store_address = usize::from(le16(4));
    let is_store = info[1] == 1
        && size != 0
        && size.is_multiple_of(PAGE)
        && store_address.is_multiple_of(PAGE)
        && store_address + 2 * (size + PAGE) == CODE_SIZE;
    if !is_store {
        return Err(Cause::UnexpectedReply(format!(
            "store of {size} bytes at 0x{store_address:04X}"
        )));
    }
    let eeprom = read_eeprom(host, hid.as_mut(), size)?;
    if read_eeprom(host, hid.as_mut(), size)? != eeprom {
        return Err(Cause::ReadsDiffer);
    }
    Ok(Settings {
        usb_id: device.id,
        store_address,
        layout: le16(6),
        eeprom,
    })
}

fn read_eeprom(
    host: &mut dyn Host,
    hid: &mut dyn HidDevice,
    size: usize,
) -> Result<Vec<u8>, Cause> {
    let mut eeprom = Vec::with_capacity(size);
    while eeprom.len() < size {
        let len = CHUNK.min(size - eeprom.len());
        let [offset_low, offset_high] = (eeprom.len() as u16).to_le_bytes();
        let request = [STORE_READ, offset_low, offset_high, len as u8];
        let reply = command(host, hid, &request)?;
        if reply[0] == REFUSED {
            return Err(Cause::UnexpectedReply(format!(
                "read of {len} bytes at {} refused",
                eeprom.len()
            )));
        }
        eeprom.extend_from_slice(&reply[4..4 + len]);
    }
    Ok(eeprom)
}

/// Sends a command and returns the reply with the report ID stripped, ignoring input reports
/// for other commands.
fn command(host: &mut dyn Host, hid: &mut dyn HidDevice, request: &[u8]) -> Result<Vec<u8>, Cause> {
    let mut report = [0; 1 + REPORT_LEN];
    report[1..=request.len()].copy_from_slice(request);
    hid.write(&report)?;
    let echo = if request[0] == STORE_READ { 4 } else { 1 };
    let deadline = host.now() + REPLY_TIMEOUT;
    loop {
        let remaining = deadline.saturating_sub(host.now());
        if remaining.is_zero() {
            return Err(Cause::NoStoreCommands);
        }
        let mut reply = match hid.read(remaining) {
            Err(error) if error.kind() == io::ErrorKind::TimedOut => {
                return Err(Cause::NoStoreCommands);
            }
            reply => reply?,
        };
        if reply.len() != 1 + REPORT_LEN {
            continue;
        }
        reply.remove(0);
        if reply[0] == REFUSED || reply[..echo] == request[..echo] {
            return Ok(reply);
        }
    }
}

/// Returns the image with the settings written into the store's first slot.
pub fn merge(image: &Image, settings: &Settings) -> Result<Image, SettingsError> {
    if image.usb_ids().first() != Some(&settings.usb_id) {
        return Err(SettingsError::OtherKeyboard);
    }
    let mut data = image.data().to_vec();
    if data.len() > settings.store_address {
        return Err(SettingsError::Overlap);
    }
    data.resize(settings.store_address, 0);
    data.extend_from_slice(&settings.eeprom);
    data.extend(slot_header(&settings.eeprom, settings.layout));
    Image::parse(&data).map_err(SettingsError::Backup)
}

fn slot_header(eeprom: &[u8], layout: u16) -> [u8; PAGE] {
    const SEQUENCE: u16 = 1;
    let mut header = [0; PAGE];
    header[..2].copy_from_slice(b"QE");
    header[2..4].copy_from_slice(&SEQUENCE.to_le_bytes());
    header[4..6].copy_from_slice(&store_sum(eeprom).to_le_bytes());
    header[7..9].copy_from_slice(&layout.to_le_bytes());
    header[9] = (eeprom.len() / PAGE) as u8;
    let sum = header.iter().fold(0u8, |sum, &byte| sum.wrapping_add(byte));
    header[6] = 0xFF - sum;
    header[PAGE - 1] = 0xA5;
    header
}
