// SPDX-License-Identifier: GPL-3.0-or-later

//! Flashes a CH555 keyboard through WCH's built-in bootloader.

use std::io;
use std::time::Duration;

use super::{Event, FIRMWARE_TIMEOUT, Target, hex};
use crate::error::{Cause, Error, KeyboardState};
use crate::host::{BulkDevice, Host, POLL_INTERVAL, UsbDevice, UsbId, find_only, wait_at_port};
use crate::image::LJMP;
use crate::image::ch555::{CODE_SIZE, DATA_FLASH_SIZE, Image, PAGE};
use crate::keyboard::KEYBOARDS;
use crate::settings::{self, DataFlash};

pub const BOOTLOADER_ID: UsbId = UsbId::new(0x4348, 0x55e0);

/// On-chip verification program used on chips whose bootloader cannot read flash when entered from
/// firmware. After a reset, it checks the CRC-32 of 0x0040-0xEFFF and the bootloader version. If
/// both match, it writes the image's first page using the bootloader's routines, erases itself, and
/// starts the firmware. Otherwise, it enters the bootloader and leaves an error in the next
/// READ_CONFIG reply. Source: `util/wch_isp_checker` in `qmk-8051`.
pub const CHECKER: &[u8] = include_bytes!("../../assets/wch_isp_checker.bin");
/// The image must leave flash empty from this address to the end of the firmware region.
const CHECKER_ADDRESS: usize = 0xEE80;
/// Address where the checker expects the copy of the image's first page, immediately followed by
/// the CRC-32.
const CHECKER_FIRST_PAGE: usize = 0xEFBC;
const CRC_ADDRESS: usize = CODE_SIZE - 4;
const _: () = assert!(CHECKER.len() <= CHECKER_FIRST_PAGE - CHECKER_ADDRESS);
const _: () = assert!(CHECKER_FIRST_PAGE + PAGE == CRC_ADDRESS);
/// Checker outcome reported in bytes 6 and 7 of the next READ_CONFIG reply (either an error with a
/// reason code, or confirmation that the image is complete). The bootloader leaves these bytes
/// untouched when entered from firmware.
const CHECKER_ERROR: u8 = 0xCE;
const CHECKER_DONE: u8 = 0xCD;
/// Maximum total resets to attempt (the initial reset to run the checker, plus retries if the
/// bootloader returns without a checker error). QMK enters the bootloader at startup while Esc is
/// held.
const CHECKER_RESETS: usize = 6;
/// Delay before the next reset to give the user time to release any held keys.
const KEY_PAUSE: Duration = Duration::from_secs(3);
/// Timeout for the bootloader to disconnect from USB after a reset.
const LEAVE_TIMEOUT: Duration = Duration::from_secs(5);

const IDENTIFY: u8 = 0xA1;
const END: u8 = 0xA2;
const SET_KEY: u8 = 0xA3;
const ERASE: u8 = 0xA4;
const PROGRAM: u8 = 0xA5;
const VERIFY: u8 = 0xA6;
const READ_CONFIG: u8 = 0xA7;
/// Erases all of data flash; the command payload is ignored.
const DATA_ERASE: u8 = 0xA9;
/// Writes data flash like PROGRAM, without checking for a prior erase of the firmware region.
const DATA_WRITE: u8 = 0xAA;
/// Start address of data flash, immediately following the firmware region.
const DATA_FLASH: usize = CODE_SIZE;

const CHIP_ID: u8 = 0x55;
const FAMILY: u8 = 0x11;
/// Data bytes available in a 64-byte packet after the command, length, and address.
const DATA_PER_PACKET: usize = 56;

const COMMAND_TIMEOUT: Duration = Duration::from_secs(2);
const ERASE_TIMEOUT: Duration = Duration::from_secs(30);
const REPLUG_TIMEOUT: Duration = Duration::from_secs(120);

type Uid = [u8; 8];

/// Writes an image and `data_flash` to a keyboard in the WCH bootloader, verifies them, and waits
/// for `firmware_id` to appear. The first page is written last so an interrupted flash leaves it
/// erased: with an erased first page, power-up always enters the bootloader, letting the user
/// replug and retry.
///
/// Some chips cannot read flash when the bootloader was entered from firmware. On those chips, the
/// image is written alongside the checker, which verifies the firmware region after a reset and
/// writes the first page itself. The checker does not cover data flash: QMK firmware reads it back
/// after starting, whereas with stock firmware the tool can only report that data flash was not
/// checked. If the checker cannot be used or reports an error, flash is erased and the image is
/// written once the user replugs the keyboard.
pub fn flash(
    host: &mut dyn Host,
    image: &Image,
    data_flash: &DataFlash,
    firmware_id: UsbId,
    target: &mut Target,
    report: &mut dyn FnMut(Event),
) -> Result<(), Error> {
    let mut keyboard = KeyboardState::Unchanged;
    if let DataFlash::Write(data) = data_flash
        && data.len() != DATA_FLASH_SIZE
    {
        let cause = Cause::UnexpectedReply(format!("{} bytes of data flash to write", data.len()));
        return Err(cause.with(keyboard));
    }
    let written = write_image(
        host,
        image,
        data_flash,
        firmware_id,
        target,
        report,
        &mut keyboard,
    )
    .and_then(|written| {
        if let Some(port) = &written.port {
            report(Event::StartingFirmware);
            // The bootloader must disconnect before the firmware can appear.
            host.sleep(Duration::from_millis(500));
            wait_at_port(host, port, firmware_id, FIRMWARE_TIMEOUT)?;
        }
        Ok(written)
    })
    .map_err(|cause| cause.with(keyboard))?;
    if let Some(expected) = written.unverified_data_flash {
        // Only QMK supports the flash-read command.
        let is_qmk = KEYBOARDS
            .iter()
            .any(|keyboard| keyboard.qmk_id == firmware_id);
        if is_qmk {
            verify_data_flash(host, firmware_id, &expected, report)
                .map_err(|cause| cause.with(KeyboardState::Started))?;
        } else {
            report(Event::Detail(
                "The stock firmware can't read data flash, so it was not checked".to_owned(),
            ));
        }
    }
    Ok(())
}

struct Written {
    /// The port the firmware will appear on, or `None` if the checker has already started it.
    port: Option<String>,
    /// Data flash contents written by the bootloader that still need to be verified.
    unverified_data_flash: Option<Vec<u8>>,
}

fn write_image(
    host: &mut dyn Host,
    image: &Image,
    data_flash: &DataFlash,
    firmware_id: UsbId,
    target: &mut Target,
    report: &mut dyn FnMut(Event),
    keyboard: &mut KeyboardState,
) -> Result<Written, Cause> {
    let device = find_only(host, &[BOOTLOADER_ID])?;
    target.accept(&device)?;
    let mut port = device.port.clone();
    let (mut session, info) = Session::start(host, &device, report)?;
    check_uid(info.uid, target)?;
    target.port = Some(port.clone());
    let mut reads_flash = info.reads_flash;
    if !reads_flash && info.from_power_up {
        return Err(cannot_verify());
    }
    if !reads_flash {
        match seal(image, report) {
            Ok(flash) => {
                // Even if the request fails, the bootloader may still have received it.
                *keyboard = KeyboardState::NeedsFlash;
                if write_sealed(&mut session, &flash, image.data().len(), report)? {
                    let unverified_data_flash = session.write_data_flash(data_flash, false)?;
                    let checked =
                        run_checker(host, session, port, firmware_id, target, report, keyboard)?;
                    let Checked::Bootloader(bootloader) = checked else {
                        return Ok(Written {
                            port: None,
                            unverified_data_flash,
                        });
                    };
                    session = bootloader.session;
                    port = bootloader.port;
                    reads_flash = bootloader.reads_flash;
                } else {
                    report(Event::Detail(
                        "The bootloader rejected the image for the checker".to_owned(),
                    ));
                }
            }
            Err(reason) => report(Event::Detail(format!(
                "The keyboard cannot check the image itself: {reason}"
            ))),
        }
    }
    if !reads_flash {
        *keyboard = KeyboardState::NeedsFlash;
        report(Event::Erasing);
        session.erase()?;
        drop(session);

        let device = wait_for_replug(host, &port, None, report)?;
        port = device.port.clone();
        let (new_session, new_info) = Session::start(host, &device, report)?;
        session = new_session;
        check_uid(new_info.uid, target)?;
        target.port = Some(port.clone());
        if !new_info.reads_flash {
            return Err(cannot_verify());
        }
    }

    *keyboard = KeyboardState::NeedsFlash;
    report(Event::Erasing);
    session.erase()?;
    let (first_page, rest) = image.data().split_at(PAGE);
    session.write(PAGE, rest, report)?;
    session.write_data_flash(data_flash, true)?;
    *keyboard = KeyboardState::FirstPageIncomplete;
    session.write(0, first_page, &mut |_| {})?;
    *keyboard = KeyboardState::Written;
    session.end()?;
    Ok(Written {
        port: Some(port),
        unverified_data_flash: None,
    })
}

/// Reads data flash back from the running firmware and compares it with `expected`. Verification is
/// not possible if the firmware lacks the read command.
fn verify_data_flash(
    host: &mut dyn Host,
    firmware_id: UsbId,
    expected: &[u8],
    report: &mut dyn FnMut(Event),
) -> Result<(), Cause> {
    let device = find_only(host, &[firmware_id])?;
    let Some(data_flash) = settings::ch555::read_data_flash(host, &device)? else {
        report(Event::Detail(
            "The new firmware can't read data flash, so the lighting and keyboard settings were \
             not checked"
                .to_owned(),
        ));
        return Ok(());
    };
    match data_flash.iter().zip(expected).position(|(a, b)| a != b) {
        Some(offset) => Err(Cause::DataFlashMismatch {
            address: DATA_FLASH + offset,
        }),
        None => {
            report(Event::Detail(
                "The new firmware read back the lighting and keyboard settings".to_owned(),
            ));
            Ok(())
        }
    }
}

/// Builds the firmware region to flash when using the checker: a temporary first page, the image
/// from its second page onward, the checker itself, a copy of the real first page, and the CRC-32
/// of 0x0040-0xEFFB. The temporary first page starts with 00 00 followed by a jump to the checker,
/// so a reset runs the checker while a power-up still enters the bootloader. Moves any settings in
/// the image's store to the first slot first (clearing the second slot, which overlaps the
/// checker's region). Fails if the image starts with 00 00 or still uses the checker's region.
fn seal(image: &Image, report: &mut dyn FnMut(Event)) -> Result<Vec<u8>, String> {
    let mut flash = image.data().to_vec();
    flash.resize(CODE_SIZE, 0);
    if flash[..2] == [0, 0] {
        return Err("the image starts with 00 00".to_owned());
    }
    let is_free = |flash: &[u8]| flash[CHECKER_ADDRESS..].iter().all(|&byte| byte == 0);
    if !is_free(&flash) && settings::ch555::move_to_first_slot(&mut flash) {
        report(Event::Detail(
            "Moved the newest settings to the first slot of the store".to_owned(),
        ));
    }
    if !is_free(&flash) {
        return Err(format!(
            "the image uses 0x{CHECKER_ADDRESS:04X}-0x{:04X}",
            CODE_SIZE - 1
        ));
    }
    flash[CHECKER_ADDRESS..][..CHECKER.len()].copy_from_slice(CHECKER);
    flash.copy_within(..PAGE, CHECKER_FIRST_PAGE);
    let crc = crc32(&flash[PAGE..CRC_ADDRESS]);
    flash[CRC_ADDRESS..].copy_from_slice(&crc.to_le_bytes());
    flash[..PAGE].fill(0);
    flash[2] = LJMP;
    flash[3..5].copy_from_slice(&(CHECKER_ADDRESS as u16).to_be_bytes());
    Ok(flash)
}

/// Standard zlib CRC-32 (reflected, polynomial 0xEDB88320).
fn crc32(data: &[u8]) -> u32 {
    let crc = data.iter().fold(!0u32, |crc, &byte| {
        (0..8).fold(crc ^ u32::from(byte), |crc, _| {
            (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg())
        })
    });
    !crc
}

/// Erases flash and programs `flash` in three parts: from the start of the second page up to `used`
/// (capped at the checker's address), the checker itself, and finally the temporary first page.
/// Returns `false` if the bootloader rejects a packet. Because the bootloader cannot verify writes
/// in this session, verification is left to the checker after a reset.
fn write_sealed(
    session: &mut Session,
    flash: &[u8],
    used: usize,
    report: &mut dyn FnMut(Event),
) -> Result<bool, Cause> {
    report(Event::Erasing);
    session.erase()?;
    let parts = [
        PAGE..used.min(CHECKER_ADDRESS),
        CHECKER_ADDRESS..CODE_SIZE,
        0..PAGE,
    ];
    let total: usize = parts.iter().map(|part| part.len()).sum();
    let mut written = 0;
    for part in parts {
        if part.is_empty() {
            continue;
        }
        let len = part.len();
        let rejected = session.program(part.start, &flash[part], &mut |done| {
            report(Event::Writing {
                done: written + done,
                total,
            });
        })?;
        if rejected.is_some() {
            return Ok(false);
        }
        written += len;
    }
    Ok(true)
}

enum Checked {
    /// The firmware started.
    Started,
    /// The image is incomplete.
    Bootloader(Bootloader),
}

struct Bootloader {
    session: Session,
    port: String,
    reads_flash: bool,
}

/// Resets the chip to run the checker and waits for the firmware to appear. Returns the bootloader
/// session if the bootloader comes back with a checker error or after a power-up. If the bootloader
/// comes back without an error, the firmware may have started it because a key is held; in that
/// case, it asks the user to release any held keys and resets the chip again.
fn run_checker(
    host: &mut dyn Host,
    mut session: Session,
    mut port: String,
    firmware_id: UsbId,
    target: &mut Target,
    report: &mut dyn FnMut(Event),
    keyboard: &mut KeyboardState,
) -> Result<Checked, Cause> {
    for reset in 0..CHECKER_RESETS {
        if reset > 0 {
            report(Event::ReleaseKeys);
            host.sleep(KEY_PAUSE);
        }
        if *keyboard != KeyboardState::Written {
            *keyboard = KeyboardState::Unconfirmed;
        }
        report(Event::Checking);
        session.end()?;
        drop(session);
        let (device, replugged) = match wait_for_checker(host, &port, firmware_id) {
            Some(device) => (device, false),
            None => (
                wait_for_replug(host, &port, Some(firmware_id), report)?,
                true,
            ),
        };
        if device.id != BOOTLOADER_ID {
            if device.id != firmware_id {
                // Only a complete image can boot into firmware.
                *keyboard = KeyboardState::Written;
                return Err(Cause::OtherId {
                    expected: firmware_id,
                    found: device.id,
                });
            }
            return Ok(Checked::Started);
        }
        port = device.port.clone();
        let (new_session, info) = Session::start(host, &device, report)?;
        session = new_session;
        check_uid(info.uid, target)?;
        target.port = Some(port.clone());
        if info.reads_flash {
            return Ok(Checked::Bootloader(Bootloader {
                session,
                port,
                reads_flash: true,
            }));
        }
        // A power-up clears any checker result.
        let result = if replugged { [0; 2] } else { info.checker };
        match result {
            [CHECKER_ERROR, reason] => {
                report(Event::Detail(format!(
                    "The checker found an error: {}",
                    checker_error(reason, info.version)
                )));
                *keyboard = KeyboardState::NeedsFlash;
                return Ok(Checked::Bootloader(Bootloader {
                    session,
                    port,
                    reads_flash: false,
                }));
            }
            [CHECKER_DONE, _] => {
                *keyboard = KeyboardState::Written;
                report(Event::Detail(
                    "The image is complete, but the firmware started the bootloader".to_owned(),
                ));
            }
            _ => report(Event::Detail(
                "The bootloader started without a result from the checker".to_owned(),
            )),
        }
    }
    Err(Cause::BootloaderReturned)
}

/// On error, the checker leaves the CRC register in the bytes that normally hold the bootloader
/// version.
fn checker_error(reason: u8, register: [u8; 4]) -> String {
    match reason {
        1 => format!(
            "wrong CRC-32 (register {:08X})",
            u32::from_le_bytes(register)
        ),
        2 => "unknown bootloader version".to_owned(),
        3 => "the first page did not read back as written".to_owned(),
        _ => format!("unknown reason {reason}"),
    }
}

/// Waits for the bootloader at `port` to disconnect after a reset, then waits for the firmware or
/// bootloader to appear there. If neither appears in time, falls back to returning any device with
/// a different ID at `port`, or `None`. Returns `None` as well if the bootloader appears but
/// disconnects and does not come back.
fn wait_for_checker(host: &mut dyn Host, port: &str, firmware_id: UsbId) -> Option<UsbDevice> {
    fn at_port(host: &mut dyn Host, port: &str) -> Vec<UsbDevice> {
        let mut devices = host.devices();
        devices.retain(|device| device.port == port);
        devices
    }

    let deadline = host.now() + LEAVE_TIMEOUT;
    while let Some(device) = at_port(host, port)
        .into_iter()
        .find(|device| device.id == BOOTLOADER_ID)
    {
        if host.now() >= deadline {
            return Some(device);
        }
        host.sleep(POLL_INTERVAL);
    }
    let deadline = host.now() + FIRMWARE_TIMEOUT;
    loop {
        let devices = at_port(host, port);
        let found = devices
            .iter()
            .find(|device| device.id == BOOTLOADER_ID || device.id == firmware_id);
        if let Some(device) = found {
            if device.id != BOOTLOADER_ID {
                return Some(device.clone());
            }
            // The bootloader can disconnect again immediately after connecting.
            host.sleep(Duration::from_millis(500));
            return wait_at_port(host, port, BOOTLOADER_ID, LEAVE_TIMEOUT).ok();
        }
        if host.now() >= deadline {
            return devices.into_iter().next();
        }
        host.sleep(POLL_INTERVAL);
    }
}

/// Records the chip UID from the first WCH bootloader session and fails if a later session reports
/// a different one.
fn check_uid(uid: Uid, target: &mut Target) -> Result<(), Cause> {
    match target.uid {
        None => {
            target.uid = Some(uid);
            Ok(())
        }
        Some(expected) if uid == expected => Ok(()),
        Some(_) => Err(Cause::OtherKeyboard),
    }
}

fn cannot_verify() -> Cause {
    Cause::UnexpectedReply("the bootloader cannot read the flash to verify it".to_owned())
}

/// Waits for the keyboard at `port` to disconnect, then waits for a newly connected bootloader on
/// any port (ignoring any that were already present). When flash might already hold a complete
/// image, `firmware` gives its USB ID; in that case, the function also returns any device appearing
/// at `port`, or a device with that ID on a previously empty port.
fn wait_for_replug(
    host: &mut dyn Host,
    port: &str,
    firmware: Option<UsbId>,
    report: &mut dyn FnMut(Event),
) -> Result<UsbDevice, Cause> {
    fn is_bootloader(device: &UsbDevice) -> bool {
        device.id == BOOTLOADER_ID
    }

    report(Event::Replug);
    let deadline = host.now() + REPLUG_TIMEOUT;
    let mut others = host.devices();
    others.retain(|device| device.port != port);
    let used: Vec<_> = others.iter().map(|device| device.port.clone()).collect();
    others.retain(is_bootloader);
    while host
        .devices()
        .iter()
        .any(|device| is_bootloader(device) && device.port == port)
    {
        if host.now() >= deadline {
            return Err(Cause::NotReplugged);
        }
        host.sleep(POLL_INTERVAL);
    }
    while host.now() < deadline {
        // Take one device snapshot for both checks so a bootloader connecting mid-poll is not
        // mistaken for a different device at `port`.
        let devices = host.devices();
        let mut back = devices.clone();
        back.retain(|device| is_bootloader(device) && !others.contains(device));
        match back.len() {
            0 => {}
            1 => {
                host.sleep(Duration::from_millis(500));
                return Ok(back.remove(0));
            }
            _ => return Err(Cause::SeveralFound(back)),
        }
        match firmware {
            Some(id) => {
                let found = devices.into_iter().find(|device| {
                    device.port == port || device.id == id && !used.contains(&device.port)
                });
                if let Some(device) = found {
                    return Ok(device);
                }
            }
            None if devices.iter().any(|device| device.port == port) => {
                return Err(Cause::DidNotAppear(BOOTLOADER_ID));
            }
            None => {}
        }
        host.sleep(POLL_INTERVAL);
    }
    Err(Cause::DidNotAppear(firmware.unwrap_or(BOOTLOADER_ID)))
}

struct Config {
    /// Whether the bootloader was started at power-up rather than by the firmware.
    from_power_up: bool,
    version: [u8; 4],
    uid: Uid,
    /// Bytes 6 and 7 of the reply, where the checker leaves its result.
    checker: [u8; 2],
}

struct SessionInfo {
    from_power_up: bool,
    /// Whether the bootloader can read flash in this session (needed for verification).
    reads_flash: bool,
    version: [u8; 4],
    uid: Uid,
    checker: [u8; 2],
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
        let uid = session.confirm_uid(config.uid)?;
        let reads_flash = session.identify()?;
        session.set_key(uid)?;
        report(Event::Detail(format!(
            "WCH bootloader at {}: version {}, UID {}, started {}, {} the flash",
            device.port,
            hex(&config.version),
            hex(&uid),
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
            version: config.version,
            uid,
            checker: config.checker,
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
            checker: [reply[6], reply[7]],
        })
    }

    /// Re-reads the configuration until two consecutive replies agree on the UID. The first reply
    /// after the bootloader starts can contain stale bytes from earlier replies instead of the UID.
    /// Deriving the key from those bytes corrupts every write, and VERIFY will not catch it because
    /// it uses the same wrong key.
    fn confirm_uid(&mut self, first: Uid) -> Result<Uid, Cause> {
        let mut uid = first;
        for _ in 0..2 {
            let next = self.read_config()?.uid;
            if next == uid {
                return Ok(uid);
            }
            uid = next;
        }
        Err(Cause::UnexpectedReply(format!(
            "the bootloader reported a different UID in each reply, last {}",
            hex(&uid)
        )))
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
        let rejected = self.program(address, data, &mut |done| {
            report(Event::Writing { done, total });
        })?;
        if let Some(reply) = rejected {
            return Err(unexpected(PROGRAM, &reply));
        }
        if let Some(offset) = self.verify(address, data, &mut |done| {
            report(Event::Verifying { done, total });
        })? {
            return Err(Cause::Mismatch {
                address: address + offset,
            });
        }
        Ok(())
    }

    /// Returns the offset of the first packet that differs from flash, if any.
    fn verify(
        &mut self,
        address: usize,
        data: &[u8],
        progress: &mut dyn FnMut(usize),
    ) -> Result<Option<usize>, Cause> {
        for (offset, part) in chunks(data) {
            let reply = self.send_data(VERIFY, address + offset, part)?;
            if reply[4] != 0 {
                return Ok(Some(offset));
            }
            progress(offset + part.len());
        }
        Ok(None)
    }

    /// Programs `data` without verification, reporting the number of bytes sent. If the bootloader
    /// rejects a packet, returns the bootloader's reply.
    fn program(
        &mut self,
        address: usize,
        data: &[u8],
        progress: &mut dyn FnMut(usize),
    ) -> Result<Option<Vec<u8>>, Cause> {
        self.send_all(PROGRAM, address, data, progress)
    }

    fn send_all(
        &mut self,
        command: u8,
        address: usize,
        data: &[u8],
        progress: &mut dyn FnMut(usize),
    ) -> Result<Option<Vec<u8>>, Cause> {
        for (offset, part) in chunks(data) {
            let reply = self.send_data(command, address + offset, part)?;
            if reply[4] != 0 {
                return Ok(Some(reply));
            }
            progress(offset + part.len());
        }
        Ok(None)
    }

    /// Erases data flash and writes `data_flash`. Verifies the contents immediately if
    /// `reads_flash` is set; otherwise returns them to be verified after the firmware starts.
    fn write_data_flash(
        &mut self,
        data_flash: &DataFlash,
        reads_flash: bool,
    ) -> Result<Option<Vec<u8>>, Cause> {
        let expected = match data_flash {
            DataFlash::Keep => return Ok(None),
            DataFlash::Erase => vec![0; DATA_FLASH_SIZE],
            DataFlash::Write(data) => data.clone(),
        };
        // The bootloader returns the status of the last erased page.
        let reply = self.transfer(DATA_ERASE, &[(DATA_FLASH_SIZE / 1024) as u8], ERASE_TIMEOUT)?;
        if reply[4] != 0 {
            return Err(unexpected(DATA_ERASE, &reply));
        }
        // Erased flash already reads as 0x00.
        if expected.iter().any(|&byte| byte != 0)
            && let Some(reply) = self.send_all(DATA_WRITE, DATA_FLASH, &expected, &mut |_| {})?
        {
            return Err(unexpected(DATA_WRITE, &reply));
        }
        if !reads_flash {
            return Ok(Some(expected));
        }
        if let Some(offset) = self.verify(DATA_FLASH, &expected, &mut |_| {})? {
            return Err(Cause::DataFlashMismatch {
                address: DATA_FLASH + offset,
            });
        }
        Ok(None)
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
