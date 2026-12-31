// SPDX-License-Identifier: GPL-3.0-or-later

//! Backs up and flashes SH68F90A keyboards through the Sinowealth bootloader, which lives at
//! 0xF000 and cannot overwrite itself.

use std::time::Duration;

use super::{Event, FIRMWARE_TIMEOUT, Target, hex};
use crate::error::{Cause, Error, KeyboardState};
use crate::host::{HidChannel, HidDevice, Host, UsbDevice, UsbId, find_only, wait_at_port};
use crate::image::sh68f90a::{BOOTLOADER_PROLOGUE, FIRMWARE_SIZE, FLASH_SIZE, Image, MARKER};
use crate::keyboard::{Mcu, firmware_ids};

pub const BOOTLOADER_ID: UsbId = UsbId::new(0x0603, 0x1020);

const COMMAND_REPORT: u8 = 5;
const PAGE_REPORT: u8 = 6;
const PAGE: usize = 2048;
const PAGE_REPORT_LEN: usize = 2 + PAGE;
const PAGE_READ: u8 = 0x72;
const PAGE_WRITE: u8 = 0x77;

/// Sent to the firmware; all other commands target the bootloader.
const START_BOOTLOADER: u8 = 0x75;
const ENABLE_FIRMWARE: u8 = 0x55;
const SET_READ_ADDRESS: u8 = 0x52;
const SET_WRITE_ADDRESS: u8 = 0x57;
const ERASE: u8 = 0x45;
const REBOOT: u8 = 0x5A;

/// Portion of the bootloader's HID report descriptor that declares the page report.
const PAGE_REPORT_DESCRIPTOR: [u8; 25] = [
    0x06, 0x00, 0xFF, 0x09, 0x01, 0xA1, 0x01, 0x85, 0x06, 0x15, 0x00, 0x25, 0xFF, 0x19, 0x01, 0x29,
    0x02, 0x75, 0x08, 0x96, 0x01, 0x08, 0xB1, 0x02, 0xC0,
];

const BOOTLOADER_TIMEOUT: Duration = Duration::from_secs(10);
const ERASE_TIME: Duration = Duration::from_secs(2);

pub struct Backup {
    pub flash: Vec<u8>,
    /// Whether the keyboard rebooted back into its firmware after the backup; if false, it needs a
    /// replug.
    pub restarted: bool,
}

/// Reads the full 64 KB flash twice. The bootloader only allows reads after a command that
/// marks the firmware as complete, which would accidentally enable a partial image left by a
/// failed flash. To avoid that, this refuses a keyboard that is already in the bootloader.
pub fn back_up(host: &mut dyn Host, report: &mut dyn FnMut(Event)) -> Result<Backup, Error> {
    let unchanged = |cause: Cause| cause.with(KeyboardState::Unchanged);
    let firmware = find(host).map_err(unchanged)?;
    if firmware.id == BOOTLOADER_ID {
        return Err(unchanged(Cause::InBootloader));
    }
    let flash = read_flash(host, &firmware, report).map_err(unchanged)?;
    report(Event::StartingFirmware);
    let restarted = wait_at_port(host, &firmware.port, firmware.id, FIRMWARE_TIMEOUT).is_ok();
    Ok(Backup { flash, restarted })
}

fn read_flash(
    host: &mut dyn Host,
    firmware: &UsbDevice,
    report: &mut dyn FnMut(Event),
) -> Result<Vec<u8>, Cause> {
    let device = start_bootloader(host, firmware, report)?;
    let mut session = Session::open(host, &device)?;
    let reads = read_twice(&mut session, report);
    // Always reboot before propagating a read error; the firmware was not modified, so it will
    // start normally.
    session.reboot();
    let (first, second) = reads?;
    if first != second {
        return Err(Cause::ReadsDiffer);
    }
    let bootloader = &first[FIRMWARE_SIZE..];
    if !bootloader.starts_with(&BOOTLOADER_PROLOGUE)
        || crate::image::find(bootloader, &PAGE_REPORT_DESCRIPTOR).is_none()
    {
        return Err(not_the_bootloader(bootloader));
    }
    Ok(first)
}

fn read_twice(
    session: &mut Session,
    report: &mut dyn FnMut(Event),
) -> Result<(Vec<u8>, Vec<u8>), Cause> {
    session.command(ENABLE_FIRMWARE, 0)?;
    let mut read = |start| {
        session.read(0, FLASH_SIZE, &mut |done| {
            report(Event::Reading {
                done: start + done,
                total: 2 * FLASH_SIZE,
            });
        })
    };
    Ok((read(0)?, read(FLASH_SIZE)?))
}

/// Writes an image, reads it back to verify, and waits for `firmware_id` to appear. The
/// firmware is only enabled if verification passes; after the erase, the keyboard stays in the
/// bootloader until then, so a failed flash can be retried.
pub fn flash(
    host: &mut dyn Host,
    image: &Image,
    firmware_id: UsbId,
    target: &mut Target,
    report: &mut dyn FnMut(Event),
) -> Result<(), Error> {
    let mut keyboard = KeyboardState::Unchanged;
    write_image(host, image, target, report, &mut keyboard)
        .and_then(|port| {
            report(Event::StartingFirmware);
            wait_at_port(host, &port, firmware_id, FIRMWARE_TIMEOUT)
        })
        .map(|_| ())
        .map_err(|cause| cause.with(keyboard))
}

/// Returns the port the keyboard is connected to, and updates `keyboard` to reflect the state
/// it would be left in on error.
fn write_image(
    host: &mut dyn Host,
    image: &Image,
    target: &mut Target,
    report: &mut dyn FnMut(Event),
    keyboard: &mut KeyboardState,
) -> Result<String, Cause> {
    let mut device = find(host)?;
    target.accept(&device)?;
    if device.id != BOOTLOADER_ID {
        device = start_bootloader(host, &device, report)?;
    }
    let mut session = Session::open(host, &device)?;
    let first_page = session.read(FIRMWARE_SIZE, PAGE, &mut |_| {})?;
    if !first_page.starts_with(&BOOTLOADER_PROLOGUE) {
        return Err(not_the_bootloader(&first_page));
    }

    // Even if the request fails, the bootloader may still have received it.
    *keyboard = KeyboardState::NeedsFlash;
    report(Event::Erasing);
    session.command(ERASE, 0)?;
    host.sleep(ERASE_TIME);

    let firmware = image.firmware();
    let total = firmware.len();
    // The bootloader relocates the reset vector from the first page to these two bytes, so the
    // last page must contain the same values.
    let mut data = firmware.to_vec();
    data.copy_within(1..3, MARKER + 1);
    session.write(&data, &mut |done| report(Event::Writing { done, total }))?;
    let written = session.read(0, total, &mut |done| {
        report(Event::Verifying { done, total });
    })?;
    if let Some(address) = (0..total).find(|&at| written[at] != firmware[at]) {
        return Err(Cause::Mismatch { address });
    }
    // Even if ENABLE_FIRMWARE fails, the bootloader may have already enabled the firmware.
    *keyboard = KeyboardState::Unconfirmed;
    session.command(ENABLE_FIRMWARE, 0)?;
    *keyboard = KeyboardState::Written;
    session.reboot();
    Ok(device.port)
}

fn find(host: &mut dyn Host) -> Result<UsbDevice, Cause> {
    let mut ids = firmware_ids(Mcu::Sh68f90a);
    ids.push(BOOTLOADER_ID);
    find_only(host, &ids)
}

fn start_bootloader(
    host: &mut dyn Host,
    firmware: &UsbDevice,
    report: &mut dyn FnMut(Event),
) -> Result<UsbDevice, Cause> {
    report(Event::StartingBootloader);
    let mut hid = host.open_hid(firmware, HidChannel::Sinowealth)?;
    // The firmware may disconnect before finishing the request.
    let _ = hid.set_feature(&[COMMAND_REPORT, START_BOOTLOADER, 0, 0, 0, 0]);
    drop(hid);
    wait_at_port(host, &firmware.port, BOOTLOADER_ID, BOOTLOADER_TIMEOUT)
}

fn not_the_bootloader(data: &[u8]) -> Cause {
    Cause::UnexpectedReply(format!(
        "0x{FIRMWARE_SIZE:04X} contains {}, not the bootloader",
        hex(&data[..BOOTLOADER_PROLOGUE.len()])
    ))
}

struct Session {
    hid: Box<dyn HidDevice>,
}

impl Session {
    fn open(host: &mut dyn Host, device: &UsbDevice) -> Result<Self, Cause> {
        Ok(Self {
            hid: host.open_hid(device, HidChannel::Sinowealth)?,
        })
    }

    fn command(&mut self, command: u8, address: usize) -> Result<(), Cause> {
        let [low, high] = (address as u16).to_le_bytes();
        let report = [COMMAND_REPORT, command, low, high, 0, 0];
        Ok(self.hid.set_feature(&report)?)
    }

    /// Reads `len` bytes in whole pages. Until the firmware is enabled or erased, the bootloader
    /// returns its own first page for every address.
    fn read(
        &mut self,
        address: usize,
        len: usize,
        progress: &mut dyn FnMut(usize),
    ) -> Result<Vec<u8>, Cause> {
        self.command(SET_READ_ADDRESS, address)?;
        let mut data = Vec::with_capacity(len);
        while data.len() < len {
            let reply = self.hid.get_feature(PAGE_REPORT, PAGE_REPORT_LEN)?;
            if reply.len() != PAGE_REPORT_LEN || reply[..2] != [PAGE_REPORT, PAGE_READ] {
                return Err(Cause::UnexpectedReply(format!(
                    "page read returned {} bytes starting with {}",
                    reply.len(),
                    hex(&reply[..reply.len().min(2)])
                )));
            }
            data.extend_from_slice(&reply[2..]);
            progress(data.len());
        }
        Ok(data)
    }

    fn write(&mut self, data: &[u8], progress: &mut dyn FnMut(usize)) -> Result<(), Cause> {
        self.command(SET_WRITE_ADDRESS, 0)?;
        for (index, page) in data.chunks(PAGE).enumerate() {
            let mut report = vec![PAGE_REPORT, PAGE_WRITE];
            report.extend_from_slice(page);
            self.hid.set_feature(&report)?;
            progress((index + 1) * PAGE);
        }
        Ok(())
    }

    /// The bootloader resets mid-request, so ignore errors.
    fn reboot(&mut self) {
        let _ = self.command(REBOOT, 0);
    }
}
