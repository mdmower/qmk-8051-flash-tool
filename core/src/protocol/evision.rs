// SPDX-License-Identifier: GPL-3.0-or-later

//! Replaces a CH555 keyboard's stock firmware and Evision bootloader with QMK.

use std::time::Duration;

use super::{Event, Target, hex, wch};
use crate::error::{Cause, Error, KeyboardState};
use crate::host::{HidChannel, HidDevice, Host, UsbDevice, UsbId, find_only, wait_at_port};
use crate::image::ch555::Image;
use crate::keyboard::CH555_STOCK_ID;
use crate::settings::DataFlash;

pub const BOOTLOADER_ID: UsbId = UsbId::new(0x0c45, 0x7687);

/// Small stub that only starts the WCH bootloader. Because the Evision bootloader cannot
/// overwrite itself, we flash this in place of the stock firmware, then use the WCH bootloader
/// to write QMK over both. Source: `util/evision_wch_stone` in `qmk-8051`.
pub const STEPPING_STONE: &[u8] = include_bytes!("../../assets/evision_wch_stone.bin");

const APP_ADDRESS: u16 = 0x2800;
const PACKET: usize = 64;

const HELLO: u8 = 0x01;
const ERASE: u8 = 0x02;
const BEGIN: u8 = 0x03;
const FINISH: u8 = 0x04;
const RESET: u8 = 0x05;
const STATUS_OK: [u8; 4] = [0xFA; 4];
/// The Evision bootloader ends every reply with these bytes.
const FINGERPRINT: [u8; 4] = [0x00, 0x11, 0x22, 0x33];

const BOOTLOADER_TIMEOUT: Duration = Duration::from_secs(15);
/// The bootloader does not signal when it is ready for the next packet; the vendor updater
/// waits about 31 ms.
const PACKET_GAP: Duration = Duration::from_millis(30);

/// Installs QMK on a keyboard running stock firmware or in either bootloader. If a previous
/// attempt failed, calling this again resumes from whatever state the keyboard was left in.
/// Stock firmware can only be restored from a backup taken beforehand.
pub fn install(
    host: &mut dyn Host,
    image: &Image,
    data_flash: &DataFlash,
    firmware_id: UsbId,
    target: &mut Target,
    report: &mut dyn FnMut(Event),
) -> Result<(), Error> {
    let ids = [CH555_STOCK_ID, BOOTLOADER_ID, wch::BOOTLOADER_ID];
    let mut device = find_only(host, &ids)
        .and_then(|device| target.accept(&device).map(|()| device))
        .map_err(|cause| cause.with(KeyboardState::Unchanged))?;
    let replaces_evision = device.id != wch::BOOTLOADER_ID;
    if device.id == CH555_STOCK_ID {
        device = start_bootloader(host, &device, report)?;
    }
    if device.id == BOOTLOADER_ID {
        flash_stepping_stone(host, &device, report)
            .map_err(|cause| cause.with(KeyboardState::NeedsFlash))?;
    }
    wch::flash(host, image, data_flash, firmware_id, target, report).map_err(|mut error| {
        if replaces_evision && error.keyboard == KeyboardState::Unchanged {
            error.keyboard = KeyboardState::NeedsFlash;
        }
        error
    })
}

/// Starts the Evision bootloader. Stock firmware does this by erasing the boot marker, so the
/// keyboard stays in the bootloader until a flash completes.
fn start_bootloader(
    host: &mut dyn Host,
    device: &UsbDevice,
    report: &mut dyn FnMut(Event),
) -> Result<UsbDevice, Error> {
    report(Event::StartingBootloader);
    let mut hid = host
        .open_hid(device, HidChannel::Evision)
        .map_err(|error| Cause::Usb(error).with(KeyboardState::Unchanged))?;
    let mut request = [0; PACKET];
    request[..3].copy_from_slice(&[0x04, 0xEE, 0xEE]);
    let sent = hid.write(&request);
    drop(hid);
    // The write can fail even if the firmware received the request.
    wait_at_port(host, &device.port, BOOTLOADER_ID, BOOTLOADER_TIMEOUT).map_err(|timeout| {
        let cause = sent.err().map_or(timeout, Cause::Usb);
        // Stock firmware restarts after erasing the boot marker, so if it is still connected after
        // the timeout, the marker is still intact.
        let keyboard = if host.devices().contains(device) {
            KeyboardState::Unchanged
        } else {
            KeyboardState::NeedsFlash
        };
        cause.with(keyboard)
    })
}

fn flash_stepping_stone(
    host: &mut dyn Host,
    device: &UsbDevice,
    report: &mut dyn FnMut(Event),
) -> Result<(), Cause> {
    let mut hid = host.open_hid(device, HidChannel::Evision)?;
    let hid = hid.as_mut();
    let packets = STEPPING_STONE.len().div_ceil(PACKET);
    let checksum: u32 = STEPPING_STONE.iter().copied().map(u32::from).sum();

    command(hid, HELLO, &[])?;
    host.sleep(Duration::from_millis(100));
    expect_ok(host, hid, HELLO, Duration::from_secs(5))?;

    report(Event::Erasing);
    command(hid, ERASE, &[])?;
    host.sleep(Duration::from_millis(7500));
    expect_ok(host, hid, ERASE, Duration::from_secs(30))?;

    let [address_low, address_high] = APP_ADDRESS.to_le_bytes();
    let [packets_low, packets_high] = (packets as u16).to_le_bytes();
    let begin = [
        0,
        address_low,
        address_high,
        0,
        0,
        packets_low,
        packets_high,
    ];
    command(hid, BEGIN, &begin)?;
    host.sleep(Duration::from_millis(100));
    expect_ok(host, hid, BEGIN, Duration::from_secs(5))?;

    for (index, data) in STEPPING_STONE.chunks(PACKET).enumerate() {
        send(hid, data)?;
        host.sleep(PACKET_GAP);
        report(Event::Writing {
            done: index + 1,
            total: packets,
        });
    }
    host.sleep(Duration::from_millis(500));

    let mut finish = [0; 9];
    finish[5..].copy_from_slice(&checksum.to_le_bytes());
    command(hid, FINISH, &finish)?;
    host.sleep(Duration::from_secs(1));
    expect_ok(host, hid, FINISH, Duration::from_secs(10))?;

    report(Event::StartingBootloader);
    command(hid, RESET, &[])?;
    wait_at_port(
        host,
        &device.port,
        wch::BOOTLOADER_ID,
        super::FIRMWARE_TIMEOUT,
    )?;
    Ok(())
}

fn command(hid: &mut dyn HidDevice, command: u8, parameters: &[u8]) -> Result<(), Cause> {
    let mut data = vec![command, 0xAA, 0x55];
    data.extend(parameters);
    send(hid, &data)
}

fn send(hid: &mut dyn HidDevice, data: &[u8]) -> Result<(), Cause> {
    let mut report = [0; 1 + PACKET];
    report[1..=data.len()].copy_from_slice(data);
    Ok(hid.set_feature(&report)?)
}

/// Reads replies until the bootloader reports success. Because the bootloader stays silent
/// while erasing, errors are only returned once the timeout expires.
fn expect_ok(
    host: &mut dyn Host,
    hid: &mut dyn HidDevice,
    command: u8,
    timeout: Duration,
) -> Result<(), Cause> {
    let deadline = host.now() + timeout;
    let mut last = Cause::UnexpectedReply(format!("no response to command {command:02X}"));
    while host.now() < deadline {
        let reply = match hid.get_feature(0, 1 + PACKET) {
            Ok(reply) => reply,
            Err(error) => {
                last = Cause::Usb(error);
                host.sleep(Duration::from_millis(500));
                continue;
            }
        };
        let is_reply = reply.len() >= 13
            && reply[1..4] == [command, 0xAA, 0x55]
            && reply[9..13] == FINGERPRINT;
        if is_reply && reply[5..9] == STATUS_OK {
            return Ok(());
        }
        last = Cause::UnexpectedReply(format!(
            "command {command:02X} returned {}",
            hex(&reply[..reply.len().min(13)])
        ));
        if is_reply {
            break;
        }
        host.sleep(Duration::from_millis(200));
    }
    Err(last)
}
