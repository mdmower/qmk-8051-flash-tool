// SPDX-License-Identifier: GPL-3.0-or-later

//! Reads flash from a CH555 keyboard running stock firmware using its lighting-data read
//! command. That command is read-only and can read any address in flash.

use std::io;
use std::time::Duration;

use super::Event;
use crate::error::{Cause, Error, KeyboardState};
use crate::host::{HidChannel, HidDevice, Host, find_only};
use crate::image::ch555::FLASH_SIZE;
use crate::keyboard::CH555_STOCK_ID;

const REPORT_ID: u8 = 0x04;
const REPORT_LEN: usize = 64;
const READ: u8 = 0x10;
/// Base address the firmware adds to the request offset.
const READ_BASE: u16 = 0xA700;
const CHUNK: usize = 0x30;
const ATTEMPTS: usize = 3;
const REPLY_TIMEOUT: Duration = Duration::from_secs(1);

/// Reads and returns the full 64 KB flash, including the Evision bootloader. Because replies
/// have no checksum, this reads the flash twice and verifies that both copies match.
pub fn back_up(host: &mut dyn Host, report: &mut dyn FnMut(Event)) -> Result<Vec<u8>, Error> {
    read_twice(host, report).map_err(|cause| cause.with(KeyboardState::Unchanged))
}

fn read_twice(host: &mut dyn Host, report: &mut dyn FnMut(Event)) -> Result<Vec<u8>, Cause> {
    let device = find_only(host, &[CH555_STOCK_ID])?;
    let mut hid = host.open_hid(&device, HidChannel::Evision)?;
    let mut read = |done| read_flash(hid.as_mut(), done, report);
    let first = read(0)?;
    let second = read(FLASH_SIZE)?;
    if first != second {
        return Err(Cause::ReadsDiffer);
    }
    Ok(first)
}

fn read_flash(
    hid: &mut dyn HidDevice,
    done: usize,
    report: &mut dyn FnMut(Event),
) -> Result<Vec<u8>, Cause> {
    let mut flash = Vec::with_capacity(FLASH_SIZE);
    while flash.len() < FLASH_SIZE {
        let len = CHUNK.min(FLASH_SIZE - flash.len());
        flash.extend(read_chunk(hid, flash.len() as u16, len)?);
        report(Event::Reading {
            done: done + flash.len(),
            total: 2 * FLASH_SIZE,
        });
    }
    Ok(flash)
}

fn read_chunk(hid: &mut dyn HidDevice, address: u16, len: usize) -> Result<Vec<u8>, Cause> {
    let request = read_request(address, len);
    for _ in 0..ATTEMPTS {
        hid.write(&request)?;
        let reply = match hid.read(REPLY_TIMEOUT) {
            Err(error) if error.kind() == io::ErrorKind::TimedOut => continue,
            reply => reply?,
        };
        // Replies echo the request's command, length, and offset.
        if reply.len() == REPORT_LEN && reply[3..7] == request[3..7] {
            return Ok(reply[8..8 + len].to_vec());
        }
    }
    Err(Cause::UnexpectedReply(format!(
        "no data from 0x{address:04X}"
    )))
}

fn read_request(address: u16, len: usize) -> [u8; REPORT_LEN] {
    let [offset_low, offset_high] = address.wrapping_sub(READ_BASE).to_le_bytes();
    let mut request = [0; REPORT_LEN];
    request[0] = REPORT_ID;
    request[3..7].copy_from_slice(&[READ, len as u8, offset_low, offset_high]);
    let sum: u16 = request[3..].iter().copied().map(u16::from).sum();
    request[1..3].copy_from_slice(&sum.to_le_bytes());
    request
}
