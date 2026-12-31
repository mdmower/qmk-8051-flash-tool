// SPDX-License-Identifier: GPL-3.0-or-later

use super::{ImageError, Kind, LJMP, be16, find, usb_ids_in};
use crate::host::UsbId;
use crate::keyboard::{KEYBOARDS, Mcu};

/// Size of the firmware region. Data flash starts at this address, with the WCH bootloader
/// above it.
pub const CODE_SIZE: usize = 0xF000;
/// Size of CH555 data flash, where QMK stores lighting and other keyboard settings. The
/// bootloader's ERASE command leaves it untouched; it has separate erase and write commands.
pub const DATA_FLASH_SIZE: usize = 0x400;
/// Size of a QMK backup: the firmware region plus data flash. The WCH bootloader above data flash
/// cannot be read.
pub const BACKUP_SIZE: usize = CODE_SIZE + DATA_FLASH_SIZE;
pub const FLASH_SIZE: usize = 0x10000;
pub const PAGE: usize = 64;

const RETI: u8 = 0x32;
/// `clr P1.5` and `lcall 0xF400`. The WCH bootloader only stays in USB mode while P1.5 is low.
const BOOTLOADER_CALL: [u8; 5] = [0xC2, 0x95, 0x12, 0xF4, 0x00];

/// The Evision bootloader lives below this address. It only starts the stock firmware if the
/// boot marker is present.
const EVISION_END: usize = 0x2800;
const BOOT_MARKER_ADDRESS: usize = 0x27C0;
const BOOT_MARKER: [u8; 4] = [0xAA, 0x55, 0x33, 0xCC];
/// The bootloader's USB ID (`0c45:7687`) as stored in its device descriptor.
const EVISION_ID: [u8; 4] = [0x45, 0x0C, 0x87, 0x76];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    kind: Kind,
    data: Vec<u8>,
    usb_ids: Vec<UsbId>,
    /// Data flash contents; only present in backups.
    data_flash: Option<Vec<u8>>,
}

impl Image {
    /// Parses and validates a QMK image, a QMK backup, or a full-flash backup. A QMK image must be
    /// linked at address 0 and be able to invoke the WCH bootloader so the keyboard can still be
    /// reflashed later.
    pub fn parse(bytes: &[u8]) -> Result<Self, ImageError> {
        let kind = match bytes.len() {
            FLASH_SIZE => {
                if !is_jump(bytes[0]) {
                    return Err(ImageError::NoResetJump);
                }
                // Full-flash images with a QMK USB ID contain QMK firmware; all others are stock
                // backups, which rely on the Evision bootloader to start the stock firmware.
                if has_qmk_id(&bytes[..CODE_SIZE]) {
                    check_firmware(&bytes[..CODE_SIZE])?;
                } else {
                    check_stock_backup(bytes)?;
                }
                Kind::Backup
            }
            BACKUP_SIZE => {
                check_firmware(&bytes[..CODE_SIZE])?;
                Kind::Backup
            }
            _ => {
                check_firmware(bytes)?;
                Kind::Firmware
            }
        };
        let mut data = bytes[..bytes.len().min(CODE_SIZE)].to_vec();
        data.resize(data.len().next_multiple_of(PAGE), 0);
        let usb_ids = usb_ids_in(&data);
        let data_flash = bytes.get(CODE_SIZE..BACKUP_SIZE).map(<[u8]>::to_vec);
        Ok(Self {
            kind,
            data,
            usb_ids,
            data_flash,
        })
    }

    /// Returns a copy of this image with `data` as its firmware region, or an error if the new
    /// contents are not flashable.
    pub(crate) fn with_data(&self, data: Vec<u8>) -> Result<Self, ImageError> {
        if data.len() > CODE_SIZE || !data.len().is_multiple_of(PAGE) {
            return Err(ImageError::Size(data.len()));
        }
        check_firmware(&data)?;
        Ok(Self {
            usb_ids: usb_ids_in(&data),
            data,
            ..self.clone()
        })
    }

    /// Returns a copy of this image with `data_flash` replacing its data flash contents (or cleared
    /// if `None`).
    pub(crate) fn with_data_flash(&self, data_flash: Option<&[u8]>) -> Self {
        Self {
            data_flash: data_flash.map(<[u8]>::to_vec),
            ..self.clone()
        }
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }

    pub fn data_flash(&self) -> Option<&[u8]> {
        self.data_flash.as_deref()
    }

    pub fn usb_ids(&self) -> &[UsbId] {
        &self.usb_ids
    }
}

fn has_qmk_id(firmware: &[u8]) -> bool {
    usb_ids_in(firmware).iter().any(|&id| {
        KEYBOARDS
            .iter()
            .any(|keyboard| keyboard.mcu == Mcu::Ch555 && keyboard.qmk_id == id)
    })
}

fn is_jump(opcode: u8) -> bool {
    const SJMP: u8 = 0x80;
    let is_ajmp = opcode & 0x1F == 0x01;
    opcode == LJMP || opcode == SJMP || is_ajmp
}

fn check_firmware(image: &[u8]) -> Result<(), ImageError> {
    if !(PAGE..=CODE_SIZE).contains(&image.len()) {
        return Err(ImageError::Size(image.len()));
    }
    if !is_jump(image[0]) {
        return Err(ImageError::NoResetJump);
    }
    for vector in (0x0003..0x005C).step_by(8) {
        let valid = match image.get(vector..vector + 3) {
            Some([RETI, ..]) => true,
            Some([LJMP, target @ ..]) => usize::from(be16(target)) < image.len(),
            _ => false,
        };
        if !valid {
            return Err(ImageError::InterruptVector(vector as u16));
        }
    }
    if find(image, &BOOTLOADER_CALL).is_none() {
        return Err(ImageError::NoBootloaderEntry);
    }
    Ok(())
}

/// Verifies that a backup contains both the Evision bootloader and its boot marker, which are
/// required to restore stock firmware.
pub fn check_stock_backup(flash: &[u8]) -> Result<(), ImageError> {
    if flash.len() != FLASH_SIZE {
        return Err(ImageError::Size(flash.len()));
    }
    if !flash[BOOT_MARKER_ADDRESS..].starts_with(&BOOT_MARKER) {
        return Err(ImageError::NoBootMarker);
    }
    if find(&flash[..EVISION_END], &EVISION_ID).is_none() {
        return Err(ImageError::NoBootloader);
    }
    Ok(())
}
