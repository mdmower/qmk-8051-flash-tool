// SPDX-License-Identifier: GPL-3.0-or-later

use flash_core::image::Format;
use flash_core::release::FirmwareFileError;
use flash_core::{Firmware, FirmwareFile, Release};

use crate::images::{
    ch555_qmk, ch555_stock, filler, intel_hex, k580_release, keyboard, sh68f90a_firmware, zip,
};

fn k580(len: usize) -> Vec<u8> {
    ch555_qmk(keyboard("k580").qmk_id, len)
}

fn open(zip: &[u8]) -> Result<Release, FirmwareFileError> {
    match FirmwareFile::parse(zip, "release.zip")? {
        FirmwareFile::Release(release) => Ok(release),
        FirmwareFile::Image(_) => panic!("not opened as a zip"),
    }
}

#[test]
fn lists_the_keymaps_in_a_zip() {
    let release = open(&k580_release(&k580(0x2000), &k580(0x3000))).unwrap();
    let names: Vec<_> = release.keymaps.iter().map(|keymap| &keymap.name).collect();
    assert_eq!(names, ["default", "via"]);
    let expected = Firmware::parse(&k580(0x3000), Format::Binary).unwrap();
    let via = &release.keymap("via").unwrap().firmware;
    assert_eq!(via.image(), expected.image());
    let definition = release.via_definition.unwrap();
    assert_eq!(definition.file_name, "redragon_k580_via.json");
    assert_eq!(definition.contents, b"{}");
}

#[test]
fn reads_hex_files_for_keyboards_with_an_underscore() {
    let image = sh68f90a_firmware(keyboard("k686_pro").qmk_id, 0x8000);
    let zip = zip(&[("redragon_k686_pro_via.hex", &intel_hex(&image))]);
    let release = open(&zip).unwrap();
    assert_eq!(release.keymaps[0].name, "via");
    assert_eq!(
        release.keymaps[0].firmware.keyboards(),
        [keyboard("k686_pro")]
    );
    assert!(release.via_definition.is_none());
}

#[test]
fn rejects_zips_without_usable_firmware() {
    let error = open(&zip(&[("readme.txt", b"text")])).unwrap_err();
    assert!(matches!(error, FirmwareFileError::NoFirmware), "{error}");

    let bad = zip(&[("a.bin", &k580(0x2000)), ("b.bin", &filler(0x2000, 3))]);
    let error = open(&bad).unwrap_err();
    assert!(error.to_string().starts_with("b.bin: "), "{error}");

    let mut damaged = k580_release(&k580(0x2000), &k580(0x3000));
    damaged.truncate(damaged.len() / 2);
    let error = open(&damaged).unwrap_err();
    assert!(matches!(error, FirmwareFileError::Zip(_)), "{error}");
}

#[test]
fn rejects_zips_with_conflicting_images() {
    let duplicate = zip(&[
        ("redragon_k580_via.bin", &k580(0x2000)),
        ("via.bin", &k580(0x3000)),
    ]);
    let error = open(&duplicate).unwrap_err();
    assert!(
        matches!(&error, FirmwareFileError::DuplicateKeymap(name) if name == "via"),
        "{error}"
    );

    let k556 = ch555_qmk(keyboard("k556").qmk_id, 0x2000);
    let mixed = zip(&[
        ("redragon_k580_via.bin", &k580(0x2000)),
        ("redragon_k556_via.bin", &k556),
    ]);
    let error = open(&mixed).unwrap_err();
    assert!(
        matches!(error, FirmwareFileError::SeveralKeyboards),
        "{error}"
    );
}

#[test]
fn opens_single_images() {
    for (name, data) in [
        ("image.bin", k580(0x2000)),
        ("backup.bin", ch555_stock()),
        (
            "IMAGE.HEX",
            intel_hex(&sh68f90a_firmware(keyboard("k668").qmk_id, 0x8000)),
        ),
    ] {
        let file = FirmwareFile::parse(&data, name).unwrap();
        assert!(matches!(file, FirmwareFile::Image(_)), "{name}");
    }
}
