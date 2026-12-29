// SPDX-License-Identifier: GPL-3.0-or-later

//! Settings for CH555 keymaps that define `REDRAGON_STORE_COMMANDS` (such as the K580's `macro`
//! keymap). Because the WCH bootloader cannot read back flash contents, these are read over raw
//! HID while QMK is running.

use std::io;
use std::time::Duration;

use super::record::Record;
use super::{SLOT_LAYOUT, SLOT_MAGIC, SettingsError, store_sum};
use crate::error::{Cause, Error, KeyboardState};
use crate::host::{HidChannel, HidDevice, Host, UsbDevice, UsbId, find_only};
use crate::image::ch555::{CODE_SIZE, Image, PAGE};
use crate::keyboard::{KEYBOARDS, Mcu};

const REPORT_LEN: usize = 32;
const STORE_INFO: u8 = 0x80;
const STORE_READ: u8 = 0x81;
const REFUSED: u8 = 0xFF;
const CHUNK: usize = REPORT_LEN - 4;
const REPLY_TIMEOUT: Duration = Duration::from_secs(1);

/// Byte offsets within a slot header. The firmware writes the header last, so an interrupted header
/// write is missing its final byte.
const SLOT_SEQUENCE: usize = 2;
const SLOT_SUM: usize = 4;
const SLOT_CHECK: usize = 6;
const SLOT_DATA_PAGES: usize = 9;
const SLOT_VALID: u8 = 0xA5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    usb_id: UsbId,
    store_address: usize,
    /// The firmware ignores a store if its layout or size does not match.
    layout: u16,
    eeprom: Vec<u8>,
}

const FILE_MAGIC: &[u8; 4] = b"RDEE";
const FILE_FORMAT: u8 = 1;
const FILE_HEADER_LEN: usize = 16;

impl Settings {
    /// Encodes the settings in the format used by `ch555_store.py` in `qmk-8051`: magic,
    /// format, an unused byte, five 16-bit values, and the EEPROM contents.
    pub fn to_file(&self) -> Vec<u8> {
        let mut file = FILE_MAGIC.to_vec();
        file.extend([FILE_FORMAT, 0]);
        for value in [
            self.usb_id.vendor,
            self.usb_id.product,
            self.eeprom.len() as u16,
            self.store_address as u16,
            self.layout,
        ] {
            file.extend(value.to_le_bytes());
        }
        file.extend(&self.eeprom);
        file
    }

    pub fn from_file(file: &[u8]) -> Result<Self, SettingsError> {
        let (header, eeprom) = file
            .split_at_checked(FILE_HEADER_LEN)
            .ok_or(SettingsError::NotSettings)?;
        let le16 = |at: usize| u16::from_le_bytes([header[at], header[at + 1]]);
        let size = usize::from(le16(10));
        let store_address = usize::from(le16(12));
        let is_valid = header.starts_with(FILE_MAGIC)
            && header[4] == FILE_FORMAT
            && size == eeprom.len()
            && is_store(size, store_address);
        if !is_valid {
            return Err(SettingsError::NotSettings);
        }
        Ok(Self {
            usb_id: UsbId::new(le16(6), le16(8)),
            store_address,
            layout: le16(14),
            eeprom: eeprom.to_vec(),
        })
    }
}

/// Returns whether the keymap on `device` supports the commands to read its settings.
pub fn can_read(host: &mut dyn Host, device: &UsbDevice) -> bool {
    host.open_hid(device, HidChannel::Raw)
        .map_err(Cause::Usb)
        .and_then(|mut hid| store_info(host, hid.as_mut()))
        .is_ok()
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
    let store = store_info(host, hid.as_mut())?;
    let eeprom = read_eeprom(host, hid.as_mut(), store.size)?;
    if read_eeprom(host, hid.as_mut(), store.size)? != eeprom {
        return Err(Cause::ReadsDiffer);
    }
    Ok(Settings {
        usb_id: device.id,
        store_address: store.address,
        layout: store.layout,
        eeprom,
    })
}

struct StoreInfo {
    size: usize,
    address: usize,
    layout: u16,
}

fn store_info(host: &mut dyn Host, hid: &mut dyn HidDevice) -> Result<StoreInfo, Cause> {
    let info = command(host, hid, &[STORE_INFO])?;
    if info[0] == REFUSED {
        return Err(Cause::NoStoreCommands);
    }
    let le16 = |at: usize| u16::from_le_bytes([info[at], info[at + 1]]);
    let size = usize::from(le16(2));
    let address = usize::from(le16(4));
    if info[1] != 1 || !is_store(size, address) {
        return Err(Cause::UnexpectedReply(format!(
            "settings store of {size} bytes at 0x{address:04X}"
        )));
    }
    Ok(StoreInfo {
        size,
        address,
        layout: le16(6),
    })
}

/// The store holds two slots, each with a header page, and ends at the top of the firmware region.
fn is_store(size: usize, address: usize) -> bool {
    size != 0
        && size.is_multiple_of(PAGE)
        && address.is_multiple_of(PAGE)
        && address + 2 * (size + PAGE) == CODE_SIZE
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
                "refused to read {len} bytes at {}",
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
    header[..2].copy_from_slice(SLOT_MAGIC);
    header[SLOT_SEQUENCE..SLOT_SEQUENCE + 2].copy_from_slice(&SEQUENCE.to_le_bytes());
    header[SLOT_SUM..SLOT_SUM + 2].copy_from_slice(&store_sum(eeprom).to_le_bytes());
    header[SLOT_LAYOUT..SLOT_LAYOUT + 2].copy_from_slice(&layout.to_le_bytes());
    header[SLOT_DATA_PAGES] = (eeprom.len() / PAGE) as u8;
    header[SLOT_CHECK] = header_check(&header);
    header[PAGE - 1] = SLOT_VALID;
    header
}

/// 0xFF minus the sum of all header bytes except the check byte and the last byte.
fn header_check(header: &[u8]) -> u8 {
    let sum = header[..PAGE - 1]
        .iter()
        .enumerate()
        .filter(|&(index, _)| index != SLOT_CHECK)
        .fold(0u8, |sum, (_, &byte)| sum.wrapping_add(byte));
    0xFF - sum
}

/// Finds the settings slot that the firmware in `flash` (the full firmware region) would load,
/// moves it to the first slot of the store, and clears the second slot so the end of the firmware
/// region is empty. Returns `false` if `flash` has no settings record for a store at the end of the
/// region.
pub(crate) fn move_to_first_slot(flash: &mut [u8]) -> bool {
    let Some(record) = Record::find(flash) else {
        return false;
    };
    if flash.len() != CODE_SIZE || !is_store(record.size, record.store_address) {
        return false;
    }
    let slot_len = record.size + PAGE;
    let first = record.store_address;
    let second = first + slot_len;
    let sequence = |start: usize| slot_sequence(&flash[start..start + slot_len], record.layout);
    // The firmware compares sequence numbers modulo 2^16.
    let second_is_newest = match (sequence(first), sequence(second)) {
        (_, None) => false,
        (None, Some(_)) => true,
        (Some(first), Some(second)) => first.wrapping_sub(second) as i16 <= 0,
    };
    if second_is_newest {
        flash.copy_within(second..second + slot_len, first);
    }
    flash[second..second + slot_len].fill(0);
    true
}

/// Returns the sequence number of a slot (data pages followed by the header page) if the firmware
/// would accept it.
fn slot_sequence(slot: &[u8], layout: u16) -> Option<u16> {
    let (data, header) = slot.split_at(slot.len() - PAGE);
    let le16 = |at: usize| u16::from_le_bytes([header[at], header[at + 1]]);
    let is_valid = header.starts_with(SLOT_MAGIC)
        && header[PAGE - 1] == SLOT_VALID
        && header[SLOT_CHECK] == header_check(header)
        && le16(SLOT_LAYOUT) == layout
        && usize::from(header[SLOT_DATA_PAGES]) == data.len() / PAGE
        && le16(SLOT_SUM) == store_sum(data);
    is_valid.then(|| le16(SLOT_SEQUENCE))
}
