// SPDX-License-Identifier: GPL-3.0-or-later

//! Tests jobs and the window against the simulated keyboards from `flash-core`.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::accesskit::Role;
use eframe::egui::{self, Modifiers, OutputCommand, PointerButton};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use flash_core::image::Format;
use flash_core::protocol::wch;
use flash_core::{Cause, Connected, DriverProblem, Event, Firmware, UsbDevice, UsbId, connected};
use tempfile::TempDir;

use crate::job::{self, BackUp, Cancel, Flash, Job, Monitor, Settings, Stage, Stop};
use crate::state::{Closing, DriverCheck, Notice, State};
use crate::window::{Choice, DriverChecker, Window};
use crate::worker::{Message, Worker};
use images::{
    SettingsRecord, ch555_chip, ch555_qmk, ch555_running, ch555_stock, filler, k580_release,
    keyboard, put_ch555_slot, put_settings_slot, sh68f90a_firmware, sh68f90a_running,
};
use sim::ch555::RawRead;
use sim::{Chip, Fault, World};

#[allow(dead_code)]
#[path = "../core/tests/simulated/images.rs"]
mod images;
#[allow(dead_code)]
#[path = "../core/tests/simulated/sim/mod.rs"]
mod sim;

#[derive(Default)]
struct FakeMonitor {
    world: World,
    cancel: Cancel,
    /// Cancels the job when this stage starts.
    cancels_at: Option<Stage>,
    declines: bool,
    /// Moves the keyboard to this port while the first prompt is open.
    moves_to: Option<&'static str>,
    /// Simulates unplugging the keyboard at this request after each erase.
    fault: Option<usize>,
    /// If set, attaches this keyboard on port 1-2 when prompted to press Fn+Esc.
    second_keyboard: Option<Chip>,
    stages: Vec<Stage>,
    started: Vec<Stage>,
    saved: Vec<PathBuf>,
    warnings: Vec<String>,
}

impl Monitor for FakeMonitor {
    fn stages(&mut self, stages: &[Stage]) {
        self.stages = stages.to_vec();
    }

    fn start(&mut self, stage: Stage) {
        self.started.push(stage);
        if self.cancels_at == Some(stage) {
            self.cancel.set(true);
        }
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Replug => self.world.schedule_replug(0, "1-1"),
            Event::Erasing => {
                if let Some(request) = self.fault {
                    self.world.fail_at(request, Fault::During);
                }
            }
            Event::Retrying { .. } => {
                self.world.clear_fault();
                self.world.replug();
            }
            _ => {}
        }
    }

    fn saved(&mut self, path: &Path) {
        self.saved.push(path.to_owned());
    }

    fn confirm(&mut self, warnings: &[&str]) -> bool {
        self.warnings
            .extend(warnings.iter().map(|&warning| warning.to_owned()));
        if let Some(port) = self.moves_to.take() {
            self.world.replug_into(port);
        }
        !self.declines
    }

    fn ask_for_bootloader(&mut self) {
        if self.cancels_at.is_none() {
            self.world.press_fn_esc();
        }
        if let Some(chip) = self.second_keyboard.take() {
            self.world.add("1-2", chip);
        }
    }

    fn flashing(&mut self) {
        // Canceling has no effect from here on.
        self.cancel.set(true);
    }
}

struct Setup {
    folder: TempDir,
    world: World,
    monitor: FakeMonitor,
}

impl Setup {
    fn new(world: World) -> Self {
        Self {
            folder: tempfile::tempdir().unwrap(),
            monitor: FakeMonitor {
                world: world.clone(),
                ..FakeMonitor::default()
            },
            world,
        }
    }

    fn connected(&self) -> Connected {
        connected::find(&mut self.world.clone()).unwrap()
    }

    fn flash_job(&self, target: &str, image: &[u8]) -> Flash {
        Flash {
            keyboard: self.connected(),
            model: keyboard(target),
            firmware: Firmware::parse(image, Format::Binary).unwrap(),
            settings: Settings::Reset,
            backs_up: true,
            folder: self.folder.path().to_owned(),
        }
    }

    fn run(&mut self, job: Job) -> Result<(), Stop> {
        let cancel = Cancel::default();
        self.monitor.cancel = cancel.clone();
        job::run(&mut self.world.clone(), &job, &cancel, &mut self.monitor)
    }

    fn flash(&mut self, job: Flash) -> Result<(), Stop> {
        self.run(Job::Flash(job))
    }

    fn saved_names(&self) -> Vec<String> {
        let name = |path: &PathBuf| path.file_name().unwrap().display().to_string();
        self.monitor.saved.iter().map(name).collect()
    }
}

fn id(target: &str) -> UsbId {
    keyboard(target).qmk_id
}

fn k580_image() -> Vec<u8> {
    ch555_qmk(id("k580"), 0x3000)
}

fn k580_with_stock_firmware() -> World {
    let mut chip = ch555_chip(true);
    chip.firmware.push((k580_image(), id("k580")));
    World::new(Chip::Ch555(chip))
}

fn k580_with_qmk() -> World {
    ch555_running(&k580_image(), id("k580"), false)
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

const K580_STORE: std::ops::Range<usize> = 0xDF80..0xE7C0;
const DATA_FLASH: std::ops::Range<usize> = 0xF000..0xF400;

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

const K668_STORE: std::ops::Range<usize> = 0xDE00..0xE600;

#[test]
fn first_install_backs_up_the_stock_firmware() {
    let mut setup = Setup::new(k580_with_stock_firmware());
    let job = setup.flash_job("k580", &k580_image());
    setup.flash(job).unwrap();
    assert_eq!(setup.world.usb_id(), Some(id("k580")));
    let expected = [
        Stage::BackUpStock,
        Stage::StartWchBootloader,
        Stage::WriteQmk,
    ];
    assert_eq!(setup.monitor.stages, expected);
    assert_eq!(setup.monitor.started, expected);
    assert!(setup.monitor.warnings.is_empty());
    assert!(setup.saved_names()[0].starts_with("k580_stock_"));
    assert_eq!(fs::read(&setup.monitor.saved[0]).unwrap(), ch555_stock());
}

#[test]
fn warns_before_installing_without_a_backup() {
    for declines in [true, false] {
        let mut setup = Setup::new(k580_with_stock_firmware());
        setup.monitor.declines = declines;
        let job = Flash {
            backs_up: false,
            ..setup.flash_job("k580", &k580_image())
        };
        let result = setup.flash(job);
        assert_eq!(setup.monitor.warnings.len(), 1);
        assert_eq!(matches!(result, Err(Stop::Canceled)), declines);
        assert_eq!(setup.world.flash() == ch555_stock(), declines);
        assert!(setup.monitor.saved.is_empty());
    }
}

#[test]
fn warns_before_restoring_a_stock_backup() {
    let stock = sh68f90a_firmware(keyboard("k668").stock_id, 0x8000);
    for (world, target, backup) in [
        (k580_with_qmk(), "k580", ch555_stock()),
        (
            sh68f90a_running(&k668_image("2026-12-19"), id("k668")),
            "k668",
            stock,
        ),
    ] {
        let mut setup = Setup::new(world);
        setup.monitor.declines = true;
        let before = setup.world.flash();
        let job = setup.flash_job(target, &backup);
        assert!(matches!(setup.flash(job), Err(Stop::Canceled)));
        assert_eq!(setup.monitor.warnings.len(), 1);
        // The K668 image omits the bootloader, so it is classified as stock firmware rather than a
        // backup.
        let warning = &setup.monitor.warnings[0];
        assert_eq!(
            warning.contains("backup came from"),
            target == "k580",
            "{warning}"
        );
        assert!(setup.world.flash() == before);
    }
}

#[test]
fn does_not_flash_a_keyboard_moved_during_a_question() {
    let mut setup = Setup::new(k580_with_stock_firmware());
    setup.monitor.moves_to = Some("1-2");
    let job = Flash {
        backs_up: false,
        ..setup.flash_job("k580", &k580_image())
    };
    let Err(Stop::Failed(failure)) = setup.flash(job) else {
        panic!("the flash did not fail");
    };
    assert_eq!(failure.message, Cause::OtherPort.to_string());
    assert_eq!(
        failure.help,
        ["Nothing was written to the keyboard. To try again, click Install QMK."]
    );
    assert!(setup.world.flash() == ch555_stock());
}

/// Returns stock firmware that the app can't restore: the simulated bootloader is unknown, and the
/// firmware has data in a reserved range.
fn sh68f90a_stock_with_data_in_a_reserved_range() -> Vec<u8> {
    let mut stock = sh68f90a_firmware(keyboard("k668").stock_id, 0x8000);
    stock[0x10F0] = 0;
    stock
}

#[test]
fn asks_before_installing_over_a_stock_backup_it_cannot_restore() {
    for declines in [true, false] {
        let stock = sh68f90a_stock_with_data_in_a_reserved_range();
        let world = sh68f90a_running(&stock, keyboard("k668").stock_id);
        let image = k668_image("2026-12-19");
        world.sh68f90a().firmware.push((image.clone(), id("k668")));
        let mut setup = Setup::new(world);
        setup.monitor.declines = declines;
        let before = setup.world.flash();
        let job = setup.flash_job("k668", &image);
        let result = setup.flash(job);
        assert_eq!(setup.monitor.warnings.len(), 1);
        assert!(setup.monitor.warnings[0].contains("won't be able to restore"));
        assert!(setup.saved_names()[0].starts_with("k668_stock_"));
        if declines {
            assert!(matches!(result, Err(Stop::Canceled)));
            assert!(setup.world.flash() == before);
        } else {
            result.unwrap();
            assert_eq!(setup.world.usb_id(), Some(id("k668")));
        }
    }
}

#[test]
fn updates_after_fn_esc() {
    let mut setup = Setup::new(k580_with_qmk());
    let job = setup.flash_job("k580", &k580_image());
    setup.flash(job).unwrap();
    let expected = [Stage::StartWchBootloader, Stage::WriteQmk];
    assert_eq!(setup.monitor.started, expected);
    assert_eq!(setup.world.usb_id(), Some(id("k580")));
}

#[test]
fn keeps_settings() {
    for (build_date, warnings) in [("2026-12-11", 0), ("2026-12-19", 1)] {
        let image = k668_image(build_date);
        let mut setup = Setup::new(k668_with_settings(&image));
        let settings = setup.world.flash()[K668_STORE].to_vec();
        let job = Flash {
            settings: Settings::Keep,
            ..setup.flash_job("k668", &image)
        };
        setup.flash(job).unwrap();
        assert!(setup.world.flash()[K668_STORE] == settings);
        assert_eq!(setup.monitor.warnings.len(), warnings);
        assert!(setup.saved_names()[0].starts_with("k668_settings_"));
    }
}

#[test]
fn keeps_or_resets_ch555_settings_and_lighting() {
    for (settings, data_flash) in [
        (Settings::Keep, filler(0x400, 6)),
        (Settings::Reset, vec![0; 0x400]),
    ] {
        let mut setup = Setup::new(k580_with_settings());
        let before = setup.world.flash();
        let job = Flash {
            settings: settings.clone(),
            ..setup.flash_job("k580", &k580_image())
        };
        setup.flash(job).unwrap();
        let flash = setup.world.flash();
        assert_eq!(
            flash[K580_STORE] == before[K580_STORE],
            settings == Settings::Keep
        );
        assert!(flash[DATA_FLASH] == data_flash);
    }
}

#[test]
fn restores_the_settings_and_lighting_in_a_backup() {
    let mut setup = Setup::new(k580_with_settings());
    let backup = setup.world.flash()[..0xF400].to_vec();
    setup.world.ch555().flash[K580_STORE].fill(0);
    setup.world.ch555().flash[DATA_FLASH].fill(0);
    let job = Flash {
        settings: Settings::Backup,
        ..setup.flash_job("k580", &backup)
    };
    setup.flash(job).unwrap();
    assert!(setup.world.flash()[..0xF400] == backup);
}

#[test]
fn declining_a_settings_reset_writes_nothing() {
    let image = k668_image("2026-12-19");
    let mut setup = Setup::new(k668_with_settings(&image));
    setup.monitor.declines = true;
    let before = setup.world.flash();
    let job = Flash {
        settings: Settings::Keep,
        ..setup.flash_job("k668", &image)
    };
    assert!(matches!(setup.flash(job), Err(Stop::Canceled)));
    assert!(setup.world.flash() == before);
}

/// When a keyboard has never saved settings, it still holds defaults; keeping them produces no
/// notices, and a failed flash does not select the saved file because it contains no settings to
/// load.
#[test]
fn updates_a_keyboard_that_never_saved_settings() {
    let image = k668_image("2026-12-19");
    for fault in [None, Some(5)] {
        let world = sh68f90a_running(&k668_image("2026-12-11"), id("k668"));
        world
            .sh68f90a()
            .firmware
            .push((image[..0xDE00].to_vec(), id("k668")));
        let mut setup = Setup::new(world);
        setup.monitor.fault = fault;
        let job = Flash {
            settings: Settings::Keep,
            ..setup.flash_job("k668", &image)
        };
        let result = setup.flash(job);
        assert_eq!(setup.monitor.warnings, Vec::<String>::new());
        match result {
            Ok(()) => assert_eq!(setup.world.usb_id(), Some(id("k668"))),
            Err(Stop::Failed(failure)) => {
                assert!(fault.is_some());
                assert_eq!(failure.settings, None);
            }
            Err(Stop::Canceled) => panic!("canceled"),
        }
    }
}

#[test]
fn stops_if_the_firmware_cannot_load_the_settings() {
    let mut image = k668_image("2026-12-11");
    let record = SettingsRecord {
        layout: 0,
        ..SettingsRecord::matching(&filler(2032, 7), 0xDE00)
    };
    record.put(&mut image);
    let mut setup = Setup::new(k668_with_settings(&image));
    let before = setup.world.flash();
    let job = Flash {
        settings: Settings::Keep,
        ..setup.flash_job("k668", &image)
    };
    let Err(Stop::Failed(failure)) = setup.flash(job) else {
        panic!("flashed incompatible settings");
    };
    assert!(failure.help[0].contains("Reset to defaults"));
    assert_eq!(failure.settings, None);
    assert!(setup.world.flash() == before);
}

#[test]
fn a_failed_flash_returns_the_settings_for_the_next_attempt() {
    let image = k668_image("2026-12-11");
    let mut setup = Setup::new(k668_with_settings(&image));
    setup.monitor.fault = Some(5);
    let settings = setup.world.flash()[K668_STORE].to_vec();
    let job = Flash {
        settings: Settings::Keep,
        ..setup.flash_job("k668", &image)
    };
    let Err(Stop::Failed(failure)) = setup.flash(job) else {
        panic!("the fault had no effect");
    };
    assert!(failure.help.join("\n").contains("click Install QMK"));
    let path = failure.settings.unwrap();
    assert_eq!(setup.monitor.saved.as_slice(), std::slice::from_ref(&path));

    setup.world.clear_fault();
    setup.world.replug();
    setup.monitor.fault = None;
    let job = Flash {
        settings: Settings::File(path),
        ..setup.flash_job("k668", &image)
    };
    setup.flash(job).unwrap();
    assert!(setup.world.flash()[K668_STORE] == settings);
}

#[test]
fn stops_if_another_keyboard_connects_during_fn_esc() {
    let mut setup = Setup::new(k580_with_qmk());
    setup.monitor.second_keyboard = Some(Chip::Ch555(ch555_chip(true)));
    let before = setup.world.flash();
    let job = setup.flash_job("k580", &k580_image());
    let Err(Stop::Failed(failure)) = setup.flash(job) else {
        panic!("flashed with two keyboards connected");
    };
    assert!(failure.message.starts_with("Multiple keyboards found"));
    assert_eq!(failure.help, ["Nothing was written to the keyboard."]);
    assert!(setup.world.flash() == before);
}

#[test]
fn can_be_canceled_before_the_erase() {
    for (world, stage) in [
        (k580_with_stock_firmware(), Stage::BackUpStock),
        (k580_with_qmk(), Stage::StartWchBootloader),
    ] {
        let mut setup = Setup::new(world);
        setup.monitor.cancels_at = Some(stage);
        let before = setup.world.flash();
        let job = setup.flash_job("k580", &k580_image());
        assert!(matches!(setup.flash(job), Err(Stop::Canceled)));
        assert!(setup.world.flash() == before);
        assert_eq!(setup.world.take_requests(), []);
        assert!(setup.monitor.saved.is_empty());
    }
}

#[test]
fn does_not_write_to_a_keyboard_connected_after_the_click() {
    let mut setup = Setup::new(k580_with_stock_firmware());
    let job = Flash {
        keyboard: Setup::new(k580_with_qmk()).connected(),
        ..setup.flash_job("k580", &k580_image())
    };
    assert!(matches!(setup.flash(job), Err(Stop::Failed(_))));
    assert_eq!(setup.world.take_requests(), []);
}

#[test]
fn backs_up_a_keyboard() {
    let k668 = k668_with_settings(&k668_image("2026-12-19"));
    let k668_flash = k668.sh68f90a().backup_form();
    let k580 = k580_with_settings();
    let k580_flash = k580.flash()[..0xF400].to_vec();
    for (world, model, prefix, expected) in [
        (
            k580_with_stock_firmware(),
            None,
            "keyboard_stock_",
            ch555_stock(),
        ),
        (k580, Some(keyboard("k580")), "k580_backup_", k580_flash),
        (k668, Some(keyboard("k668")), "k668_backup_", k668_flash),
    ] {
        let mut setup = Setup::new(world);
        let job = Job::BackUp(BackUp {
            keyboard: setup.connected(),
            model,
            folder: setup.folder.path().to_owned(),
        });
        setup.run(job).unwrap();
        assert!(setup.saved_names()[0].starts_with(prefix));
        let saved = fs::read(&setup.monitor.saved[0]).unwrap();
        assert!(saved == expected);
    }
}

#[test]
fn reports_a_backup_error_despite_a_cancel() {
    let mut setup = Setup::new(k668_with_settings(&k668_image("2026-12-19")));
    setup.monitor.cancels_at = Some(Stage::BackUp);
    let job = Job::BackUp(BackUp {
        keyboard: setup.connected(),
        model: Some(keyboard("k668")),
        folder: setup.folder.path().to_owned(),
    });
    setup.world.fail_at(5, Fault::Stall);
    assert!(matches!(setup.run(job), Err(Stop::Failed(_))));
    assert_eq!(setup.world.usb_id(), Some(id("k668")));
}

/// Creates a state that only receives the messages passed to `State::handle`.
fn disconnected_state() -> State {
    let worker = Worker::new(|_| Box::new(World::default()), || {});
    State::new(worker, PathBuf::new())
}

fn connect(state: &mut State, id: UsbId, port: &str) {
    let port = port.to_owned();
    let keyboard = Connected::identify(UsbDevice { id, port }).unwrap();
    state.handle(Message::Keyboards(Vec::new()));
    state.handle(Message::Keyboards(vec![keyboard]));
}

#[test]
fn remembers_the_model_only_while_it_is_certain() {
    let stock = keyboard("k580").stock_id;
    let mut state = disconnected_state();
    for (next_id, port, is_remembered) in [
        (wch::BOOTLOADER_ID, "1-1", true),
        (wch::BOOTLOADER_ID, "1-2", false),
        (stock, "1-1", false),
    ] {
        connect(&mut state, stock, "1-1");
        assert_eq!(state.model(), None);
        state.select_model(keyboard("k580"));
        connect(&mut state, next_id, port);
        assert_eq!(state.model().is_some(), is_remembered, "{next_id} {port}");
    }
    connect(&mut state, id("k582"), "1-1");
    assert_eq!(state.model(), Some(keyboard("k582")));
}

#[test]
fn asks_for_the_model_of_every_keyboard_running_stock_firmware() {
    let mut state = disconnected_state();
    for target in ["k668", "k761_pro"] {
        connect(&mut state, keyboard(target).stock_id, "1-1");
        assert_eq!(state.model(), None, "{target}");
        connect(&mut state, id(target), "1-1");
        assert_eq!(state.model(), Some(keyboard(target)));
    }
}

#[test]
fn blocks_closing_while_the_flash_is_in_use() {
    let mut state = disconnected_state();
    connect(&mut state, id("k668"), "1-1");
    state.back_up();
    let reading = Event::Reading { done: 1, total: 2 };
    for (event, closing) in [
        (reading.clone(), Closing::Allowed),
        (Event::StartingBootloader, Closing::Blocked),
        (reading, Closing::Blocked),
        (Event::StartingFirmware, Closing::Allowed),
        (Event::Erasing, Closing::Blocked),
        (Event::Replug, Closing::AsksFirst),
        (Event::Erasing, Closing::Blocked),
        (Event::Checking, Closing::AsksFirst),
        (Event::ReleaseKeys, Closing::AsksFirst),
    ] {
        state.handle(Message::Event(event.clone()));
        assert_eq!(state.run().unwrap().closing(), closing, "{event:?}");
    }
    state.handle(Message::Finished(Err(Stop::Canceled)));
    assert_eq!(state.run().unwrap().closing(), Closing::Allowed);
}

thread_local! {
    static WORLD: RefCell<Option<World>> = const { RefCell::new(None) };
}

/// Window paired with a simulated keyboard.
struct TestWindow {
    harness: Harness<'static, Window>,
    folder: TempDir,
}

impl TestWindow {
    fn new(new_world: impl Fn() -> World + Send + 'static) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let saved_files = folder.path().to_owned();
        let harness = Harness::builder()
            .with_size(crate::window::SIZE)
            .build_eframe(|cc| {
                let ctx = cc.egui_ctx.clone();
                let worker = Worker::new(
                    move |_| {
                        // All hosts opened on the worker thread share the same simulated keyboards.
                        let world = WORLD.with(|world| {
                            world.borrow_mut().get_or_insert_with(&new_world).clone()
                        });
                        Box::new(world)
                    },
                    move || ctx.request_repaint(),
                );
                Window::new(State::new(worker, saved_files))
            });
        let mut window = Self { harness, folder };
        window.wait_until(|state| !state.keyboards().is_empty());
        window
    }

    fn wait_until(&mut self, condition: impl Fn(&State) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !condition(&self.harness.state().state) {
            assert!(Instant::now() < deadline, "timed out");
            thread::sleep(Duration::from_millis(5));
            self.harness.step();
        }
        self.harness.run_steps(3);
    }

    fn open(&mut self, name: &str, data: &[u8]) {
        let path = self.folder.path().join(name);
        fs::write(&path, data).unwrap();
        self.harness.state_mut().choose(Choice::Firmware(path));
        self.harness.run_steps(3);
    }

    fn click(&mut self, label: &str) {
        self.harness
            .get_by(|node| {
                node.role() == Role::Button
                    && node.label().as_deref() == Some(label)
                    && !node.is_disabled()
            })
            .click();
        self.harness.run_steps(3);
    }

    fn select(&mut self, list: &str, option: &str) {
        self.harness
            .get_by_role_and_label(Role::ComboBox, list)
            .click();
        self.harness.run_steps(3);
        self.harness.get_by_label(option).click();
        self.harness.run_steps(3);
    }

    fn is_enabled(&self, label: &str) -> bool {
        let button = self.harness.get_by_role_and_label(Role::Button, label);
        !button.accesskit_node().is_disabled()
    }

    fn shows(&self, text: &str) -> bool {
        self.harness.query_by_label_contains(text).is_some()
    }

    fn wait_for_result(&mut self) {
        self.wait_until(|state| !state.is_running());
    }
}

#[test]
fn installs_from_a_release_zip() {
    let mut window = TestWindow::new(k580_with_stock_firmware);
    assert!(window.shows("running stock firmware (320f:5000)"));
    assert!(window.is_enabled("Back up"));
    assert!(!window.is_enabled("Flash"));

    let default = ch555_qmk(id("k580"), 0x2000);
    window.open("release.zip", &k580_release(&default, &k580_image()));
    assert!(window.shows("Select your keyboard"));
    assert!(!window.is_enabled("Install QMK"));

    window.select("Keyboard", "Redragon K582RGB Surara");
    assert!(window.shows("This firmware is for a different keyboard"));
    assert!(!window.is_enabled("Install QMK"));

    window.select("Keyboard", "Redragon K580RGB Vata");
    assert!(window.is_enabled("Install QMK"));
    window.click("Install QMK");
    window.wait_until(|state| {
        let keyboard = state.keyboard().map(|keyboard| keyboard.device.id);
        !state.is_running() && keyboard == Some(id("k580"))
    });
    assert!(window.shows("running QMK"));
    assert!(window.shows("3. Write and verify QMK"));
    assert!(window.shows("k580_stock_"));
    window.wait_until(|state| state.back_up_blocker().is_none());
    assert!(window.is_enabled("Back up"));
}

#[test]
fn copies_the_details() {
    let mut window = TestWindow::new(k580_with_qmk);
    window.click("Details");
    for option in ["Select All", "Copy"] {
        window.harness.run_steps(3);
        let log = window.harness.get_by_role(Role::MultilineTextInput);
        let pos = log.rect().center();
        // A quick click starts and ends in the same frame.
        let input = window.harness.input_mut();
        input.events.push(egui::Event::PointerMoved(pos));
        for pressed in [true, false] {
            input.events.push(egui::Event::PointerButton {
                pos,
                button: PointerButton::Secondary,
                pressed,
                modifiers: Modifiers::NONE,
            });
        }
        window.harness.run_steps(3);
        window.harness.get_by_label(option).click();
        window.harness.step();
    }
    let details = window.harness.state().state.details.join("\n");
    let commands = &window.harness.output().platform_output.commands;
    assert!(commands.contains(&OutputCommand::CopyText(details)));
}

#[test]
fn saves_a_log_before_the_first_job() {
    let mut window = TestWindow::new(k580_with_qmk);
    let path = window.folder.path().join("usb.log");
    let choice = Choice::Log(path.clone());
    window.harness.state_mut().choose(choice);
    let log = fs::read_to_string(path).unwrap();
    assert!(log.contains(&crate::version()));
    assert!(log.contains("connected: 5244:0580"));
}

#[test]
fn saves_the_via_definition() {
    let mut window = TestWindow::new(k580_with_qmk);
    window.open("release.zip", &k580_release(&k580_image(), &k580_image()));
    assert!(window.shows("Save VIA definition"));
    let path = window.folder.path().join("definition.json");
    let choice = Choice::ViaDefinition(path.clone());
    window.harness.state_mut().choose(choice);
    assert_eq!(fs::read(path).unwrap(), b"{}");

    window.select("Firmware", "default");
    assert!(!window.shows("Save VIA definition"));
}

#[test]
fn keeps_settings_by_default() {
    let image = k668_image("2026-12-19");
    let for_world = image.clone();
    let mut window = TestWindow::new(move || k668_with_settings(&for_world));
    window.open("image.bin", &image);
    window.wait_until(|state| state.flash_blocker().is_none());
    assert_eq!(
        window.harness.state().state.settings(),
        Some(Settings::Keep)
    );

    // A backup doesn't change the selection, unlike an update.
    window.select("Settings", "Reset to defaults");
    window.click("Back up");
    window.wait_for_result();
    assert_eq!(
        window.harness.state().state.settings(),
        Some(Settings::Reset)
    );
    window.wait_until(State::can_keep_settings);
    window.select("Settings", "Keep current settings");

    // The build date differs, so the app asks before resetting the VIA layout.
    window.click("Update QMK");
    window.wait_until(|state| state.run().is_some_and(|run| run.question.is_some()));
    window.click("Cancel");
    window.wait_for_result();
    assert!(window.shows("Canceled"));
    window.wait_until(State::can_keep_settings);

    window.click("Update QMK");
    window.wait_until(|state| state.run().is_some_and(|run| run.question.is_some()));
    window.click("Continue");
    window.wait_for_result();
    let run = window.harness.state().state.run().unwrap();
    assert!(matches!(run.result, Some(Ok(()))), "{:?}", run.result);
    assert!(window.shows("k668_settings_"));
}

#[test]
fn explains_why_settings_cannot_be_kept() {
    let mut window = TestWindow::new(|| {
        let world = k580_with_settings();
        world.ch555().raw_read = RawRead::RefusedWithEcho;
        world
    });
    window.open("image.bin", &k580_image());
    window.wait_until(|state| state.flash_blocker().is_none());
    assert_eq!(
        window.harness.state().state.settings(),
        Some(Settings::Reset)
    );
    assert!(window.shows("too old for the app to read its settings"));
    assert!(!window.is_enabled("Back up"));
    window
        .harness
        .get_by_role_and_label(Role::ComboBox, "Settings")
        .click();
    window.harness.run_steps(3);
    let keep = window.harness.get_by_label("Keep current settings");
    assert!(keep.accesskit_node().is_disabled());

    let mut window = TestWindow::new(|| {
        let world = k580_with_settings();
        world.press_fn_esc();
        world
    });
    window.open("image.bin", &k580_image());
    window.select("Keyboard", "Redragon K580RGB Vata");
    window.wait_until(|state| state.flash_blocker().is_none());
    assert_eq!(
        window.harness.state().state.settings(),
        Some(Settings::Reset)
    );
    assert!(window.shows("can only be read while the keyboard is running QMK"));
}

#[test]
fn checks_settings_again_after_an_open_failure() {
    let mut window = TestWindow::new(|| {
        let world = k580_with_settings();
        world.fail_opens(2);
        world
    });
    window.open("image.bin", &k580_image());
    window.wait_until(|state| state.flash_blocker().is_none());
    assert_eq!(
        window.harness.state().state.settings(),
        Some(Settings::Keep)
    );
}

#[test]
fn asks_for_settings_if_it_cannot_read_them() {
    let mut window = TestWindow::new(|| {
        let world = k580_with_settings();
        world.fail_opens(usize::MAX);
        world
    });
    window.open("image.bin", &k580_image());
    window.wait_until(|state| {
        state.flash_blocker().as_deref() == Some("Select an option under Settings")
    });
    assert_eq!(window.harness.state().state.settings(), None);
    let state = &window.harness.state().state;
    assert!(state.keep_blocker().unwrap().contains("permission denied"));
    window.select("Settings", "Reset to defaults");
    window.wait_until(|state| state.flash_blocker().is_none());
    assert_eq!(
        window.harness.state().state.settings(),
        Some(Settings::Reset)
    );
}

#[test]
fn flashes_a_backup_with_its_own_settings() {
    let world = k580_with_settings();
    let backup = flash_core::operation::back_up(&mut world.clone(), &mut |_| {})
        .unwrap()
        .flash;
    // Settings written after the backup, which the flash should overwrite.
    put_ch555_slot(&mut world.ch555().flash, 0xE7C0, &filler(2048, 7), Some(2));
    world.ch555().flash[DATA_FLASH].copy_from_slice(&filler(0x400, 8));
    let mut setup = Setup::new(world);
    let job = Flash {
        settings: Settings::Backup,
        ..setup.flash_job("k580", &backup)
    };
    setup.flash(job).unwrap();
    assert!(setup.world.flash()[..DATA_FLASH.end] == backup);
    assert_eq!(setup.world.usb_id(), Some(id("k580")));
}

#[test]
fn offers_the_settings_in_a_backup() {
    let mut window = TestWindow::new(k580_with_settings);
    window.wait_until(|state| state.back_up_blocker().is_none());
    window.click("Back up");
    window.wait_for_result();
    let backup = window.harness.state().state.details.join("\n");
    let name = backup
        .split_whitespace()
        .find(|word| word.contains("k580_backup_"))
        .unwrap();
    let path = window
        .folder
        .path()
        .join(Path::new(name).file_name().unwrap());
    window.open("backup.bin", &fs::read(path).unwrap());
    window.wait_until(|state| state.flash_blocker().is_none());
    assert_eq!(
        window.harness.state().state.settings(),
        Some(Settings::Backup)
    );
    assert!(window.shows("Backup folder"));
    window
        .harness
        .get_by_role_and_label(Role::ComboBox, "Settings")
        .click();
    window.harness.run_steps(3);
    assert!(window.shows("Settings in this backup"));
}

#[test]
fn rejects_an_unusable_settings_file() {
    let image = k668_image("2026-12-19");
    let for_world = image.clone();
    let mut window = TestWindow::new(move || k668_with_settings(&for_world));
    window.open("image.bin", &image);
    let path = window.folder.path().join("settings.bin");
    fs::write(&path, b"data").unwrap();
    window.harness.state_mut().choose(Choice::Settings(path));
    window.wait_until(|state| state.settings_error().is_some());
    assert!(window.shows("This is not a backup of a keyboard running QMK"));
    assert!(!window.is_enabled("Update QMK"));

    window.wait_until(State::can_keep_settings);
    window.select("Settings", "Keep current settings");
    assert!(window.is_enabled("Update QMK"));
}

#[test]
fn shows_why_a_file_cannot_be_opened() {
    let mut window = TestWindow::new(k580_with_qmk);
    window.open("image.bin", &filler(0x3000, 9));
    assert!(window.shows("This file is not firmware for a supported keyboard"));
    assert!(!window.is_enabled("Flash"));
}

#[test]
fn waits_for_the_udev_rules() {
    let mut window = TestWindow::new(k580_with_stock_firmware);
    window.harness.state_mut().state.set_rules_missing(true);
    window.harness.run_steps(3);
    assert!(window.shows("The udev rules are missing or out of date"));
    assert!(!window.is_enabled("Back up"));
    if cfg!(target_os = "linux") {
        assert!(window.is_enabled("Install udev rules..."));
    }
    window.open("image.bin", &k580_image());
    window.select("Keyboard", "Redragon K580RGB Vata");
    assert!(!window.is_enabled("Install QMK"));

    window.harness.state_mut().state.set_rules_missing(false);
    window.harness.run_steps(3);
    assert!(window.is_enabled("Back up"));
    assert!(window.is_enabled("Install QMK"));
    assert!(!window.shows("Install udev rules..."));
}

/// Returns a driver checker that reports the driver as installed once `installed` is set.
fn fake_driver_check(installed: &Arc<AtomicBool>) -> DriverChecker {
    let installed = installed.clone();
    Arc::new(move || (!installed.load(Ordering::SeqCst)).then_some(DriverProblem::NotInstalled))
}

fn is_missing_driver(state: &State) -> bool {
    state.driver_check() == DriverCheck::Done(Some(DriverProblem::NotInstalled))
}

#[test]
fn rechecks_the_wch_driver_after_showing_the_steps() {
    let installed = Arc::new(AtomicBool::new(false));
    let mut window = TestWindow::new(k580_with_stock_firmware);
    window
        .harness
        .state_mut()
        .check_driver(fake_driver_check(&installed));
    window.wait_until(is_missing_driver);
    window.open("image.bin", &k580_image());
    window.select("Keyboard", "Redragon K580RGB Vata");
    assert!(window.shows("The libusb-win32 driver for the WCH bootloader is not installed"));
    assert!(!window.is_enabled("Install QMK"));
    assert!(window.is_enabled("Back up"));

    window.click("Driver steps...");
    assert!(window.shows("Create New Device"));
    installed.store(true, Ordering::SeqCst);
    window.click("OK");
    window.wait_until(|state| state.driver_problem().is_none());
    assert!(window.is_enabled("Install QMK"));
    assert!(!window.shows("Driver steps..."));
}

#[test]
fn rechecks_the_wch_driver_when_the_window_regains_focus() {
    let installed = Arc::new(AtomicBool::new(false));
    let mut window = TestWindow::new(k580_with_qmk);
    window
        .harness
        .state_mut()
        .check_driver(fake_driver_check(&installed));
    window.wait_until(is_missing_driver);
    window.harness.input_mut().focused = false;
    window.harness.run_steps(3);
    installed.store(true, Ordering::SeqCst);
    window.harness.run_steps(3);
    assert!(is_missing_driver(&window.harness.state().state));

    window.harness.input_mut().focused = true;
    window.wait_until(|state| state.driver_problem().is_none());
}

#[test]
fn asks_for_the_arm64_version_only_for_ch555_keyboards() {
    let emulated = DriverCheck::Done(Some(DriverProblem::Emulated));
    let mut window = TestWindow::new(k580_with_qmk);
    window.harness.state_mut().state.set_driver_check(emulated);
    window.harness.run_steps(3);
    assert!(window.shows("can't flash this keyboard on an ARM64 PC"));
    window.click("ARM64 version...");
    assert!(window.shows("This PC runs Windows on ARM"));
    window.click("OK");

    let image = k668_image("2026-12-19");
    let for_world = image.clone();
    let mut window = TestWindow::new(move || k668_with_settings(&for_world));
    window.harness.state_mut().state.set_driver_check(emulated);
    window.open("image.bin", &image);
    window.wait_until(|state| state.flash_blocker().is_none());
    assert!(!window.shows("ARM64 version..."));
}

#[test]
fn shows_a_command_to_copy() {
    let mut window = TestWindow::new(k580_with_qmk);
    window.harness.state_mut().state.error = Some(Notice {
        title: "Couldn't install the udev rules",
        text: "pkexec is not installed".to_owned(),
        command: Some("sudo true".to_owned()),
    });
    window.harness.run_steps(3);
    assert!(window.shows("pkexec is not installed"));
    let command = window.harness.query_all_by_value("sudo true");
    assert!(command.count() > 0);
    window.harness.get_by_label("Copy command").click();
    window.harness.step();
    let commands = &window.harness.output().platform_output.commands;
    assert!(commands.contains(&OutputCommand::CopyText("sudo true".to_owned())));
    window.click("OK");
    assert!(!window.shows("pkexec is not installed"));
}

#[test]
fn checks_settings_once_the_udev_rules_are_installed() {
    let image = k668_image("2026-12-19");
    let for_world = image.clone();
    let mut window = TestWindow::new(move || k668_with_settings(&for_world));
    window.harness.state_mut().state.set_rules_missing(true);
    window.open("image.bin", &image);
    assert_eq!(
        window.harness.state().state.settings(),
        Some(Settings::Reset)
    );

    window.harness.state_mut().state.set_rules_missing(false);
    window.wait_until(|state| state.flash_blocker().is_none());
    assert_eq!(
        window.harness.state().state.settings(),
        Some(Settings::Keep)
    );
}
