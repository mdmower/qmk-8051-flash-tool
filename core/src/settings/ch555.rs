// SPDX-License-Identifier: GPL-3.0-or-later

//! Flash reading for CH555 keyboards running QMK. Because the WCH bootloader cannot read flash on
//! all chips, QMK exposes raw HID requests for reading code and data flash directly.

use std::io;
use std::ops::Range;
use std::time::Duration;

use super::record::Record;
use super::store::{self, Slot};
use crate::error::{Cause, Error, KeyboardState};
use crate::host::{HidChannel, HidDevice, Host, UsbDevice, find_only};
use crate::image::ch555::{BACKUP_SIZE, CODE_SIZE};
use crate::keyboard::{KEYBOARDS, Mcu};
use crate::protocol::Event;

const REPORT_LEN: usize = 32;
/// Raw HID flash-read command. Request format: command byte, little-endian address, and byte count.
/// The reply echoes the request header followed by the requested bytes.
const READ: u8 = 0x82;
const REQUEST_LEN: usize = 4;
const CHUNK: usize = REPORT_LEN - REQUEST_LEN;
/// Byte 0 status returned when the firmware does not support a request. The remaining bytes are
/// either zeroed or echo the request (older `via` keymaps only overwrite the command byte on
/// unhandled requests).
const REFUSED: u8 = 0xFF;
const REPLY_TIMEOUT: Duration = Duration::from_secs(1);
/// Firmware saves settings up to 3 seconds after the last change.
const SAVE_DELAY: Duration = Duration::from_secs(3);
/// Number of extra reads of firmware-writable regions attempted after the first full read.
const REREADS: usize = 3;

/// Checks whether `device` answers flash-read requests, returning `Cause::OldFirmware` if not.
pub fn check_readable(host: &mut dyn Host, device: &UsbDevice) -> Result<(), Cause> {
    let mut hid = host.open_hid(device, HidChannel::Raw)?;
    probe(host, hid.as_mut())
}

/// Sends a test read request to check whether the firmware supports it; older builds either do not
/// reply or refuse the request.
fn probe(host: &mut dyn Host, hid: &mut dyn HidDevice) -> Result<(), Cause> {
    match read(host, hid, 0, 1)? {
        Reply::Data(_) => Ok(()),
        Reply::Refused | Reply::TimedOut => Err(Cause::OldFirmware),
    }
}

/// Reads the firmware region (including the settings store) and data flash. Because the firmware
/// may flush settings mid-read, the regions it writes to are reread until two consecutive reads
/// match.
pub fn back_up(host: &mut dyn Host, report: &mut dyn FnMut(Event)) -> Result<Vec<u8>, Error> {
    back_up_flash(host, report).map_err(|cause| cause.with(KeyboardState::Unchanged))
}

fn back_up_flash(host: &mut dyn Host, report: &mut dyn FnMut(Event)) -> Result<Vec<u8>, Cause> {
    let device = find_only(host, &qmk_ids())?;
    let mut hid = host.open_hid(&device, HidChannel::Raw)?;
    probe(host, hid.as_mut())?;
    let mut backup = read_range(host, hid.as_mut(), 0..BACKUP_SIZE, &mut |done, total| {
        report(Event::Reading { done, total });
    })?;
    let changing = written_by_firmware(&backup);
    for _ in 0..REREADS {
        let again = read_range(host, hid.as_mut(), changing.clone(), &mut |done, total| {
            report(Event::Reading { done, total });
        })?;
        if backup[changing.clone()] == again {
            return Ok(backup);
        }
        report(Event::Detail(
            "The keyboard saved its settings during the backup, so they are read again".to_owned(),
        ));
        backup[changing.clone()].copy_from_slice(&again);
        host.sleep(SAVE_DELAY);
    }
    Err(Cause::ReadsDiffer)
}

/// Returns the byte range spanning the firmware region's settings store and the data flash that
/// follows it.
fn written_by_firmware(backup: &[u8]) -> Range<usize> {
    let firmware = &backup[..CODE_SIZE];
    let store = Record::find(firmware)
        .and_then(|record| store::CH555.store(&record))
        .map(|slot_len| store::CH555.start(slot_len));
    store.unwrap_or(CODE_SIZE)..BACKUP_SIZE
}

/// Reads data flash from `device`, or returns `None` if the running firmware does not support flash
/// reads.
pub(crate) fn read_data_flash(
    host: &mut dyn Host,
    device: &UsbDevice,
) -> Result<Option<Vec<u8>>, Cause> {
    let mut hid = host.open_hid(device, HidChannel::Raw)?;
    match probe(host, hid.as_mut()) {
        Err(Cause::OldFirmware) => return Ok(None),
        result => result?,
    }
    let data_flash = read_range(host, hid.as_mut(), CODE_SIZE..BACKUP_SIZE, &mut |_, _| {})?;
    Ok(Some(data_flash))
}

fn qmk_ids() -> Vec<crate::host::UsbId> {
    KEYBOARDS
        .iter()
        .filter(|keyboard| keyboard.mcu == Mcu::Ch555)
        .map(|keyboard| keyboard.qmk_id)
        .collect()
}

fn read_range(
    host: &mut dyn Host,
    hid: &mut dyn HidDevice,
    range: Range<usize>,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<Vec<u8>, Cause> {
    let mut data = Vec::with_capacity(range.len());
    while data.len() < range.len() {
        let address = range.start + data.len();
        let len = CHUNK.min(range.len() - data.len());
        let reply = match read(host, hid, address, len)? {
            Reply::Data(reply) => reply,
            Reply::Refused => {
                let text = format!("refused to read {len} bytes at 0x{address:04X}");
                return Err(Cause::UnexpectedReply(text));
            }
            Reply::TimedOut => {
                let text = format!("no reply to a read of {len} bytes at 0x{address:04X}");
                return Err(io::Error::new(io::ErrorKind::TimedOut, text).into());
            }
        };
        data.extend_from_slice(&reply);
        progress(data.len(), range.len());
    }
    Ok(data)
}

enum Reply {
    Data(Vec<u8>),
    Refused,
    TimedOut,
}

/// Reads `len` bytes from `address`. Because every process holding the raw HID interface receives
/// all input reports, replies belonging to other requests (such as VIA traffic) are ignored.
fn read(
    host: &mut dyn Host,
    hid: &mut dyn HidDevice,
    address: usize,
    len: usize,
) -> Result<Reply, Cause> {
    let [address_low, address_high] = (address as u16).to_le_bytes();
    let request = [READ, address_low, address_high, len as u8];
    let mut report = [0; 1 + REPORT_LEN];
    report[1..=REQUEST_LEN].copy_from_slice(&request);
    hid.write(&report)?;
    let deadline = host.now() + REPLY_TIMEOUT;
    loop {
        let remaining = deadline.saturating_sub(host.now());
        if remaining.is_zero() {
            return Ok(Reply::TimedOut);
        }
        let reply = match hid.read(remaining) {
            Err(error) if error.kind() == io::ErrorKind::TimedOut => return Ok(Reply::TimedOut),
            reply => reply?,
        };
        // Skip the leading report ID byte.
        let Some(reply) = reply.get(1..).filter(|reply| reply.len() == REPORT_LEN) else {
            continue;
        };
        if reply[..REQUEST_LEN] == request {
            return Ok(Reply::Data(reply[REQUEST_LEN..REQUEST_LEN + len].to_vec()));
        }
        let (header, rest) = reply.split_at(REQUEST_LEN);
        let echoes = header[1..] == request[1..] || header[1..].iter().all(|&byte| byte == 0);
        if header[0] == REFUSED && echoes && rest.iter().all(|&byte| byte == 0) {
            return Ok(Reply::Refused);
        }
    }
}

/// Finds the settings slot that the firmware in `flash` (the full firmware region) would load,
/// moves it to the first slot of the store, and clears the second slot so the end of the firmware
/// region is empty. Leaves `flash` unchanged if it has no settings record for a store at the end of
/// the region, and returns whether a slot was moved.
pub(crate) fn move_to_first_slot(flash: &mut [u8]) -> bool {
    let format = store::CH555;
    let Some(slot_len) = Record::find(flash).and_then(|record| format.store(&record)) else {
        return false;
    };
    if flash.len() != CODE_SIZE {
        return false;
    }
    let first = format.start(slot_len);
    let moved = match format.newest(flash) {
        Ok(Some(Slot { address, len })) if address != first => {
            flash.copy_within(address..address + len, first);
            true
        }
        _ => false,
    };
    flash[first + slot_len..].fill(0);
    moved
}
