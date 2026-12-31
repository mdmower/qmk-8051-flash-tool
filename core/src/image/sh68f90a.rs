// SPDX-License-Identifier: GPL-3.0-or-later

use md5::{Digest, Md5};

use super::{Format, ImageError, Kind, LJMP, be16, find, hex, usb_ids_in};
use crate::host::UsbId;

/// Size of the firmware region. The bootloader starts at this address.
pub const FIRMWARE_SIZE: usize = 0xF000;
pub const FLASH_SIZE: usize = 0x10000;
/// Address where the bootloader stores an `LJMP` opcode (marking the firmware as complete)
/// along with the firmware's reset vector. Because the bootloader keeps its own jump at address
/// 0, it reports these five bytes as 0 and reports the firmware's jump as the first three bytes
/// of flash.
pub const MARKER: usize = 0xEFFB;

/// `clr EA` and `mov SP,#0x70`, the first instructions of the bootloader.
pub(crate) const BOOTLOADER_PROLOGUE: [u8; 5] = [0xC2, 0xAF, 0x75, 0x81, 0x70];
/// `clr EA`, `mov B,#0xA5`, `mov A,#0x5A`, and `ljmp 0xFF00`: the sequence that starts the
/// bootloader.
const BOOTLOADER_JUMP: [u8; 10] = [0xC2, 0xAF, 0x75, 0xF0, 0xA5, 0x74, 0x5A, 0x02, 0xFF, 0x00];
/// Instructions in these ranges fail if they access external RAM. QMK fills them with the MCU
/// reset opcode.
const RESERVED: [u8; 24] = [0xA5; 24];
const FIRST_RESERVED: usize = 0x10F0;
const RESERVED_STEP: usize = 0x2000;

/// MD5 hashes of Sinowealth bootloaders known to appear on SH68F90A keyboards.
const KNOWN_BOOTLOADERS: [[u8; 16]; 3] = [
    0x3e0ebd0c440af5236d7ff8872343f85d_u128.to_be_bytes(),
    0x2d169670eae0d36eae8188562c1f66e8_u128.to_be_bytes(),
    0xcfc8661da8c9d7e351b36c0a763426aa_u128.to_be_bytes(),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    kind: Kind,
    firmware: Vec<u8>,
    usb_ids: Vec<UsbId>,
    has_known_bootloader: bool,
}

impl Image {
    pub fn parse(bytes: &[u8], format: Format) -> Result<Self, ImageError> {
        let mut flash = match format {
            Format::Binary => {
                if bytes.len() > FIRMWARE_SIZE && bytes.len() != FLASH_SIZE {
                    return Err(ImageError::Size(bytes.len()));
                }
                bytes.to_vec()
            }
            Format::IntelHex => hex::parse(bytes, FLASH_SIZE)?,
        };
        if flash.len() <= FIRMWARE_SIZE {
            flash.resize(FIRMWARE_SIZE, 0);
        } else {
            flash.resize(FLASH_SIZE, 0);
        }
        let (firmware, bootloader) = flash.split_at(FIRMWARE_SIZE);
        let kind = if bootloader.is_empty() {
            Kind::Firmware
        } else if bootloader.starts_with(&BOOTLOADER_PROLOGUE) {
            Kind::Backup
        } else {
            return Err(ImageError::OutsideFlash);
        };
        let has_known_bootloader = is_known_bootloader(bootloader);
        check_firmware(firmware, has_known_bootloader)?;
        Ok(Self {
            kind,
            firmware: firmware.to_vec(),
            usb_ids: usb_ids_in(firmware),
            has_known_bootloader,
        })
    }

    /// Returns a copy of this image with `firmware` as its firmware region, or an error if the new
    /// contents are not flashable.
    pub(crate) fn with_firmware(&self, firmware: Vec<u8>) -> Result<Self, ImageError> {
        if firmware.len() != FIRMWARE_SIZE {
            return Err(ImageError::Size(firmware.len()));
        }
        check_firmware(&firmware, self.has_known_bootloader)?;
        Ok(Self {
            usb_ids: usb_ids_in(&firmware),
            firmware,
            ..self.clone()
        })
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    pub fn firmware(&self) -> &[u8] {
        &self.firmware
    }

    pub fn usb_ids(&self) -> &[UsbId] {
        &self.usb_ids
    }
}

fn is_known_bootloader(bootloader: &[u8]) -> bool {
    KNOWN_BOOTLOADERS.contains(&Md5::digest(bootloader).into())
}

fn check_firmware(firmware: &[u8], has_known_bootloader: bool) -> Result<(), ImageError> {
    if firmware[0] != LJMP {
        return Err(ImageError::NoResetJump);
    }
    let entry = be16(&firmware[1..]);
    if usize::from(entry) == FIRMWARE_SIZE && firmware[MARKER] == LJMP {
        return Err(ImageError::FlashLayout);
    }
    if usize::from(entry) >= MARKER {
        return Err(ImageError::ResetTarget(entry));
    }
    // The bootloader preserves its own jump at 0x0000-0x0002, so jumping into that range re-enters
    // the bootloader instead of starting the firmware.
    if usize::from(entry) < 3 {
        return Err(ImageError::ResetLoop(entry));
    }
    if firmware[MARKER..].iter().any(|&byte| byte != 0) {
        return Err(ImageError::MarkerInUse);
    }
    if find(firmware, &BOOTLOADER_JUMP).is_none() {
        return Err(ImageError::NoBootloaderEntry);
    }
    // Ranges where stock firmware may store data; skipped when validating a backup with a known
    // bootloader.
    if !has_known_bootloader {
        for address in (FIRST_RESERVED..FIRMWARE_SIZE).step_by(RESERVED_STEP) {
            if !firmware[address..].starts_with(&RESERVED) {
                return Err(ImageError::ReservedRange(address as u16));
            }
            // These ranges hold a reset opcode that restarts the MCU and re-enters the bootloader.
            if (address..address + RESERVED.len()).contains(&usize::from(entry)) {
                return Err(ImageError::ResetLoop(entry));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_data_in_reserved_ranges_behind_a_known_bootloader() {
        let mut firmware = vec![0; FIRMWARE_SIZE];
        firmware[..3].copy_from_slice(&[LJMP, 0x01, 0x00]);
        firmware[0x0100..0x010A].copy_from_slice(&BOOTLOADER_JUMP);
        assert_eq!(check_firmware(&firmware, true), Ok(()));
        assert_eq!(
            check_firmware(&firmware, false),
            Err(ImageError::ReservedRange(0x10F0))
        );
    }
}
