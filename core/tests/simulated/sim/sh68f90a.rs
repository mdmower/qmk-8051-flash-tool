// SPDX-License-Identifier: GPL-3.0-or-later

//! An SH68F90A keyboard with the Sinowealth bootloader. Bootloader behavior is based on
//! disassembly. Requests that violate the protocol fail the test, even if a real keyboard would
//! ignore them.

use std::time::Duration;

use flash_core::image::sh68f90a::{FIRMWARE_SIZE, FLASH_SIZE, MARKER};
use flash_core::protocol::sinowealth::BOOTLOADER_ID;
use flash_core::{HidChannel, UsbId};

use super::{Reply, Request, program};

const PAGE: usize = 2048;
const SECTOR: usize = 512;
const PAGE_REPORT_LEN: usize = 2 + PAGE;
const LJMP: u8 = 0x02;
/// Minimum delay between an erase and the next request. Matches the wait used for real
/// keyboards, which finish erasing in about 0.2 seconds.
const ERASE_TIME: Duration = Duration::from_secs(2);

#[derive(Debug)]
pub struct Sh68f90a {
    /// Flash as the MCU sees it, with the bootloader's jump at address 0.
    pub flash: Vec<u8>,
    /// Runnable firmware and its USB ID. The keyboard does not appear on USB if flash contains any
    /// other enabled firmware.
    pub firmware: Vec<(Vec<u8>, UsbId)>,
    pub corrupt_address: Option<usize>,
    pub power_failing: bool,
    mode: Mode,
    busy_until: Duration,
}

#[derive(Debug)]
enum Mode {
    Nothing,
    Firmware(UsbId),
    Bootloader {
        /// Before this is set, every read returns the bootloader's first page.
        reads_enabled: bool,
        read_address: usize,
        write_address: usize,
    },
}

const BOOTLOADER_STARTED: Mode = Mode::Bootloader {
    reads_enabled: false,
    read_address: 0,
    write_address: 0,
};

impl Sh68f90a {
    /// Creates a keyboard that runs `firmware`.
    pub fn new(firmware: &[u8], id: UsbId, bootloader: &[u8]) -> Self {
        let mut flash = vec![0; FLASH_SIZE];
        flash[..FIRMWARE_SIZE].copy_from_slice(firmware);
        flash[FIRMWARE_SIZE..].copy_from_slice(bootloader);
        flash.copy_within(1..3, MARKER + 1);
        flash[MARKER] = LJMP;
        flash[..3].copy_from_slice(&BOOTLOADER_RESET_JUMP);
        Self {
            flash,
            firmware: vec![(firmware.to_vec(), id)],
            corrupt_address: None,
            power_failing: false,
            mode: Mode::Nothing,
            busy_until: Duration::ZERO,
        }
    }

    pub fn usb_id(&self) -> Option<UsbId> {
        match self.mode {
            Mode::Nothing => None,
            Mode::Firmware(id) => Some(id),
            Mode::Bootloader { .. } => Some(BOOTLOADER_ID),
        }
    }

    /// Both firmware and bootloader modes expose the Sinowealth feature-report interface.
    pub fn hid_channel(&self) -> Option<HidChannel> {
        match self.mode {
            Mode::Nothing => None,
            Mode::Firmware(_) | Mode::Bootloader { .. } => Some(HidChannel::Sinowealth),
        }
    }

    /// Flash as the bootloader returns it, with the firmware's own jump at address 0.
    pub fn backup_form(&self) -> Vec<u8> {
        let mut flash = self.flash.clone();
        flash[0] = LJMP;
        flash.copy_within(MARKER + 1..MARKER + 3, 1);
        flash[MARKER..FIRMWARE_SIZE].fill(0);
        flash
    }

    /// The bootloader only starts the firmware if the marker is present. If the first sector is
    /// erased, the MCU runs through the empty flash until it reaches the bootloader.
    pub fn power_up(&mut self) {
        self.busy_until = Duration::ZERO;
        let starts_bootloader = self.flash[..3] == BOOTLOADER_RESET_JUMP
            || self.flash[..FIRMWARE_SIZE].iter().all(|&byte| byte == 0);
        self.mode = if !starts_bootloader {
            Mode::Nothing
        } else if self.flash[MARKER] != LJMP {
            BOOTLOADER_STARTED
        } else {
            let flash = self.backup_form();
            let running = self
                .firmware
                .iter()
                .find(|(firmware, _)| flash.starts_with(firmware));
            match running {
                Some(&(_, id)) => Mode::Firmware(id),
                None => Mode::Nothing,
            }
        };
    }

    pub fn request(&mut self, request: &Request, now: Duration) -> Reply {
        assert!(now >= self.busy_until, "sent too early");
        match (&mut self.mode, request) {
            (Mode::Firmware(_), Request::SetFeature(report)) => {
                assert_eq!(report[..], [5, 0x75, 0, 0, 0, 0]);
                self.mode = BOOTLOADER_STARTED;
                Reply::interrupted()
            }
            (Mode::Bootloader { .. }, Request::SetFeature(report)) => {
                if report[0] == 5 {
                    assert_eq!(report.len(), 6);
                    return self.command(report[1], &report[2..], now);
                }
                assert_eq!(
                    (report.len(), &report[..2]),
                    (PAGE_REPORT_LEN, &[6, 0x77][..])
                );
                self.write_page(&report[2..]);
                Reply::done()
            }
            (
                Mode::Bootloader {
                    reads_enabled,
                    read_address,
                    ..
                },
                Request::GetFeature {
                    report_id: 6,
                    len: PAGE_REPORT_LEN,
                },
            ) => {
                let address = if *reads_enabled {
                    *read_address
                } else {
                    FIRMWARE_SIZE
                };
                *read_address += PAGE;
                let mut reply = vec![6, 0x72];
                reply.extend_from_slice(&self.backup_form()[address..address + PAGE]);
                Reply::data(reply)
            }
            _ => panic!("unexpected {request:02X?}"),
        }
    }

    fn command(&mut self, command: u8, parameters: &[u8], now: Duration) -> Reply {
        let Mode::Bootloader {
            reads_enabled,
            read_address,
            write_address,
        } = &mut self.mode
        else {
            unreachable!("only the bootloader receives commands");
        };
        let address = usize::from(u16::from_le_bytes([parameters[0], parameters[1]]));
        assert_eq!(parameters[2..], [0, 0], "unused bytes");
        assert!(
            matches!(command, 0x52 | 0x57) || address == 0,
            "command {command:02X} with an address"
        );
        assert_eq!(address % PAGE, 0);
        match command {
            0x55 => {
                *reads_enabled = true;
                self.program(MARKER, &[LJMP]);
            }
            0x52 => *read_address = address,
            0x57 => *write_address = address,
            0x45 => {
                *reads_enabled = true;
                self.erase_firmware();
                self.busy_until = now + ERASE_TIME;
            }
            0x5A => {
                self.power_up();
                return Reply::interrupted();
            }
            _ => panic!("unknown command {command:02X}"),
        }
        Reply::done()
    }

    /// Sectors are erased from the highest address down, so the marker is erased first.
    fn erase_firmware(&mut self) {
        if self.power_failing {
            let half = FIRMWARE_SIZE / SECTOR / 2 * SECTOR;
            self.flash[half..FIRMWARE_SIZE].fill(0);
        } else {
            self.flash[..FIRMWARE_SIZE].fill(0);
            self.program(0, &BOOTLOADER_RESET_JUMP);
        }
    }

    fn write_page(&mut self, page: &[u8]) {
        let Mode::Bootloader { write_address, .. } = &mut self.mode else {
            unreachable!("only the bootloader receives pages");
        };
        let address = *write_address;
        *write_address += PAGE;
        assert!(address < FIRMWARE_SIZE, "write to the bootloader");
        if address == 0 {
            self.program(MARKER + 1, &page[1..3]);
            self.program(3, &page[3..]);
        } else {
            self.program(address, page);
        }
    }

    fn program(&mut self, address: usize, data: &[u8]) {
        program(&mut self.flash, address, data, self.power_failing);
        if let Some(corrupt) = self.corrupt_address
            && (address..address + data.len()).contains(&corrupt)
        {
            self.flash[corrupt] ^= 0x01;
            self.corrupt_address = None;
        }
    }
}

const BOOTLOADER_RESET_JUMP: [u8; 3] = [LJMP, 0xF0, 0x00];
