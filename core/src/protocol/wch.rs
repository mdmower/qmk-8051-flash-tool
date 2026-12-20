// SPDX-License-Identifier: GPL-3.0-or-later

//! Flashes a CH555 keyboard through WCH's built-in bootloader.

use std::io;
use std::time::Duration;

use super::{Event, FIRMWARE_TIMEOUT, hex};
use crate::error::{Cause, Error, KeyboardState};
use crate::host::{BulkDevice, Host, POLL_INTERVAL, UsbDevice, UsbId, find_only, wait_at_port};
use crate::image::ch555::{CODE_SIZE, Image, PAGE};

pub const BOOTLOADER_ID: UsbId = UsbId::new(0x4348, 0x55e0);

const IDENTIFY: u8 = 0xA1;
const END: u8 = 0xA2;
const SET_KEY: u8 = 0xA3;
const ERASE: u8 = 0xA4;
const PROGRAM: u8 = 0xA5;
const VERIFY: u8 = 0xA6;
const READ_CONFIG: u8 = 0xA7;

const CHIP_ID: u8 = 0x55;
const FAMILY: u8 = 0x11;
/// Data bytes available in a 64-byte packet after the command, length, and address.
const DATA_PER_PACKET: usize = 56;

const COMMAND_TIMEOUT: Duration = Duration::from_secs(2);
const ERASE_TIMEOUT: Duration = Duration::from_secs(30);
const REPLUG_TIMEOUT: Duration = Duration::from_secs(120);

type Uid = [u8; 8];

/// Writes an image to a keyboard in the WCH bootloader, verifies it, and waits for
/// `firmware_id` to appear. The first page is written last: while it remains erased, the chip
/// boots into the bootloader on every power-up, so an interrupted flash can be retried after a
/// replug.
///
/// Some chips cannot read their own flash when the bootloader was entered from firmware. On
/// those, this erases the flash first and writes the image after the user replugs the keyboard.
pub fn flash(
    host: &mut dyn Host,
    image: &Image,
    firmware_id: UsbId,
    report: &mut dyn FnMut(Event),
) -> Result<(), Error> {
    let mut keyboard = KeyboardState::Unchanged;
    write_image(host, image, report, &mut keyboard)
        .and_then(|port| {
            report(Event::StartingFirmware);
            // The bootloader must disconnect before the firmware can appear.
            host.sleep(Duration::from_millis(500));
            wait_at_port(host, &port, firmware_id, FIRMWARE_TIMEOUT)
        })
        .map(|_| ())
        .map_err(|cause| cause.with(keyboard))
}

fn write_image(
    host: &mut dyn Host,
    image: &Image,
    report: &mut dyn FnMut(Event),
    keyboard: &mut KeyboardState,
) -> Result<String, Cause> {
    let device = find_only(host, &[BOOTLOADER_ID])?;
    let mut port = device.port.clone();
    let (mut session, info) = Session::start(host, &device, report)?;
    if !info.reads_flash {
        if info.from_power_up {
            return Err(cannot_verify());
        }
        // Even if the request fails, the bootloader may still have received it.
        *keyboard = KeyboardState::NeedsFlash;
        report(Event::Erasing);
        session.erase()?;
        drop(session);

        let device = wait_for_replug(host, &port, report)?;
        port = device.port.clone();
        let (new_session, new_info) = Session::start(host, &device, report)?;
        session = new_session;
        // The first reply in a session sometimes returns the wrong UID, so re-read on a mismatch to
        // double-check.
        if new_info.uid != info.uid && session.read_config()?.uid != info.uid {
            return Err(Cause::OtherKeyboard);
        }
        if !new_info.reads_flash {
            return Err(cannot_verify());
        }
    }

    *keyboard = KeyboardState::NeedsFlash;
    report(Event::Erasing);
    session.erase()?;
    let (first_page, rest) = image.data().split_at(PAGE);
    session.write(PAGE, rest, report)?;
    *keyboard = KeyboardState::FirstPageIncomplete;
    session.write(0, first_page, &mut |_| {})?;
    *keyboard = KeyboardState::Written;
    session.end()?;
    Ok(port)
}

fn cannot_verify() -> Cause {
    Cause::UnexpectedReply("the bootloader cannot read the flash to verify it".to_owned())
}

/// Waits for the keyboard on `port` to disconnect and for a bootloader to appear on any port,
/// ignoring bootloaders that were already connected.
fn wait_for_replug(
    host: &mut dyn Host,
    port: &str,
    report: &mut dyn FnMut(Event),
) -> Result<UsbDevice, Cause> {
    fn bootloaders(host: &mut dyn Host) -> Vec<UsbDevice> {
        let mut devices = host.devices();
        devices.retain(|device| device.id == BOOTLOADER_ID);
        devices
    }

    report(Event::Replug);
    let deadline = host.now() + REPLUG_TIMEOUT;
    let mut others = bootloaders(host);
    others.retain(|device| device.port != port);
    while bootloaders(host).iter().any(|device| device.port == port) {
        if host.now() >= deadline {
            return Err(Cause::NotReplugged);
        }
        host.sleep(POLL_INTERVAL);
    }
    while host.now() < deadline {
        let mut back = bootloaders(host);
        back.retain(|device| !others.contains(device));
        match back.len() {
            0 => {}
            1 => {
                host.sleep(Duration::from_millis(500));
                return Ok(back.remove(0));
            }
            _ => return Err(Cause::SeveralFound(back)),
        }
        if host.devices().iter().any(|device| device.port == port) {
            return Err(Cause::DidNotAppear(BOOTLOADER_ID));
        }
        host.sleep(POLL_INTERVAL);
    }
    Err(Cause::DidNotAppear(BOOTLOADER_ID))
}

struct Config {
    /// Whether the bootloader was started at power-up rather than by the firmware.
    from_power_up: bool,
    version: [u8; 4],
    uid: Uid,
}

struct SessionInfo {
    from_power_up: bool,
    /// Whether the bootloader can read flash in this session (needed for verification).
    reads_flash: bool,
    uid: Uid,
}

struct Session {
    device: Box<dyn BulkDevice>,
}

impl Session {
    fn start(
        host: &mut dyn Host,
        device: &UsbDevice,
        report: &mut dyn FnMut(Event),
    ) -> Result<(Self, SessionInfo), Cause> {
        let mut session = Self {
            device: host.open_bulk(device)?,
        };
        let config = session.read_config()?;
        let reads_flash = session.identify()?;
        session.set_key(config.uid)?;
        report(Event::Detail(format!(
            "WCH bootloader at {}: version {}, UID {}, started {}, {} the flash",
            device.port,
            hex(&config.version),
            hex(&config.uid),
            if config.from_power_up {
                "at power-up"
            } else {
                "by the firmware"
            },
            if reads_flash {
                "can read"
            } else {
                "cannot read"
            },
        )));
        let info = SessionInfo {
            from_power_up: config.from_power_up,
            reads_flash,
            uid: config.uid,
        };
        Ok((session, info))
    }

    fn transfer(
        &mut self,
        command: u8,
        payload: &[u8],
        timeout: Duration,
    ) -> Result<Vec<u8>, Cause> {
        let mut request = vec![command];
        request.extend((payload.len() as u16).to_le_bytes());
        request.extend(payload);
        self.device.write(&request, timeout)?;
        let reply = self.device.read(timeout)?;
        if reply.len() < 5 || reply[0] != command {
            return Err(unexpected(command, &reply));
        }
        Ok(reply)
    }

    /// Reads the chip's configuration. As a side effect, this command also enables flash writes in
    /// the bootloader.
    fn read_config(&mut self) -> Result<Config, Cause> {
        const ALL: u8 = 0x1F;
        const STARTED_AT_POWER_UP: u8 = 0x20;
        let reply = self.transfer(READ_CONFIG, &[ALL, 0], COMMAND_TIMEOUT)?;
        if reply.len() < 30 || reply[4] != ALL {
            return Err(unexpected(READ_CONFIG, &reply));
        }
        let mut version = [0; 4];
        version.copy_from_slice(&reply[18..22]);
        let mut uid = [0; 8];
        uid.copy_from_slice(&reply[22..30]);
        Ok(Config {
            from_power_up: reply[10] & STARTED_AT_POWER_UP != 0,
            version,
            uid,
        })
    }

    /// Returns whether the bootloader recognizes the string. Because it compares against a copy in
    /// its own code, this fails if the bootloader cannot read flash.
    fn identify(&mut self) -> Result<bool, Cause> {
        let mut payload = vec![CHIP_ID, FAMILY];
        payload.extend(b"MCU ISP & WCH.CN");
        let reply = self.transfer(IDENTIFY, &payload, COMMAND_TIMEOUT)?;
        Ok(reply.get(4..6) == Some(&[CHIP_ID, FAMILY]))
    }

    /// Sends a seed used to derive the key for encoding subsequent data packets. This seed produces
    /// `KEY`, and the bootloader replies with the sum of the key's bytes.
    fn set_key(&mut self, uid: Uid) -> Result<(), Cause> {
        let sum = uid.iter().fold(0u8, |sum, &byte| sum.wrapping_add(byte));
        let reply = self.transfer(SET_KEY, &[sum; 30], COMMAND_TIMEOUT)?;
        if reply[4] != CHIP_ID {
            return Err(unexpected(SET_KEY, &reply));
        }
        Ok(())
    }

    /// Erases the firmware region. The bootloader only accepts writes after an erase.
    fn erase(&mut self) -> Result<(), Cause> {
        let reply = self.transfer(ERASE, &[(CODE_SIZE / 1024) as u8], ERASE_TIMEOUT)?;
        if reply[4] != 0 {
            return Err(unexpected(ERASE, &reply));
        }
        Ok(())
    }

    /// Programs and verifies `data`. `address` must be page-aligned and `data` must be a whole
    /// number of pages, since the bootloader only commits a page once it has received all of it.
    fn write(
        &mut self,
        address: usize,
        data: &[u8],
        report: &mut dyn FnMut(Event),
    ) -> Result<(), Cause> {
        let total = data.len();
        for (offset, part) in chunks(data) {
            let reply = self.send_data(PROGRAM, address + offset, part)?;
            if reply[4] != 0 {
                return Err(unexpected(PROGRAM, &reply));
            }
            report(Event::Writing {
                done: offset + part.len(),
                total,
            });
        }
        for (offset, part) in chunks(data) {
            let reply = self.send_data(VERIFY, address + offset, part)?;
            if reply[4] != 0 {
                return Err(Cause::Mismatch {
                    address: address + offset,
                });
            }
            report(Event::Verifying {
                done: offset + part.len(),
                total,
            });
        }
        Ok(())
    }

    /// Payload layout: 32-bit address, one unused byte, and the data XORed with the key.
    fn send_data(&mut self, command: u8, address: usize, data: &[u8]) -> Result<Vec<u8>, Cause> {
        const KEY: [u8; 8] = [0, 0, 0, 0, 0, 0, 0, CHIP_ID];
        let mut payload = (address as u32).to_le_bytes().to_vec();
        payload.push(0);
        payload.extend(data.iter().zip(KEY.iter().cycle()).map(|(d, k)| d ^ k));
        self.transfer(command, &payload, COMMAND_TIMEOUT)
    }

    /// Restarts the chip. The bootloader usually resets before sending a reply.
    fn end(&mut self) -> Result<(), Cause> {
        self.device.write(&[END, 1, 0, 1], COMMAND_TIMEOUT)?;
        let _: io::Result<_> = self.device.read(Duration::from_millis(500));
        Ok(())
    }
}

fn chunks(data: &[u8]) -> impl Iterator<Item = (usize, &[u8])> {
    data.chunks(DATA_PER_PACKET)
        .enumerate()
        .map(|(index, part)| (index * DATA_PER_PACKET, part))
}

fn unexpected(command: u8, reply: &[u8]) -> Cause {
    Cause::UnexpectedReply(format!("command {command:02X} returned {}", hex(reply)))
}
