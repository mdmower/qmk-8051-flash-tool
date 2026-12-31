// SPDX-License-Identifier: GPL-3.0-or-later

use flash_core::Firmware;
use flash_core::image::sh68f90a::{FIRMWARE_SIZE, MARKER};
use flash_core::image::{Format, ImageError, Kind, ch555, sh68f90a};

use crate::images::{
    ch555_qmk, ch555_stock, intel_hex, keyboard, sh68f90a_firmware, sinowealth_bootloader,
};

fn changed(mut image: Vec<u8>, address: usize, data: &[u8]) -> Vec<u8> {
    image[address..address + data.len()].copy_from_slice(data);
    image
}

fn ch555_cases() -> Vec<(&'static str, Vec<u8>, Option<ImageError>)> {
    let image = || ch555_qmk(keyboard("k580").qmk_id, 0x3001);
    let mut no_bootloader_call = image();
    no_bootloader_call[0x0100] = 0xFF;
    vec![
        ("firmware", image(), None),
        ("backup", ch555_stock(), None),
        (
            "largest image",
            ch555_qmk(keyboard("k580").qmk_id, 0xF000),
            None,
        ),
        (
            "backup without a jump",
            changed(ch555_stock(), 0, &[0, 0]),
            Some(ImageError::NoResetJump),
        ),
        ("empty", Vec::new(), Some(ImageError::Size(0))),
        (
            "too large",
            vec![0x02; 0xF001],
            Some(ImageError::Size(0xF001)),
        ),
        (
            "no jump",
            changed(image(), 0, &[0x00]),
            Some(ImageError::NoResetJump),
        ),
        (
            "interrupt vector outside the image",
            changed(image(), 0x0B, &[0x02, 0x30, 0x01]),
            Some(ImageError::InterruptVector(0x0B)),
        ),
        (
            "interrupt vector with RETI",
            changed(image(), 0x5B, &[0x32]),
            None,
        ),
        (
            "no call of the bootloader",
            no_bootloader_call.clone(),
            Some(ImageError::NoBootloaderEntry),
        ),
        (
            "full flash with a QMK ID and no call of the bootloader",
            full_flash(&no_bootloader_call),
            Some(ImageError::NoBootloaderEntry),
        ),
        ("full flash with a QMK ID", full_flash(&image()), None),
        (
            "backup without a boot marker",
            changed(ch555_stock(), 0x27C0, &[0]),
            Some(ImageError::NoBootMarker),
        ),
        (
            "backup without the Evision bootloader",
            changed(ch555_stock(), 0x10E0, &[0]),
            Some(ImageError::NoBootloader),
        ),
    ]
}

/// Zero-pads a CH555 image out to the full 64 KB flash size.
fn full_flash(image: &[u8]) -> Vec<u8> {
    let mut flash = image.to_vec();
    flash.resize(ch555::FLASH_SIZE, 0);
    flash
}

fn sh68f90a_cases() -> Vec<(&'static str, Vec<u8>, Option<ImageError>)> {
    let image = || sh68f90a_firmware(keyboard("k668").qmk_id, 0xD800);
    let backup = || [image(), sinowealth_bootloader()].concat();
    let mut no_bootloader_jump = image();
    no_bootloader_jump[0x0100] = 0xFF;
    vec![
        ("firmware", image(), None),
        ("backup", backup(), None),
        (
            "firmware without its padding",
            image()[..0xD800].to_vec(),
            None,
        ),
        ("empty", Vec::new(), Some(ImageError::NoResetJump)),
        (
            "too large",
            vec![0x02; FIRMWARE_SIZE + 1],
            Some(ImageError::Size(FIRMWARE_SIZE + 1)),
        ),
        (
            "no bootloader at 0xF000",
            changed(backup(), FIRMWARE_SIZE, &[0xFF]),
            Some(ImageError::OutsideFlash),
        ),
        (
            "flash as a programmer reads it",
            changed(
                changed(image(), 0, &[0x02, 0xF0, 0x00]),
                MARKER,
                &[0x02, 0x01, 0x00],
            ),
            Some(ImageError::FlashLayout),
        ),
        (
            "jump outside the firmware",
            changed(image(), 0, &[0x02, 0xEF, 0xFB]),
            Some(ImageError::ResetTarget(0xEFFB)),
        ),
        (
            "jump to the bootloader's own jump",
            changed(image(), 0, &[0x02, 0x00, 0x02]),
            Some(ImageError::ResetLoop(0x0002)),
        ),
        (
            "jump into a reserved range",
            changed(image(), 0, &[0x02, 0x51, 0x07]),
            Some(ImageError::ResetLoop(0x5107)),
        ),
        (
            "jump past the bootloader's own jump",
            changed(image(), 0, &[0x02, 0x00, 0x03]),
            None,
        ),
        (
            "data at the marker",
            changed(image(), FIRMWARE_SIZE - 1, &[0x01]),
            Some(ImageError::MarkerInUse),
        ),
        (
            "no jump to the bootloader",
            no_bootloader_jump,
            Some(ImageError::NoBootloaderEntry),
        ),
        (
            "data in a reserved range",
            changed(image(), 0xD107, &[0x00]),
            Some(ImageError::ReservedRange(0xD0F0)),
        ),
        (
            "backup with an unknown bootloader and data in a reserved range",
            changed(backup(), 0x10F0, &[0x00]),
            Some(ImageError::ReservedRange(0x10F0)),
        ),
    ]
}

#[test]
fn checks_ch555_images() {
    for (name, bytes, error) in ch555_cases() {
        assert_eq!(ch555::Image::parse(&bytes).err(), error, "{name}");
    }
    for len in 0..0x100 {
        let _ = ch555::Image::parse(&vec![0x02; len]);
    }
}

#[test]
fn checks_every_ch555_interrupt_vector() {
    let image = ch555_qmk(keyboard("k580").qmk_id, 0x3000);
    let vectors = [
        0x03, 0x0B, 0x13, 0x1B, 0x23, 0x2B, 0x33, 0x3B, 0x43, 0x4B, 0x53, 0x5B,
    ];
    for vector in vectors {
        for invalid in [[0xFF, 0x01, 0x00], [0x02, 0x30, 0x00]] {
            let image = changed(image.clone(), vector.into(), &invalid);
            let error = ch555::Image::parse(&image).err();
            assert_eq!(error, Some(ImageError::InterruptVector(vector)));
        }
    }
}

#[test]
fn accepts_every_jump_at_the_ch555_reset_vector() {
    let image = ch555_qmk(keyboard("k580").qmk_id, 0x3000);
    let ajmp = (0..8).map(|page| page << 5 | 0x01);
    let jumps: Vec<u8> = ajmp.chain([0x02, 0x80]).collect();
    for opcode in 0..=0xFF {
        let image = ch555::Image::parse(&changed(image.clone(), 0, &[opcode]));
        let expected = (!jumps.contains(&opcode)).then_some(ImageError::NoResetJump);
        assert_eq!(image.err(), expected, "{opcode:02X}");
    }
}

#[test]
fn checks_sh68f90a_images() {
    for (name, bytes, error) in sh68f90a_cases() {
        let image = sh68f90a::Image::parse(&bytes, Format::Binary);
        assert_eq!(image.err(), error, "{name}");
    }
}

#[test]
fn checks_every_sh68f90a_reserved_range() {
    let image = sh68f90a_firmware(keyboard("k668").qmk_id, 0xE000);
    for range in [0x10F0, 0x30F0, 0x50F0, 0x70F0, 0x90F0, 0xB0F0, 0xD0F0] {
        for address in range..range + 24 {
            let image = changed(image.clone(), address.into(), &[0x00]);
            let error = sh68f90a::Image::parse(&image, Format::Binary).err();
            assert_eq!(error, Some(ImageError::ReservedRange(range)));
        }
    }
}

#[test]
fn reads_hex_and_binary_files_alike() {
    let id = keyboard("k668").qmk_id;
    let firmware = sh68f90a_firmware(id, 0xD800);
    let binary = sh68f90a::Image::parse(&firmware, Format::Binary).unwrap();
    let hex = sh68f90a::Image::parse(&intel_hex(&firmware), Format::IntelHex).unwrap();
    assert!(binary == hex);
    assert_eq!(hex.kind(), Kind::Firmware);
    assert_eq!(hex.usb_ids(), [id]);
    assert_eq!(Format::from_file_name("A.HEX"), Format::IntelHex);
    assert_eq!(Format::from_file_name("a.bin"), Format::Binary);
}

#[test]
fn pads_hex_files_that_end_in_the_bootloader() {
    let backup = [
        sh68f90a_firmware(keyboard("k668").qmk_id, 0xD800),
        sinowealth_bootloader(),
    ]
    .concat();
    let hex = intel_hex(&backup[..0xF800]);
    let firmware = Firmware::parse(&hex, Format::IntelHex).unwrap();
    assert_eq!(firmware.kind(), Kind::Backup);
}

#[test]
fn checks_ch555_stock_backups() {
    let check = ch555::check_stock_backup;
    assert_eq!(check(&ch555_stock()), Ok(()));
    assert_eq!(check(&ch555_stock()[1..]), Err(ImageError::Size(0xFFFF)));
    assert_eq!(
        check(&changed(ch555_stock(), 0x27C0, &[0])),
        Err(ImageError::NoBootMarker)
    );
    assert_eq!(
        check(&changed(ch555_stock(), 0x10E0, &[0])),
        Err(ImageError::NoBootloader)
    );
}
