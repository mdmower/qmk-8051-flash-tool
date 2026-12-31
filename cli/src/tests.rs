// SPDX-License-Identifier: GPL-3.0-or-later

//! Tests CLI commands against the simulated keyboards from `flash-core`.

use std::fs;
use std::path::PathBuf;

use clap::{CommandFactory, Parser};
use flash_core::{DriverProblem, Event, UsbId};
use tempfile::TempDir;

use crate::Cli;
use crate::commands::{self, FlashOptions};
use crate::failure::Failure;
use crate::screen::Ui;
use images::{
    SettingsRecord, ch555_chip, ch555_qmk, ch555_running, ch555_stock, filler, intel_hex,
    k580_release, keyboard, put_ch555_slot, put_settings_slot, sh68f90a_firmware, sh68f90a_running,
};
use sim::ch555::RawRead;
use sim::{Chip, Fault, Request, World};

#[allow(dead_code)]
#[path = "../../core/tests/simulated/images.rs"]
mod images;
#[allow(dead_code)]
#[path = "../../core/tests/simulated/sim/mod.rs"]
mod sim;

#[derive(Default)]
struct FakeUi {
    world: World,
    declines: bool,
    /// Moves the keyboard to this port while the prompt is open.
    moves_to: Option<&'static str>,
    lines: Vec<String>,
    questions: Vec<String>,
    /// Cuts power at the given request number after each erase.
    fault: Option<(usize, Fault)>,
    /// If set, attaches this keyboard on port 1-2 when prompted to press Fn+Esc.
    second_keyboard: Option<Chip>,
    retries: usize,
}

impl FakeUi {
    fn new(world: &World) -> Self {
        Self {
            world: world.clone(),
            ..Self::default()
        }
    }

    fn output(&self) -> String {
        self.lines.join("\n")
    }
}

impl Ui for FakeUi {
    fn line(&mut self, text: &str) {
        self.lines.push(text.to_owned());
    }

    fn confirm(&mut self, question: &str) -> bool {
        self.questions.push(question.to_owned());
        if let Some(port) = self.moves_to.take() {
            self.world.replug_into(port);
        }
        !self.declines
    }

    fn ask_for_bootloader(&mut self) {
        self.world.press_fn_esc();
        if let Some(chip) = self.second_keyboard.take() {
            self.world.add("1-2", chip);
        }
    }

    fn bootloader_started(&mut self) {}

    fn event(&mut self, event: Event) {
        match event {
            Event::Replug => self.world.schedule_replug(0, "1-1"),
            Event::Erasing => {
                if let Some((request, fault)) = self.fault {
                    self.world.fail_at(request, fault);
                }
            }
            Event::Retrying { .. } => {
                self.retries += 1;
                self.world.clear_fault();
                self.world.replug();
            }
            _ => {}
        }
    }

    fn finish(&mut self) {}
}

struct Setup {
    folder: TempDir,
    world: World,
    ui: FakeUi,
}

impl Setup {
    fn new(world: World) -> Self {
        Self {
            folder: tempfile::tempdir().unwrap(),
            ui: FakeUi::new(&world),
            world,
        }
    }

    fn file(&self, name: &str, data: &[u8]) -> PathBuf {
        let path = self.folder.path().join(name);
        fs::write(&path, data).unwrap();
        path
    }

    fn options(&self, image: &[u8]) -> FlashOptions {
        FlashOptions {
            file: self.file("image.bin", image),
            keymap: None,
            keep_settings: false,
            settings: None,
            no_backup: false,
            yes: false,
            folder: self.folder.path().to_owned(),
            driver: None,
            program: "./qmk-8051-flash-cli".to_owned(),
        }
    }

    fn flash(&mut self, options: &FlashOptions) -> Result<(), Failure> {
        commands::flash(&mut self.world.clone(), options, &mut self.ui)
    }

    /// Returns the contents of all files starting with `prefix`, sorted by filename.
    fn saved(&self, prefix: &str) -> Vec<Vec<u8>> {
        let entries = fs::read_dir(self.folder.path()).unwrap();
        let mut paths: Vec<_> = entries.map(|entry| entry.unwrap().path()).collect();
        paths.sort();
        paths
            .iter()
            .filter(|path| {
                let name = path.file_name().unwrap().to_str().unwrap();
                name.starts_with(prefix)
            })
            .map(|path| fs::read(path).unwrap())
            .collect()
    }
}

fn id(target: &str) -> UsbId {
    keyboard(target).qmk_id
}

fn k580_image() -> Vec<u8> {
    ch555_qmk(id("k580"), 0x3000)
}

fn k580_with_stock_firmware() -> World {
    let mut chip = ch555_chip(false);
    chip.firmware.push((k580_image(), id("k580")));
    World::new(Chip::Ch555(chip))
}

fn k668_image(build_date: &str) -> Vec<u8> {
    let mut image = sh68f90a_firmware(id("k668"), 0x8000);
    let timestamp = format!("{build_date}-12:34:56");
    image[0x0400..0x0400 + timestamp.len()].copy_from_slice(timestamp.as_bytes());
    image
}

/// Creates a K668 running QMK with saved settings that can also run `new_image`.
fn k668_with_settings(new_image: &[u8]) -> World {
    let mut old = k668_image("2026-12-11");
    put_settings_slot(&mut old, 4, 0, 7);
    let world = sh68f90a_running(&old, id("k668"));
    // Exclude the store area, since it will hold settings after flashing.
    let code = new_image[..0xDE00].to_vec();
    world.sh68f90a().firmware.push((code, id("k668")));
    world
}

#[test]
fn arguments_are_consistent() {
    Cli::command().debug_assert();
    let parse = |arguments: &[&str]| Cli::try_parse_from(arguments).is_ok();
    assert!(parse(&["cli", "flash", "a.bin", "--keep-settings", "-y"]));
    assert!(parse(&["cli", "backup", "a.bin", "--log", "b.txt"]));
    assert!(!parse(&[
        "cli",
        "flash",
        "a.bin",
        "--keep-settings",
        "--settings",
        "b.bin"
    ]));
}

#[test]
fn first_install_saves_a_backup() {
    let mut setup = Setup::new(k580_with_stock_firmware());
    let options = setup.options(&k580_image());
    setup.flash(&options).unwrap();
    assert_eq!(setup.saved("k580_stock_"), [ch555_stock()]);
    assert_eq!(setup.world.usb_id(), Some(id("k580")));
    assert_eq!(setup.ui.questions.len(), 1);
    assert!(setup.ui.questions[0].contains("K580RGB"));
}

#[test]
fn asks_to_check_the_label_of_a_keyboard_running_stock_firmware() {
    let stock = sh68f90a_firmware(keyboard("k668").stock_id, 0x8000);
    let mut setup = Setup::new(sh68f90a_running(&stock, keyboard("k668").stock_id));
    setup.ui.declines = true;
    let options = setup.options(&k668_image("2026-12-19"));
    let failure = setup.flash(&options).unwrap_err();
    assert!(failure.canceled);
    assert_eq!(failure.to_string(), "Canceled");
    assert_eq!(setup.ui.questions.len(), 1);
    assert!(setup.ui.questions[0].contains("Check its label"));
}

#[test]
fn asks_before_installing_over_a_stock_backup_it_cannot_restore() {
    let mut stock = sh68f90a_firmware(keyboard("k668").stock_id, 0x8000);
    // Because the simulated bootloader is unknown, data in a reserved range makes the backup
    // impossible to restore.
    stock[0x10F0] = 0;
    let mut setup = Setup::new(sh68f90a_running(&stock, keyboard("k668").stock_id));
    setup.ui.declines = true;
    let before = setup.world.flash();
    let options = setup.options(&k668_image("2026-12-19"));
    assert!(setup.flash(&options).unwrap_err().canceled);
    assert!(setup.ui.output().contains("won't be able to restore"));
    assert_eq!(setup.ui.questions.len(), 1);
    assert_eq!(setup.saved("k668_stock_").len(), 1);
    assert!(setup.world.flash() == before);
}

#[test]
fn does_not_flash_a_keyboard_moved_during_the_question() {
    let mut setup = Setup::new(k580_with_stock_firmware());
    setup.ui.moves_to = Some("1-2");
    let options = FlashOptions {
        no_backup: true,
        ..setup.options(&k580_image())
    };
    let failure = setup.flash(&options).unwrap_err();
    assert_eq!(failure.message, flash_core::Cause::OtherPort.to_string());
    let help = failure.help.join("\n");
    assert!(
        help.starts_with("Nothing was written to the keyboard. To try again, run:"),
        "{help}"
    );
    assert!(help.contains(" flash '"), "{help}");
    assert_eq!(setup.world.flash(), ch555_stock());
}

/// Verifies that a POSIX shell parses the program and file name in the retry command back
/// unchanged.
#[cfg(unix)]
#[test]
fn quotes_the_program_and_file_in_the_retry_command() {
    let mut setup = Setup::new(k580_with_stock_firmware());
    setup.ui.moves_to = Some("1-2");
    let options = FlashOptions {
        file: setup.file("it's $HOME `id`.bin", &k580_image()),
        no_backup: true,
        program: "./renamed $tool".to_owned(),
        ..setup.options(&k580_image())
    };
    let failure = setup.flash(&options).unwrap_err();
    let help = failure.help.join("\n");
    let command = help.lines().last().unwrap().trim();
    let output = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("set -- {command}; printf '%s\\n%s' \"$1\" \"$3\""))
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("{}\n{}", options.program, options.file.to_string_lossy()),
        "{command}"
    );
}

#[test]
fn does_not_overwrite_an_earlier_backup() {
    let mut setup = Setup::new(k580_with_stock_firmware());
    setup.ui.declines = true;
    let options = setup.options(&k580_image());
    for _ in 0..3 {
        assert!(setup.flash(&options).unwrap_err().canceled);
    }
    assert_eq!(setup.saved("k580_stock_").len(), 3);
    assert_eq!(setup.world.flash(), ch555_stock());
}

#[test]
fn installs_without_a_backup_if_told_to() {
    let mut setup = Setup::new(k580_with_stock_firmware());
    let options = FlashOptions {
        no_backup: true,
        yes: true,
        ..setup.options(&k580_image())
    };
    setup.flash(&options).unwrap();
    assert!(setup.saved("k580_stock_").is_empty());
    assert!(setup.ui.questions.is_empty());
    assert_eq!(setup.world.usb_id(), Some(id("k580")));
}

#[test]
fn installs_a_keymap_from_a_release_zip() {
    let default = ch555_qmk(id("k580"), 0x2000);
    let mut setup = Setup::new(k580_with_stock_firmware());
    let options = setup.options(&k580_release(&default, &k580_image()));
    for keymap in [None, Some("macro")] {
        let options = FlashOptions {
            keymap: keymap.map(str::to_owned),
            ..setup.options(&k580_release(&default, &k580_image()))
        };
        let failure = setup.flash(&options).unwrap_err();
        assert!(failure.help[0].ends_with("--keymap: default, via"));
    }
    assert_eq!(setup.world.flash(), ch555_stock());

    let options = FlashOptions {
        keymap: Some("via".to_owned()),
        ..options
    };
    setup.flash(&options).unwrap();
    assert!(setup.world.flash().starts_with(&k580_image()));
}

#[test]
fn updates_from_qmk_after_fn_esc() {
    let old = ch555_qmk(id("k580"), 0x2000);
    let world = ch555_running(&old, id("k580"), false);
    world.ch555().firmware.push((k580_image(), id("k580")));
    let mut setup = Setup::new(world);
    let options = setup.options(&k580_image());
    setup.flash(&options).unwrap();
    assert!(setup.world.flash().starts_with(&k580_image()));
    assert!(setup.saved("k580_").is_empty());
}

#[test]
fn stops_before_the_backup_if_the_wch_driver_is_missing() {
    let mut setup = Setup::new(k580_with_stock_firmware());
    let options = FlashOptions {
        driver: Some(DriverProblem::NotInstalled),
        ..setup.options(&k580_image())
    };
    let failure = setup.flash(&options).unwrap_err();
    assert!(failure.message.contains("libusb-win32"));
    assert!(failure.help[0].contains("Zadig"));
    assert!(setup.ui.questions.is_empty());
    assert!(setup.saved("k580_stock_").is_empty());
    assert_eq!(setup.world.flash(), ch555_stock());
}

#[test]
fn stops_if_another_keyboard_connects_during_fn_esc() {
    let mut setup = Setup::new(ch555_running(&k580_image(), id("k580"), true));
    setup.ui.second_keyboard = Some(Chip::Ch555(ch555_chip(true)));
    let before = setup.world.flash();
    let options = FlashOptions {
        yes: true,
        ..setup.options(&k580_image())
    };
    let failure = setup.flash(&options).unwrap_err();
    assert!(failure.message.starts_with("Multiple keyboards found"));
    assert!(failure.help[0].starts_with("Nothing was written to the keyboard. To try again, run:"));
    assert!(setup.world.flash() == before);
}

#[test]
fn refuses_firmware_for_another_keyboard() {
    let world = ch555_running(&k580_image(), id("k580"), false);
    let mut setup = Setup::new(world);
    let before = setup.world.flash();
    for image in [
        ch555_qmk(id("k582"), 0x3000),
        sh68f90a_firmware(id("k668"), 0x8000),
        sh68f90a_firmware(keyboard("k668").stock_id, 0x8000),
        filler(0x3000, 9),
    ] {
        let options = setup.options(&image);
        setup.flash(&options).unwrap_err();
    }
    assert!(setup.ui.questions.is_empty());
    assert_eq!(setup.world.flash(), before);
}

#[test]
fn keeps_sh68f90a_settings() {
    for (build_date, resets) in [("2026-12-11", false), ("2026-12-19", true)] {
        let image = k668_image(build_date);
        let mut setup = Setup::new(k668_with_settings(&image));
        let options = FlashOptions {
            keep_settings: true,
            ..setup.options(&image)
        };
        let store = 0xDE00..0xE600;
        let settings = setup.world.flash()[store.clone()].to_vec();
        setup.flash(&options).unwrap();
        assert_eq!(setup.saved("k668_settings_").len(), 1);
        assert!(setup.world.flash()[store] == settings);
        assert!(setup.world.flash()[3..0xDE00] == image[3..0xDE00]);
        assert_eq!(setup.ui.output().contains("VIA key layout"), resets);
    }
}

/// Creates a K580 running QMK (with saved settings and lighting) that can also run `k580_image()`.
fn k580_with_settings() -> World {
    let mut running = k580_image();
    SettingsRecord::matching(&filler(2048, 5), 0xDF80).put(&mut running);
    let world = ch555_running(&running, id("k580"), false);
    world.ch555().firmware.push((k580_image(), id("k580")));
    put_ch555_slot(&mut world.ch555().flash, 0xDF80, &filler(2048, 5), Some(1));
    world.ch555().flash[DATA_FLASH].copy_from_slice(&filler(0x400, 6));
    world
}

const DATA_FLASH: std::ops::Range<usize> = 0xF000..0xF400;

#[test]
fn keeps_ch555_settings() {
    let mut setup = Setup::new(k580_with_settings());
    let options = FlashOptions {
        keep_settings: true,
        ..setup.options(&k580_image())
    };
    setup.flash(&options).unwrap();
    assert!(setup.world.flash()[0xDF80..0xDF80 + 2048] == filler(2048, 5));

    // The saved settings file works on its own.
    let settings = setup.saved("k580_settings_").remove(0);
    let mut setup = Setup::new(ch555_running(&k580_image(), id("k580"), false));
    let options = FlashOptions {
        settings: Some(setup.file("settings.bin", &settings)),
        ..setup.options(&k580_image())
    };
    setup.flash(&options).unwrap();
    assert!(setup.world.flash()[0xDF80..0xDF80 + 2048] == filler(2048, 5));
}

#[test]
fn writes_the_lighting_that_goes_with_the_settings() {
    let mut backup = k580_with_settings().flash()[..0xF400].to_vec();
    backup[DATA_FLASH].copy_from_slice(&filler(0x400, 8));
    let erased = vec![0; 0x400];
    for (image, keep_settings, settings, expected) in [
        (k580_image(), false, None, &erased),
        (k580_image(), true, None, &filler(0x400, 6)),
        (k580_image(), false, Some(&backup), &filler(0x400, 8)),
        (backup.clone(), false, None, &filler(0x400, 8)),
        (ch555_stock(), false, None, &erased),
    ] {
        let mut setup = Setup::new(k580_with_settings());
        let options = FlashOptions {
            keep_settings,
            settings: settings.map(|file| setup.file("settings.bin", file)),
            yes: true,
            ..setup.options(&image)
        };
        setup.flash(&options).unwrap();
        assert!(setup.world.flash()[DATA_FLASH] == **expected);
        // Data flash must not be erased when keeping settings.
        let erases_data_flash = setup
            .world
            .take_requests()
            .iter()
            .any(|request| matches!(request, Request::BulkWrite(packet) if packet[0] == 0xA9));
        assert_eq!(erases_data_flash, !keep_settings);
    }
}

#[test]
fn rejects_unusable_settings_before_writing() {
    let image = k668_image("2026-12-19");
    let mut setup = Setup::new(k668_with_settings(&image));
    let before = setup.world.flash();
    for settings in [filler(100, 3), k668_image("2026-12-11")] {
        let options = FlashOptions {
            settings: Some(setup.file("settings.bin", &settings)),
            ..setup.options(&image)
        };
        setup.flash(&options).unwrap_err();
    }
    assert_eq!(setup.world.flash(), before);
}

/// Returns K668 firmware with a record that matches the settings from `k668_with_settings`
/// except for `change`.
fn k668_image_with_record(change: impl Fn(&mut SettingsRecord)) -> Vec<u8> {
    let mut image = k668_image("2026-12-11");
    let mut record = SettingsRecord::matching(&filler(2032, 7), 0xDE00);
    change(&mut record);
    record.put(&mut image);
    image
}

#[test]
fn stops_if_the_firmware_cannot_load_the_settings() {
    let image = k668_image_with_record(|record| record.layout = 0);
    let mut setup = Setup::new(k668_with_settings(&image));
    let before = setup.world.flash();
    let options = FlashOptions {
        keep_settings: true,
        yes: true,
        ..setup.options(&image)
    };
    let failure = setup.flash(&options).unwrap_err();
    assert!(failure.help[0].contains("without --keep-settings"));

    let settings = setup.saved("k668_settings_").remove(0);
    let options = FlashOptions {
        keep_settings: false,
        settings: Some(setup.file("settings.bin", &settings)),
        ..options
    };
    let failure = setup.flash(&options).unwrap_err();
    assert!(failure.help[0].contains("without --settings"));
    assert_eq!(setup.world.flash(), before);

    let options = FlashOptions {
        settings: None,
        ..options
    };
    setup.flash(&options).unwrap();
    assert!(setup.world.flash()[3..0xDE00] == image[3..0xDE00]);
}

/// When a keyboard has never saved settings, it still has defaults; keeping settings resets them
/// with no notices and omits the saved file from the retry command.
#[test]
fn keeps_settings_that_were_never_saved() {
    let image = k668_image("2026-12-19");
    for fault in [None, Some((5, Fault::During))] {
        let world = sh68f90a_running(&k668_image("2026-12-11"), id("k668"));
        world
            .sh68f90a()
            .firmware
            .push((image[..0xDE00].to_vec(), id("k668")));
        let mut setup = Setup::new(world);
        setup.ui.fault = fault;
        let options = FlashOptions {
            keep_settings: true,
            yes: true,
            ..setup.options(&image)
        };
        let result = setup.flash(&options);
        let output = setup.ui.output();
        assert!(
            !output.contains("VIA") && !output.contains("lighting"),
            "{output}"
        );
        match result {
            Ok(()) => assert_eq!(setup.world.usb_id(), Some(id("k668"))),
            Err(failure) => {
                assert!(fault.is_some());
                let help = failure.help.join("\n");
                assert!(!help.contains("--settings"), "{help}");
            }
        }
    }
}

#[test]
fn says_when_the_firmware_resets_the_keyboard_data() {
    for (version_change, resets) in [(0, false), (1, true)] {
        let image = k668_image_with_record(|record| record.keyboard_data_version ^= version_change);
        let mut setup = Setup::new(k668_with_settings(&image));
        let options = FlashOptions {
            keep_settings: true,
            ..setup.options(&image)
        };
        setup.flash(&options).unwrap();
        assert_eq!(setup.ui.output().contains("lighting"), resets);
    }
}

#[test]
fn retries_after_the_cable_is_pulled() {
    let image = k668_image("2026-12-19");
    let mut setup = Setup::new(k668_with_settings(&image));
    setup.ui.fault = Some((5, Fault::During));
    let options = FlashOptions {
        keep_settings: true,
        ..setup.options(&image)
    };
    let failure = setup.flash(&options).unwrap_err();
    assert_eq!(setup.ui.retries, 2);
    // Since the fault repeats on every attempt, the failure message gives the user a retry
    // command that reuses the saved settings.
    let help = failure.help.join("\n");
    assert!(help.contains("--settings"), "{help}");

    setup.world.clear_fault();
    setup.world.replug();
    setup.ui.fault = None;
    let settings = fs::read_dir(setup.folder.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.to_string_lossy().contains("k668_settings_"));
    let options = FlashOptions {
        keep_settings: false,
        settings,
        ..options
    };
    setup.flash(&options).unwrap();
    assert_eq!(setup.world.usb_id(), Some(id("k668")));
}

#[test]
fn backup_does_not_replace_a_file() {
    let setup = Setup::new(k580_with_stock_firmware());
    let mut ui = FakeUi::new(&setup.world);
    let existing = setup.file("existing.bin", b"data");
    commands::back_up(&mut setup.world.clone(), &existing, &mut ui).unwrap_err();
    assert_eq!(fs::read(&existing).unwrap(), b"data");

    let new = setup.folder.path().join("new.bin");
    commands::back_up(&mut setup.world.clone(), &new, &mut ui).unwrap();
    assert_eq!(fs::read(&new).unwrap(), ch555_stock());
}

#[test]
fn backup_refuses_a_hex_file_name() {
    let setup = Setup::new(k580_with_stock_firmware());
    let mut ui = FakeUi::new(&setup.world);
    for name in ["backup.hex", "backup.IHX"] {
        let file = setup.folder.path().join(name);
        let failure = commands::back_up(&mut setup.world.clone(), &file, &mut ui).unwrap_err();
        assert!(failure.message.contains(".bin"), "{}", failure.message);
        assert!(!file.exists());
    }
}

#[test]
fn a_failed_backup_leaves_no_file() {
    let setup = Setup::new(ch555_running(&k580_image(), id("k580"), false));
    // Simulate firmware too old to answer read requests.
    setup.world.ch555().raw_read = RawRead::NoReply;
    let file = setup.folder.path().join("backup.bin");
    let mut ui = FakeUi::new(&setup.world);
    commands::back_up(&mut setup.world.clone(), &file, &mut ui).unwrap_err();
    assert!(!file.exists());
}

#[test]
fn describes_files() {
    let setup = Setup::new(World::default());
    let mut ui = FakeUi::new(&setup.world);
    let hex = intel_hex(&sh68f90a_firmware(id("k668"), 0x8000));
    for (name, data) in [
        ("a.bin", k580_image()),
        ("b.hex", hex),
        ("c.bin", ch555_stock()),
        ("d.zip", k580_release(&k580_image(), &k580_image())),
        (
            "e.bin",
            sh68f90a_firmware(keyboard("k668").stock_id, 0x8000),
        ),
    ] {
        commands::check(&setup.file(name, &data), &mut ui).unwrap();
    }
    assert!(ui.lines[5].starts_with("e.bin is stock firmware for the Redragon K668"));
    assert!(ui.lines[0].starts_with("a.bin is QMK firmware for the Redragon K580RGB"));
    assert!(ui.lines[1].starts_with("b.hex is QMK firmware for the Redragon K668"));
    assert!(ui.lines[2].starts_with("c.bin is a stock firmware backup for the Redragon K551RGB-1"));
    assert!(ui.lines[3].starts_with("d.zip is QMK firmware for the Redragon K580RGB"));
    assert_eq!(ui.lines[4], "Keymaps: default, via");
}
