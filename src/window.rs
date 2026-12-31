// SPDX-License-Identifier: GPL-3.0-or-later

//! Draws the window.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use eframe::egui::text::CCursorRange;
use eframe::egui::text_edit::{TextEditOutput, TextEditState};
use eframe::egui::{
    self, Align, Button, CentralPanel, ComboBox, Frame, Id, Label, Layout, Modal, Panel,
    ProgressBar, RichText, ScrollArea, TextEdit, Ui, Vec2, ViewportCommand, vec2,
};
use flash_core::image::Kind;
use flash_core::{Cause, Connected, DriverProblem, Running};
use flash_device::clock::LocalTime;
use rfd::FileDialog;

use crate::job::{Action, Settings, Stop};
use crate::state::{Closing, DriverCheck, Notice, Run, State};
#[cfg(target_os = "linux")]
use flash_device::udev::{self, InstallError};

pub const SIZE: Vec2 = vec2(620.0, 440.0);
const DETAILS_HEIGHT: f32 = 200.0;
const LABEL_WIDTH: f32 = 84.0;
const BUTTON_WIDTH: f32 = 96.0;
const FLASH_BUTTON_WIDTH: f32 = 170.0;
const DRIVER_STEPS: &str = "Driver steps...";
const ARM64_VERSION: &str = "ARM64 version...";
const ZADIG_STEPS: &str = "1. Download Zadig and open it.
2. Open the Device menu and select Create New Device.
3. Enter a name such as WCH ISP Bootloader, and enter 4348 and 55E0 in the USB ID boxes.
4. Select libusb-win32 and click Install Driver.";

/// Performs the Windows driver check for the WCH bootloader.
pub type DriverChecker = Arc<dyn Fn() -> Option<DriverProblem> + Send + Sync>;

pub struct Window {
    pub state: State,
    dialog: Option<Receiver<Option<Choice>>>,
    #[cfg(target_os = "linux")]
    rules_install: Option<Receiver<Result<(), InstallError>>>,
    driver_checker: Option<DriverChecker>,
    driver_check: Option<Receiver<Option<DriverProblem>>>,
    /// Tracks whether the window was focused on the previous frame.
    was_focused: bool,
    shows_details: bool,
    asks_to_close: bool,
    closes_anyway: bool,
}

/// User's choice from a file dialog.
pub enum Choice {
    Firmware(PathBuf),
    Settings(PathBuf),
    Folder(PathBuf),
    Log(PathBuf),
    ViaDefinition(PathBuf),
}

impl eframe::App for Window {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.state.update();
        if ctx.input(|input| input.viewport().close_requested()) {
            self.close_requested(ctx);
        }
        match self.dialog.as_ref().map(Receiver::try_recv) {
            Some(Ok(choice)) => {
                self.dialog = None;
                if let Some(choice) = choice {
                    self.choose(choice);
                }
            }
            Some(Err(TryRecvError::Disconnected)) => self.dialog = None,
            Some(Err(TryRecvError::Empty)) | None => {}
        }
        #[cfg(target_os = "linux")]
        self.poll_rules_install();
        self.poll_driver_check();
        // Recheck the driver when focus returns (e.g., after installing it in Zadig).
        let is_focused = ctx.input(|input| input.focused);
        let regained_focus = is_focused && !self.was_focused;
        self.was_focused = is_focused;
        if self.state.driver_check() == DriverCheck::Running || regained_focus {
            self.recheck_driver(ctx);
        }
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let is_idle = self.dialog.is_none() && !self.state.is_running();
        if self.shows_details {
            Panel::bottom("details")
                .exact_size(DETAILS_HEIGHT)
                .show_separator_line(false)
                .frame(Frame::central_panel(ui.style()))
                .show(ui, |ui| self.details(ui, frame));
        }
        Panel::bottom("buttons")
            .show_separator_line(false)
            .frame(Frame::central_panel(ui.style()))
            .show(ui, |ui| self.buttons(ui, is_idle));
        CentralPanel::default().show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.add_enabled_ui(is_idle, |ui| {
                self.keyboard(ui);
                self.firmware(ui, frame);
                self.settings(ui, frame);
                self.folder(ui, frame);
            });
            ui.separator();
            if let Some(run) = self.state.run() {
                ScrollArea::vertical()
                    .auto_shrink(false)
                    .stick_to_bottom(true)
                    .show(ui, |ui| show_run(ui, run));
            }
        });
        self.questions(ui.ctx());
    }
}

impl Window {
    pub fn new(state: State) -> Self {
        Self {
            state,
            dialog: None,
            #[cfg(target_os = "linux")]
            rules_install: None,
            driver_checker: None,
            driver_check: None,
            was_focused: false,
            shows_details: false,
            asks_to_close: false,
            closes_anyway: false,
        }
    }

    /// Schedules a background driver check using `checker`, reusing `checker` for later rechecks
    /// while the driver is missing.
    pub fn check_driver(&mut self, checker: DriverChecker) {
        self.driver_checker = Some(checker);
        self.state.set_driver_check(DriverCheck::Running);
    }

    /// Starts the driver check on a background thread, since it scans every published INF file.
    /// Does nothing if a check is already running or the driver has already been found.
    fn recheck_driver(&mut self, ctx: &egui::Context) {
        let is_missing = matches!(
            self.state.driver_check(),
            DriverCheck::Running | DriverCheck::Done(Some(DriverProblem::NotInstalled))
        );
        let Some(checker) = self.driver_checker.clone() else {
            return;
        };
        if !is_missing || self.driver_check.is_some() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        let ctx = ctx.clone();
        thread::spawn(move || {
            let _ = sender.send(checker());
            ctx.request_repaint();
        });
        self.driver_check = Some(receiver);
    }

    fn poll_driver_check(&mut self) {
        let problem = match self.driver_check.as_ref().map(Receiver::try_recv) {
            Some(Ok(problem)) => problem,
            // The driver check panicked. Treat the driver as missing to keep CH555 flashing
            // blocked; the check will rerun when the window regains focus.
            Some(Err(TryRecvError::Disconnected)) => Some(DriverProblem::NotInstalled),
            Some(Err(TryRecvError::Empty)) | None => return,
        };
        self.driver_check = None;
        self.state.set_driver_check(DriverCheck::Done(problem));
    }

    pub fn choose(&mut self, choice: Choice) {
        match choice {
            Choice::Firmware(path) => self.state.open(&path),
            Choice::Settings(path) => self.state.select_settings(Settings::File(path)),
            Choice::Folder(path) => self.state.folder = path,
            Choice::Log(path) => self.state.save_log(&path),
            Choice::ViaDefinition(path) => self.state.save_via_definition(&path),
        }
    }

    /// Opens a file dialog on a background thread so it doesn't block the UI.
    fn ask(
        &mut self,
        ctx: &egui::Context,
        frame: &eframe::Frame,
        ask: impl FnOnce(FileDialog) -> Option<Choice> + Send + 'static,
    ) {
        let (sender, receiver) = mpsc::channel();
        let dialog = FileDialog::new().set_parent(frame);
        let ctx = ctx.clone();
        thread::spawn(move || {
            let _ = sender.send(ask(dialog));
            ctx.request_repaint();
        });
        self.dialog = Some(receiver);
    }

    /// Installs the udev rules on a background thread because `pkexec` blocks until the password
    /// dialog closes.
    #[cfg(target_os = "linux")]
    fn install_rules(&mut self, ctx: &egui::Context) {
        let (sender, receiver) = mpsc::channel();
        let ctx = ctx.clone();
        thread::spawn(move || {
            let _ = sender.send(udev::install());
            ctx.request_repaint();
        });
        self.rules_install = Some(receiver);
    }

    #[cfg(target_os = "linux")]
    fn poll_rules_install(&mut self) {
        let result = match self.rules_install.as_ref().map(Receiver::try_recv) {
            Some(Ok(result)) => result,
            Some(Err(TryRecvError::Disconnected)) => Err(InstallError::Canceled),
            Some(Err(TryRecvError::Empty)) | None => return,
        };
        self.rules_install = None;
        if let Err(InstallError::Failed(reason)) = result {
            self.state.details.push(reason.clone());
            self.state.error = Some(rules_notice(reason));
        }
        self.state.set_rules_missing(!udev::missing().is_empty());
    }

    fn keyboard(&mut self, ui: &mut Ui) {
        row(ui, "Keyboard", |ui, label| {
            let Some(keyboard) = self.state.keyboard().cloned() else {
                if self.state.keyboards().is_empty() {
                    let help = Cause::NoKeyboard.help().unwrap_or_default();
                    ui.label(format!("{}.", Cause::NoKeyboard));
                    ui.label(RichText::new(help).weak());
                } else {
                    ui.label("Multiple keyboards found. Unplug all but the one you want to use.");
                }
                return;
            };
            let selected = self
                .state
                .model()
                .map_or("Select your keyboard", |model| model.name);
            let is_known = keyboard.model().is_some();
            let blocker = self.state.back_up_blocker();
            let size = vec2(ui.available_width(), ui.spacing().interact_size.y);
            ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
                let back_up = ui.add_enabled_ui(blocker.is_none(), |ui| {
                    ui.add_sized([BUTTON_WIDTH, size.y], Button::new("Back up"))
                });
                if back_up.inner.clicked() {
                    self.state.back_up();
                }
                ui.add_enabled_ui(!is_known, |ui| {
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ComboBox::from_id_salt("keyboard")
                            .width(ui.available_width())
                            .selected_text(selected)
                            .show_ui(ui, |ui| {
                                for model in &keyboard.keyboards {
                                    let is_selected = self.state.model() == Some(model);
                                    if ui.selectable_label(is_selected, model.name).clicked() {
                                        self.state.select_model(model);
                                    }
                                }
                            })
                            .response
                            .labelled_by(label);
                    });
                });
            });
            let status = if keyboard.running.is_bootloader() {
                keyboard.running.to_string()
            } else {
                format!("running {}", keyboard.running)
            };
            let status = format!("Connected, {status} ({})", keyboard.device.id);
            ui.label(RichText::new(status).weak());
            // Skip this label when it matches `flash_blocker()` (such as missing udev rules), since
            // the status line above the bottom buttons already shows it. Also hide the label while
            // a job runs, matching that status line, because flashing puts the keyboard into its
            // bootloader.
            let shows_blocker = !self.state.is_running() && blocker != self.state.flash_blocker();
            if let Some(reason) = blocker.filter(|_| shows_blocker) {
                ui.label(RichText::new(reason).weak());
            }
        });
    }

    fn firmware(&mut self, ui: &mut Ui, frame: &eframe::Frame) {
        row(ui, "Firmware", |ui, label| {
            let name = self.state.file().map_or("", |file| file.name.as_str());
            if field_with_button(ui, name, "Open...") {
                self.ask(ui.ctx(), frame, |dialog| {
                    dialog
                        .set_title("Open firmware")
                        .add_filter("Firmware", &["zip", "bin", "hex"])
                        .pick_file()
                        .map(Choice::Firmware)
                });
            }
            let Some(file) = self.state.file() else {
                return;
            };
            if let Err(error) = &file.contents {
                ui.colored_label(ui.visuals().error_fg_color, error);
                return;
            }
            let mut selected = None;
            if let Some((release, index)) = file.release() {
                let definition = self.state.via_definition();
                let saves_definition = with_button(
                    ui,
                    definition.map(|_| ("Save VIA definition...", FLASH_BUTTON_WIDTH)),
                    |ui| {
                        ComboBox::from_id_salt("keymap")
                            .width(ui.available_width())
                            .selected_text(&release.keymaps[index].name)
                            .show_ui(ui, |ui| {
                                for (other, keymap) in release.keymaps.iter().enumerate() {
                                    let name = ui.selectable_label(other == index, &keymap.name);
                                    if name.clicked() {
                                        selected = Some(other);
                                    }
                                }
                            })
                            .response
                            .labelled_by(label);
                    },
                );
                if let Some(definition) = definition.filter(|_| saves_definition) {
                    let name = definition.file_name.clone();
                    let folder = self.state.folder.clone();
                    self.ask(ui.ctx(), frame, |dialog| {
                        dialog
                            .set_title("Save VIA definition")
                            .set_directory(folder)
                            .set_file_name(name)
                            .save_file()
                            .map(Choice::ViaDefinition)
                    });
                }
            }
            if let Some(index) = selected {
                self.state.select_keymap(index);
            }
            if let Some(firmware) = self.state.firmware() {
                let is_for_one_model = firmware.keyboards().len() == 1;
                if !self.state.firmware_matches() {
                    ui.colored_label(ui.visuals().error_fg_color, format!("This is {firmware}."));
                } else if is_for_one_model {
                    ui.label(RichText::new(format!("This is {firmware}.")).weak());
                } else {
                    let text = format!("This is {}.", firmware.contents());
                    ui.label(RichText::new(text).weak());
                }
            }
        });
    }

    fn settings(&mut self, ui: &mut Ui, frame: &eframe::Frame) {
        if !self.state.offers_settings() {
            return;
        }
        row(ui, "Settings", |ui, label| {
            let current = self.state.settings();
            let backup = "Settings in this backup";
            let keep = "Keep current settings";
            let reset = "Reset to defaults";
            let text = match &current {
                None => "Select settings".to_owned(),
                Some(Settings::Backup) => backup.to_owned(),
                Some(Settings::Keep) => keep.to_owned(),
                Some(Settings::Reset) => reset.to_owned(),
                Some(Settings::File(path)) => {
                    let name = path.file_name().unwrap_or_default();
                    format!("Load {}", name.display())
                }
            };
            let is_backup = self
                .state
                .firmware()
                .is_some_and(|firmware| firmware.kind() == Kind::Backup);
            let can_keep = self.state.can_keep_settings();
            let keep_blocker = self.state.keep_blocker().map(str::to_owned);
            let mut opens_file = false;
            ComboBox::from_id_salt("settings")
                .width(ui.available_width())
                .selected_text(text)
                .show_ui(ui, |ui| {
                    let mut option = |ui: &mut Ui, text, settings: Settings| {
                        let is_selected = current.as_ref() == Some(&settings);
                        if ui.selectable_label(is_selected, text).clicked() {
                            self.state.select_settings(settings);
                        }
                    };
                    if is_backup {
                        option(ui, backup, Settings::Backup);
                    }
                    if can_keep || keep_blocker.is_some() {
                        ui.add_enabled_ui(can_keep, |ui| option(ui, keep, Settings::Keep));
                    }
                    option(ui, reset, Settings::Reset);
                    let is_file = matches!(current, Some(Settings::File(_)));
                    opens_file = ui
                        .selectable_label(is_file, "Load from a file...")
                        .clicked();
                })
                .response
                .labelled_by(label);
            if opens_file {
                let folder = self.state.folder.clone();
                self.ask(ui.ctx(), frame, |dialog| {
                    dialog
                        .set_title("Open a backup with the settings to load")
                        .set_directory(folder)
                        .add_filter("Backups", &["bin"])
                        .pick_file()
                        .map(Choice::Settings)
                });
            }
            if let Some(error) = self.state.settings_error() {
                ui.colored_label(ui.visuals().error_fg_color, error);
            } else if let Some(reason) = keep_blocker {
                ui.label(RichText::new(reason).weak());
            }
        });
    }

    fn folder(&mut self, ui: &mut Ui, frame: &eframe::Frame) {
        row(ui, "Backup folder", |ui, _| {
            let folder = self.state.folder.display().to_string();
            if field_with_button(ui, &folder, "Change...") {
                self.ask(ui.ctx(), frame, |dialog| {
                    dialog
                        .set_title("Choose where to save backups and settings")
                        .set_directory(folder)
                        .pick_folder()
                        .map(Choice::Folder)
                });
            }
            let is_stock = |keyboard: &Connected| keyboard.running == Running::Stock;
            if self.state.keyboard().is_some_and(is_stock) {
                ui.checkbox(
                    &mut self.state.backs_up,
                    "Back up stock firmware before flashing",
                );
            }
        });
    }

    fn buttons(&mut self, ui: &mut Ui, is_idle: bool) {
        let is_running = self.state.is_running();
        let flash_blocker = self.state.flash_blocker();
        if !is_running {
            ui.label(RichText::new(flash_blocker.as_deref().unwrap_or_default()).weak());
        }
        ui.horizontal(|ui| {
            let details = Button::new("Details").selected(self.shows_details);
            if ui.add_sized(button_size(ui), details).clicked() {
                self.toggle_details(ui.ctx());
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if is_running {
                    let can_cancel = self.state.run().is_some_and(Run::can_cancel);
                    let cancel = ui.add_enabled_ui(can_cancel, |ui| {
                        ui.add_sized(button_size(ui), Button::new("Cancel"))
                    });
                    if cancel.inner.clicked() {
                        self.state.cancel();
                    }
                    return;
                }
                let flash = Button::new(RichText::new(self.flash_label()).strong())
                    .min_size(vec2(FLASH_BUTTON_WIDTH, button_size(ui).y));
                if ui
                    .add_enabled(is_idle && flash_blocker.is_none(), flash)
                    .clicked()
                {
                    self.state.flash();
                }
                #[cfg(target_os = "linux")]
                if self.state.rules_missing() {
                    let install = Button::new("Install udev rules...")
                        .min_size(vec2(FLASH_BUTTON_WIDTH, button_size(ui).y));
                    let can_install = is_idle && self.rules_install.is_none();
                    if ui.add_enabled(can_install, install).clicked() {
                        self.install_rules(ui.ctx());
                    }
                }
                if let Some(problem) = self.state.driver_problem() {
                    let label = match problem {
                        DriverProblem::NotInstalled => DRIVER_STEPS,
                        DriverProblem::Emulated => ARM64_VERSION,
                    };
                    let steps =
                        Button::new(label).min_size(vec2(FLASH_BUTTON_WIDTH, button_size(ui).y));
                    if ui.add_enabled(is_idle, steps).clicked() {
                        self.state.error = Some(driver_notice(problem));
                    }
                }
            });
        });
    }

    fn flash_label(&self) -> &'static str {
        self.state.action().map_or("Flash", Action::label)
    }

    fn toggle_details(&mut self, ctx: &egui::Context) {
        self.shows_details = !self.shows_details;
        let size = ctx.content_rect().size();
        let height = if self.shows_details {
            size.y + DETAILS_HEIGHT
        } else {
            size.y - DETAILS_HEIGHT
        };
        ctx.send_viewport_cmd(ViewportCommand::InnerSize(vec2(size.x, height)));
    }

    fn details(&mut self, ui: &mut Ui, frame: &eframe::Frame) {
        let can_save = self.dialog.is_none() && !self.state.is_running();
        let saves_log = ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            let size = vec2(FLASH_BUTTON_WIDTH, button_size(ui).y);
            let save = ui.add_enabled_ui(can_save, |ui| {
                ui.add_sized(size, Button::new("Save USB log..."))
            });
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                Frame::canvas(ui.style()).inner_margin(6).show(ui, |ui| {
                    ScrollArea::vertical()
                        .auto_shrink(false)
                        .stick_to_bottom(true)
                        .show(ui, |ui| log(ui, &self.state.details.join("\n")));
                });
            });
            save.inner.clicked()
        });
        if saves_log.inner {
            let date = LocalTime::now().date();
            let name = format!("{}_{date}.log", env!("CARGO_PKG_NAME"));
            let folder = self.state.folder.clone();
            self.ask(ui.ctx(), frame, |dialog| {
                dialog
                    .set_title("Save USB log")
                    .set_directory(folder)
                    .set_file_name(name)
                    .save_file()
                    .map(Choice::Log)
            });
        }
    }

    fn close_requested(&mut self, ctx: &egui::Context) {
        let can_close = match self.closing() {
            Closing::Allowed => true,
            Closing::AsksFirst => self.closes_anyway,
            Closing::Blocked => false,
        };
        if !can_close {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.asks_to_close = true;
            // Reset any prior "Close anyway" confirmation so it does not apply to this close
            // request.
            self.closes_anyway = false;
        }
    }

    fn closing(&self) -> Closing {
        self.state.run().map(Run::closing).unwrap_or_default()
    }

    fn questions(&mut self, ctx: &egui::Context) {
        let warnings = self.state.run().and_then(|run| run.question.clone());
        if let Some(warnings) = warnings {
            let title = format!("{}?", self.flash_label());
            if let Some(answer) = question(ctx, &title, &warnings, "Continue", "Cancel") {
                self.state.answer(answer);
            }
        } else if self.asks_to_close {
            match self.closing() {
                Closing::Allowed => self.asks_to_close = false,
                Closing::AsksFirst => {
                    let text = "The keyboard won't work until it's flashed.".to_owned();
                    match question(ctx, "Close the app?", &[text], "Close anyway", "Keep open") {
                        Some(true) => {
                            self.closes_anyway = true;
                            ctx.send_viewport_cmd(ViewportCommand::Close);
                        }
                        Some(false) => self.asks_to_close = false,
                        None => {}
                    }
                }
                Closing::Blocked => {
                    let text = "The keyboard's flash memory is in use. Wait for this step to finish \
                                before closing the window.";
                    if notice(ctx, "Can't close yet", text, None) {
                        self.asks_to_close = false;
                    }
                }
            }
        } else if let Some(error) = &self.state.error
            && notice(ctx, error.title, &error.text, error.command.as_deref())
        {
            self.state.error = None;
            // The user may have installed the rules in a terminal while the notice was open.
            #[cfg(target_os = "linux")]
            if self.state.rules_missing() {
                self.state.set_rules_missing(!udev::missing().is_empty());
            }
            self.recheck_driver(ctx);
        }
    }
}

fn button_size(ui: &Ui) -> Vec2 {
    vec2(BUTTON_WIDTH, ui.spacing().interact_size.y + 6.0)
}

/// Draws a label on the left and `contents` to its right, passing the label's ID.
fn row(ui: &mut Ui, label: &str, contents: impl FnOnce(&mut Ui, Id)) {
    ui.horizontal_top(|ui| {
        let height = button_size(ui).y;
        let label = ui.allocate_ui_with_layout(
            vec2(LABEL_WIDTH, height),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_min_size(vec2(LABEL_WIDTH, height));
                ui.label(label).id
            },
        );
        ui.vertical(|ui| {
            ui.spacing_mut().interact_size.y = height;
            ui.spacing_mut().item_spacing.y = 4.0;
            contents(ui, label.inner);
        });
    });
}

/// Draws contents with an optional button to the right. Returns whether the button was clicked.
fn with_button(ui: &mut Ui, button: Option<(&str, f32)>, contents: impl FnOnce(&mut Ui)) -> bool {
    let size = vec2(ui.available_width(), ui.spacing().interact_size.y);
    ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
        let clicked = button.is_some_and(|(text, width)| {
            ui.add_sized([width, size.y], Button::new(text)).clicked()
        });
        ui.with_layout(Layout::left_to_right(Align::Center), contents);
        clicked
    })
    .inner
}

fn field_with_button(ui: &mut Ui, text: &str, button: &str) -> bool {
    with_button(ui, Some((button, BUTTON_WIDTH)), |ui| {
        let height = ui.spacing().interact_size.y;
        let visuals = &ui.visuals().widgets.noninteractive;
        Frame::new()
            .fill(ui.visuals().extreme_bg_color)
            .stroke(visuals.bg_stroke)
            .corner_radius(visuals.corner_radius)
            .inner_margin(egui::Margin::symmetric(6, 0))
            .show(ui, |ui| {
                ui.set_min_size(vec2(ui.available_width(), height - 2.0));
                ui.add(Label::new(text).truncate());
            });
    })
}

fn show_run(ui: &mut Ui, run: &Run) {
    ui.visuals_mut().indent_has_left_vline = false;
    for (index, stage) in run.stages.iter().enumerate() {
        let is_current = index == run.stage;
        ui.horizontal(|ui| {
            let text = RichText::new(format!("{}. {}", index + 1, stage.label()));
            ui.label(if index > run.stage { text.weak() } else { text });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if index < run.stage {
                    ui.label("Done");
                } else if is_current && run.is_canceling {
                    ui.label("Canceling");
                } else if is_current && run.result.is_none() {
                    ui.label(match run.progress {
                        Some(progress) => format!("{}: {:.0}%", run.step, progress * 100.0),
                        None => run.step.to_owned(),
                    });
                }
            });
        });
        for (_, path) in run.saved.iter().filter(|(stage, _)| *stage == index) {
            ui.indent(path, |ui| {
                ui.label(RichText::new(format!("Saved to {}", path.display())).weak());
            });
        }
    }
    match &run.result {
        None => {
            if let Some(prompt) = &run.prompt {
                ui.label(RichText::new(prompt).heading());
            } else if let Some(progress) = run.progress {
                ui.add(ProgressBar::new(progress));
            } else if run.question.is_none() {
                ui.spinner();
            }
        }
        Some(Ok(())) => {}
        Some(Err(Stop::Canceled)) => {
            ui.label("Canceled");
        }
        Some(Err(Stop::Failed(failure))) => {
            ui.colored_label(ui.visuals().error_fg_color, &failure.message);
            for help in &failure.help {
                label_with_link(ui, help);
            }
        }
    }
}

/// Draws read-only text with a context menu for copying.
fn log(ui: &mut Ui, mut text: &str) {
    let id = Id::unique("log");
    let selection = TextEditState::load(ui.ctx(), id).and_then(|state| state.cursor.char_range());
    let TextEditOutput {
        response,
        mut state,
        ..
    } = TextEdit::multiline(&mut text)
        .id(id)
        .frame(Frame::NONE)
        .text_color(ui.visuals().text_color())
        .desired_width(f32::INFINITY)
        .min_size(ui.available_size())
        .show(ui);
    // egui moves the text cursor on any mouse button, which would clear the selection.
    if ui.input(|input| input.pointer.secondary_down() || input.pointer.secondary_pressed()) {
        state.cursor.set_char_range(selection);
        state.clone().store(ui.ctx(), id);
    }
    response.context_menu(|ui| {
        // The selection is only visible while the text has focus.
        ui.memory_mut(|memory| memory.request_focus(id));
        if ui.button("Select All").clicked() {
            let all = CCursorRange::select_all_str(text);
            state.cursor.set_char_range(Some(all));
            state.store(ui.ctx(), id);
        }
        let selected = selection.map_or("", |range| range.slice_str(text));
        let copy = ui.add_enabled(!selected.is_empty(), Button::new("Copy"));
        if copy.clicked() {
            ui.copy_text(selected.to_owned());
        }
    });
}

/// Draws text that may end with a URL.
fn label_with_link(ui: &mut Ui, text: &str) {
    match text.find("https://") {
        Some(start) => {
            ui.label(&text[..start]);
            ui.hyperlink(&text[start..]);
        }
        None => {
            ui.label(text);
        }
    }
}

/// Shows a modal prompt. Returns `None` until the user answers.
fn question(
    ctx: &egui::Context,
    title: &str,
    text: &[String],
    yes: &str,
    no: &str,
) -> Option<bool> {
    modal(ctx, title, text, |ui| {
        let no = ui.add_sized(button_size(ui), Button::new(no)).clicked();
        let yes = ui.add_sized(button_size(ui), Button::new(yes)).clicked();
        (yes || no).then_some(yes)
    })
}

/// Displays a modal notice and returns `true` if the user dismissed it.
///
/// Paragraphs in `text` may end with a URL, which is rendered as a link. When `command` is `Some`,
/// it is shown in a read-only text box with a copy button.
fn notice(ctx: &egui::Context, title: &str, text: &str, command: Option<&str>) -> bool {
    modal_with(ctx, title, |ui| {
        for paragraph in text.split("\n\n") {
            label_with_link(ui, paragraph);
        }
        if let Some(mut command) = command {
            ui.add(
                TextEdit::singleline(&mut command)
                    .code_editor()
                    .desired_width(f32::INFINITY),
            );
        }
        ui.add_space(4.0);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let ok = ui.add_sized(button_size(ui), Button::new("OK")).clicked();
            let copy = Button::new("Copy command").min_size(button_size(ui));
            if let Some(command) = command
                && ui.add(copy).clicked()
            {
                ui.ctx().copy_text(command.to_owned());
            }
            ok
        })
        .inner
    })
}

/// Draws a modal with `buttons` laid out from right to left.
fn modal<T>(
    ctx: &egui::Context,
    title: &str,
    text: &[impl AsRef<str>],
    buttons: impl FnOnce(&mut Ui) -> T,
) -> T {
    modal_with(ctx, title, |ui| {
        for text in text {
            ui.label(text.as_ref());
        }
        ui.add_space(4.0);
        ui.with_layout(Layout::right_to_left(Align::Center), buttons)
            .inner
    })
}

/// Draws a modal with `title` as the heading and `contents` below it.
fn modal_with<T>(ctx: &egui::Context, title: &str, contents: impl FnOnce(&mut Ui) -> T) -> T {
    let frame = Frame::popup(&ctx.global_style()).inner_margin(20);
    Modal::new(Id::unique("modal"))
        .frame(frame)
        .show(ctx, |ui| {
            ui.set_width(SIZE.x * 0.7);
            ui.spacing_mut().item_spacing.y = 12.0;
            ui.heading(title);
            contents(ui)
        })
        .inner
}

/// Builds the notice shown by the "Driver steps..." and "ARM64 version..." buttons.
fn driver_notice(problem: DriverProblem) -> Notice {
    match problem {
        DriverProblem::NotInstalled => Notice {
            title: "Install the libusb-win32 driver",
            text: format!(
                "Flashing this keyboard requires the libusb-win32 driver. Install it with Zadig, \
                 which asks for administrator rights.\n\n\
                 {ZADIG_STEPS}\n\n\
                 Zadig: https://zadig.akeo.ie\n\n\
                 Full instructions: \
                 https://github.com/mdmower/qmk-8051/blob/mcs51/docs/wch_isp_bootloader.md\n\n\
                 The app checks for the driver again when you close this notice or switch back \
                 to this window."
            ),
            command: None,
        },
        DriverProblem::Emulated => Notice {
            title: "Download the ARM64 version",
            text: "This PC runs Windows on ARM, and this copy of QMK-8051 Flash Tool is the x64 \
                   version. On this PC, the libusb-win32 driver includes only an ARM64 library, \
                   and only the ARM64 version of the app can load it. Flashing this keyboard \
                   requires that library.\n\n\
                   Download the ARM64 version: \
                   https://github.com/mdmower/qmk-8051-flash-tool/releases"
                .to_owned(),
            command: None,
        },
    }
}

/// Returns the current executable's file name, falling back to the package name; the two differ if
/// the user renamed the downloaded file.
#[cfg(target_os = "linux")]
fn program_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|path| Some(path.file_name()?.to_string_lossy().into_owned()))
        .unwrap_or_else(|| env!("CARGO_PKG_NAME").to_owned())
}

/// Builds the notice shown when `pkexec` fails to install the udev rules, including the `sudo`
/// command to run `install-udev-rules` from a terminal.
#[cfg(target_os = "linux")]
fn rules_notice(reason: String) -> Notice {
    let run = "To install the rules, open a terminal to the directory with this application and \
               run the below command. After rules are installed, click OK in this dialog and the \
               application will recheck the rule installation status.";
    Notice {
        title: "Couldn't install the udev rules",
        text: format!("{reason}\n\n{run}"),
        command: Some(format!(
            "sudo {} {}",
            flash_core::shell::posix(&format!("./{}", program_name())),
            udev::COMMAND
        )),
    }
}
