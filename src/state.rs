// SPDX-License-Identifier: GPL-3.0-or-later

//! Window state and user selections.

use std::fs;
use std::path::{Path, PathBuf};

use flash_core::image::Kind;
use flash_core::release::ViaDefinition;
use flash_core::{
    Cause, Connected, DriverProblem, Event, Firmware, FirmwareFile, Keyboard, Mcu, Release,
    Running, files, operation, settings,
};

use crate::job::{self, Action, Job, Settings, Stage, Stop};
use crate::worker::{Command, Message, Readable, Worker};

/// Default keymap selected when opening a release zip.
const DEFAULT_KEYMAP: &str = "via";

const KEEP_IN_BOOTLOADER: &str = "Settings can only be read while the keyboard is running QMK. To \
    keep them, unplug the keyboard and plug it back in.";
const KEEP_OLD_FIRMWARE: &str = "The firmware on this keyboard is too old for the app to read its \
    settings. Flashing will reset them, including any VIA layout and macros.";

pub struct State {
    worker: Worker,
    keyboards: Vec<Connected>,
    model: Option<&'static Keyboard>,
    /// Port of the keyboard that `model` applies to; retained after disconnect.
    port: String,
    file: Option<OpenFile>,
    settings: SettingsChoice,
    pub backs_up: bool,
    /// Where to save backups and settings.
    pub folder: PathBuf,
    /// The current job, or the last one if none is running.
    run: Option<Run>,
    /// Summary of events since the app started.
    pub details: Vec<String>,
    /// Error unrelated to a job.
    pub error: Option<Notice>,
    /// Whether any required udev rules are missing.
    rules_missing: bool,
    driver: DriverCheck,
    /// Result of checking whether the connected QMK keyboard can be read, or `None` if not yet
    /// checked.
    readable: Option<Readable>,
    is_checking: bool,
}

/// Status of the Windows driver check for the WCH bootloader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriverCheck {
    Running,
    Done(Option<DriverProblem>),
}

pub struct Notice {
    pub title: &'static str,
    pub text: String,
    /// Shell command for the user to copy into a terminal.
    pub command: Option<String>,
}

pub struct OpenFile {
    pub name: String,
    pub contents: Result<FirmwareFile, String>,
    /// Index of the selected keymap in a release zip.
    keymap: usize,
}

#[derive(Default)]
struct SettingsChoice {
    /// User's settings choice, or `None` to use the default for the current keyboard.
    selected: Option<Settings>,
    /// Why the selected settings file can't be used.
    error: Option<String>,
    /// Whether the selected backup's settings can be replaced.
    is_replaceable: bool,
}

impl State {
    pub fn new(worker: Worker, folder: PathBuf) -> Self {
        Self {
            worker,
            keyboards: Vec::new(),
            model: None,
            port: String::new(),
            file: None,
            settings: SettingsChoice::default(),
            backs_up: true,
            folder,
            run: None,
            details: vec![crate::version()],
            error: None,
            rules_missing: false,
            driver: DriverCheck::Done(None),
            readable: None,
            is_checking: false,
        }
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn rules_missing(&self) -> bool {
        self.rules_missing
    }

    /// Updates whether udev rules are missing, clearing any cached readability result when that
    /// state changes. While rules are missing, no check runs and "Keep current settings" is not
    /// offered; once they are installed, the check runs again because an earlier check could not
    /// open the device.
    pub fn set_rules_missing(&mut self, missing: bool) {
        if missing == self.rules_missing {
            return;
        }
        self.rules_missing = missing;
        if missing {
            self.details.push(Cause::MissingUdevRules.to_string());
        } else {
            self.details.push("udev rules installed".to_owned());
        }
        self.readable = None;
        self.is_checking = false;
        self.check_readable();
    }

    pub fn driver_check(&self) -> DriverCheck {
        self.driver
    }

    pub fn set_driver_check(&mut self, check: DriverCheck) {
        if check == self.driver {
            return;
        }
        match check {
            DriverCheck::Done(Some(problem)) => {
                self.details.push(Cause::Driver(problem).to_string());
            }
            DriverCheck::Done(None) if matches!(self.driver, DriverCheck::Done(Some(_))) => {
                self.details.push("libusb-win32 driver found".to_owned());
            }
            _ => {}
        }
        self.driver = check;
    }

    /// Returns any driver problem that prevents flashing the connected keyboard.
    pub fn driver_problem(&self) -> Option<DriverProblem> {
        let DriverCheck::Done(Some(problem)) = self.driver else {
            return None;
        };
        self.keyboard()
            .is_some_and(|keyboard| problem.blocks(keyboard))
            .then_some(problem)
    }

    /// Processes all messages sent by the worker since the last call.
    pub fn update(&mut self) {
        while let Ok(message) = self.worker.messages.try_recv() {
            self.handle(message);
        }
    }

    pub fn handle(&mut self, message: Message) {
        match message {
            Message::Keyboards(keyboards) => self.keyboards_changed(keyboards),
            Message::Readable(keyboard, readable) => {
                if self.keyboard() == Some(&keyboard) {
                    self.readable = Some(readable);
                    self.is_checking = false;
                }
            }
            Message::Finished(result) => self.finished(result),
            message => {
                if let Some(run) = &mut self.run {
                    self.details.extend(run.handle(message));
                }
            }
        }
    }

    pub fn keyboards(&self) -> &[Connected] {
        &self.keyboards
    }

    /// Returns the connected keyboard if exactly one is connected.
    pub fn keyboard(&self) -> Option<&Connected> {
        match self.keyboards.as_slice() {
            [keyboard] => Some(keyboard),
            _ => None,
        }
    }

    fn keyboards_changed(&mut self, keyboards: Vec<Connected>) {
        if keyboards == self.keyboards {
            return;
        }
        for keyboard in &keyboards {
            if !self.keyboards.contains(keyboard) {
                let id = keyboard.device.id;
                self.details
                    .push(format!("Connected: {} ({id})", keyboard.running));
            }
        }
        self.keyboards = keyboards;
        self.readable = None;
        self.is_checking = false;
        let Some(keyboard) = self.keyboard() else {
            return;
        };
        let port = keyboard.device.port.clone();
        // A keyboard entering its bootloader is still the same model; stock firmware could be a
        // different keyboard plugged into the same port.
        let is_same = port == self.port && keyboard.running.is_bootloader();
        self.model = keyboard.model().or_else(|| {
            self.model
                .filter(|model| is_same && keyboard.keyboards.contains(model))
        });
        self.port = port;
        self.check_readable();
    }

    pub fn model(&self) -> Option<&'static Keyboard> {
        self.keyboard().and(self.model)
    }

    pub fn select_model(&mut self, model: &'static Keyboard) {
        self.model = Some(model);
    }

    pub fn file(&self) -> Option<&OpenFile> {
        self.file.as_ref()
    }

    pub fn open(&mut self, path: &Path) {
        let contents = files::read(path)
            .map_err(|error| error.error.to_string())
            .and_then(|data| {
                FirmwareFile::parse(&data, &path.to_string_lossy())
                    .map_err(|error| error.to_string())
            });
        let keymap = match &contents {
            Ok(FirmwareFile::Release(release)) => release
                .keymaps
                .iter()
                .position(|keymap| keymap.name == DEFAULT_KEYMAP)
                .unwrap_or_default(),
            _ => 0,
        };
        self.file = Some(OpenFile {
            name: path.file_name().unwrap_or_default().display().to_string(),
            contents,
            keymap,
        });
        self.firmware_changed();
    }

    pub fn select_keymap(&mut self, index: usize) {
        if let Some(file) = &mut self.file {
            file.keymap = index;
        }
        self.firmware_changed();
    }

    fn firmware_changed(&mut self) {
        if !self.is_running() {
            self.run = None;
        }
        self.settings.is_replaceable = self.firmware().is_some_and(|firmware| {
            firmware.kind() == Kind::Backup && settings::reset(firmware).is_ok()
        });
        self.check_settings_file();
    }

    pub fn firmware(&self) -> Option<&Firmware> {
        self.file.as_ref()?.firmware()
    }

    /// Returns whether the selected firmware matches the connected keyboard's USB ID and the
    /// selected model, if any.
    pub fn firmware_matches(&self) -> bool {
        match (self.firmware(), self.keyboard()) {
            (Some(firmware), Some(keyboard)) => {
                operation::check_match(firmware, keyboard).is_ok()
                    && self
                        .model
                        .is_none_or(|model| firmware.keyboards().contains(&model))
            }
            _ => true,
        }
    }

    pub fn action(&self) -> Option<Action> {
        Some(Action::new(self.firmware()?, self.keyboard()?.running))
    }

    /// Reports whether the UI should offer a settings choice for the selected firmware. Only QMK
    /// firmware has settings, and backups only offer a choice if their settings can be replaced.
    pub fn offers_settings(&self) -> bool {
        self.model().is_some()
            && self.firmware().is_some_and(|firmware| {
                firmware.is_qmk()
                    && (firmware.kind() == Kind::Firmware || self.settings.is_replaceable)
            })
            && self.firmware_matches()
    }

    fn is_backup(&self) -> bool {
        self.firmware()
            .is_some_and(|firmware| firmware.kind() == Kind::Backup)
    }

    pub fn can_keep_settings(&self) -> bool {
        self.keyboard()
            .is_some_and(|keyboard| keyboard.running == Running::Qmk)
            && self.readable == Some(Readable::Yes)
    }

    /// Returns the reason "Keep current settings" is disabled, or `None` if it is available or not
    /// shown.
    pub fn keep_blocker(&self) -> Option<&str> {
        if !self.offers_settings() {
            return None;
        }
        match self.keyboard()?.running {
            Running::Qmk => match self.readable.as_ref()? {
                Readable::Yes => None,
                Readable::OldFirmware => Some(KEEP_OLD_FIRMWARE),
                Readable::No(reason) => Some(reason),
            },
            Running::WchBootloader | Running::SinowealthBootloader => Some(KEEP_IN_BOOTLOADER),
            // The keyboard has never run QMK.
            Running::Stock | Running::EvisionBootloader => None,
        }
    }

    /// Returns the settings to flash, or `None` if the current settings couldn't be read and the
    /// user must pick them.
    pub fn settings(&self) -> Option<Settings> {
        let default = if self.is_backup() {
            Some(Settings::Backup)
        } else if !self.offers_settings() {
            Some(Settings::Reset)
        } else if self.can_keep_settings() {
            Some(Settings::Keep)
        } else if matches!(self.readable, Some(Readable::No(_))) {
            None
        } else {
            Some(Settings::Reset)
        };
        match &self.settings.selected {
            _ if !self.offers_settings() => default,
            Some(Settings::Keep) if self.can_keep_settings() => Some(Settings::Keep),
            Some(selected @ (Settings::Reset | Settings::File(_))) => Some(selected.clone()),
            _ => default,
        }
    }

    pub fn select_settings(&mut self, settings: Settings) {
        self.settings.selected = Some(settings);
        self.check_settings_file();
    }

    pub fn settings_error(&self) -> Option<&str> {
        let error = self.settings.error.as_deref()?;
        matches!(self.settings(), Some(Settings::File(_))).then_some(error)
    }

    fn check_settings_file(&mut self) {
        self.settings.error = match (&self.settings.selected, self.firmware()) {
            (Some(Settings::File(path)), Some(firmware)) => match files::read(path) {
                Ok(data) => settings::merge(firmware, &data)
                    .err()
                    .map(|error| error.to_string()),
                Err(error) => Some(error.error.to_string()),
            },
            _ => None,
        };
    }

    /// Starts checking whether the app can read a keyboard running QMK. Only CH555 keyboards need
    /// this check: the app reads their flash over raw HID from QMK firmware, whereas SH68F90A
    /// keyboards are read through their bootloader.
    fn check_readable(&mut self) {
        let Some(keyboard) = self.keyboard() else {
            return;
        };
        if keyboard.running != Running::Qmk
            || self.readable.is_some()
            || self.is_checking
            || self.rules_missing
        {
            return;
        }
        if keyboard.mcu == Mcu::Sh68f90a {
            self.readable = Some(Readable::Yes);
        } else {
            self.worker.send(Command::CheckReadable(keyboard.clone()));
            self.is_checking = true;
        }
    }

    /// Returns why the keyboard can't be flashed yet.
    pub fn flash_blocker(&self) -> Option<String> {
        if self.rules_missing {
            return Some(Cause::MissingUdevRules.to_string());
        }
        let keyboard = match self.connected_keyboard() {
            Ok(keyboard) => keyboard,
            Err(reason) => return Some(reason),
        };
        if keyboard.mcu == Mcu::Ch555 && self.driver == DriverCheck::Running {
            return Some("Checking for the libusb-win32 driver".to_owned());
        }
        if let Some(problem) = self.driver_problem() {
            return Some(Cause::Driver(problem).to_string());
        }
        if self.firmware().is_none() {
            return Some("Open a firmware file".to_owned());
        }
        if self.model.is_none() {
            return Some("Select your keyboard. Check the label for the model.".to_owned());
        }
        if !self.firmware_matches() {
            return Some(Cause::WrongFirmware.to_string());
        }
        if self.offers_settings() && keyboard.running == Running::Qmk && self.readable.is_none() {
            return Some("Checking keyboard settings".to_owned());
        }
        if self.settings().is_none() {
            return Some("Select an option under Settings".to_owned());
        }
        self.settings_error()
            .map(|_| "Choose different settings".to_owned())
    }

    /// Returns why the keyboard can't be backed up.
    pub fn back_up_blocker(&self) -> Option<String> {
        if self.rules_missing {
            return Some(Cause::MissingUdevRules.to_string());
        }
        match self.connected_keyboard() {
            Ok(keyboard) if keyboard.running.is_bootloader() => {
                Some(Cause::InBootloader.to_string())
            }
            Ok(keyboard) if keyboard.running == Running::Qmk => match &self.readable {
                None => Some("Checking the keyboard".to_owned()),
                Some(Readable::Yes) => None,
                Some(Readable::OldFirmware) => Some(Cause::OldFirmware.to_string()),
                Some(Readable::No(reason)) => Some(reason.clone()),
            },
            Ok(_) => None,
            Err(reason) => Some(reason),
        }
    }

    fn connected_keyboard(&self) -> Result<&Connected, String> {
        self.keyboard().ok_or_else(|| {
            if self.keyboards.is_empty() {
                "Connect a keyboard".to_owned()
            } else {
                "Leave only one keyboard connected".to_owned()
            }
        })
    }

    pub fn flash(&mut self) {
        if self.flash_blocker().is_some() || self.is_running() {
            return;
        }
        let (Some(keyboard), Some(model), Some(firmware), Some(settings)) = (
            self.keyboard(),
            self.model,
            self.firmware(),
            self.settings(),
        ) else {
            return;
        };
        self.start(Job::Flash(job::Flash {
            keyboard: keyboard.clone(),
            model,
            firmware: firmware.clone(),
            settings,
            backs_up: self.backs_up,
            folder: self.folder.clone(),
        }));
    }

    pub fn back_up(&mut self) {
        if self.back_up_blocker().is_some() || self.is_running() {
            return;
        }
        let Some(keyboard) = self.keyboard() else {
            return;
        };
        self.start(Job::BackUp(job::BackUp {
            keyboard: keyboard.clone(),
            model: self.model,
            folder: self.folder.clone(),
        }));
    }

    fn start(&mut self, job: Job) {
        self.worker.cancel.set(false);
        self.run = Some(Run::default());
        self.worker.send(Command::Run(job));
    }

    pub fn cancel(&mut self) {
        if let Some(run) = self.run.as_mut().filter(|run| run.can_cancel()) {
            run.is_canceling = true;
            self.worker.cancel.set(true);
        }
    }

    pub fn answer(&mut self, answer: bool) {
        if let Some(run) = &mut self.run
            && run.question.take().is_some()
        {
            self.worker.answer(answer);
        }
    }

    pub fn run(&self) -> Option<&Run> {
        self.run.as_ref()
    }

    pub fn is_running(&self) -> bool {
        self.run.as_ref().is_some_and(|run| run.result.is_none())
    }

    fn finished(&mut self, result: Result<(), Stop>) {
        match &result {
            Ok(()) => {
                self.details.push("Done".to_owned());
                if self.run.as_ref().is_some_and(|run| run.is_flashing) {
                    self.settings.selected = None;
                }
            }
            Err(Stop::Canceled) => self.details.push("Canceled".to_owned()),
            Err(Stop::Failed(failure)) => {
                self.details.push(failure.message.clone());
                if let Some(path) = &failure.settings {
                    self.settings.selected = Some(Settings::File(path.clone()));
                }
            }
        }
        if let Some(run) = &mut self.run {
            run.finish(result);
        }
        // The keyboard may now be running different firmware under the same USB ID.
        self.readable = None;
        self.is_checking = false;
        self.check_settings_file();
        self.check_readable();
    }

    pub fn save_log(&mut self, path: &Path) {
        self.write(path, &self.worker.log.contents());
    }

    pub fn save_via_definition(&mut self, path: &Path) {
        if let Some(contents) = self
            .via_definition()
            .map(|definition| definition.contents.clone())
        {
            self.write(path, &contents);
        }
    }

    fn write(&mut self, path: &Path, data: &[u8]) {
        if let Err(error) = fs::write(path, data) {
            self.error = Some(Notice {
                title: "Couldn't save file",
                text: format!("{}: {error}", path.display()),
                command: None,
            });
        }
    }

    /// Returns the VIA definition if the selected keymap needs one.
    pub fn via_definition(&self) -> Option<&ViaDefinition> {
        let (release, index) = self.file.as_ref()?.release()?;
        let definition = release.via_definition.as_ref()?;
        (release.keymaps[index].name == DEFAULT_KEYMAP).then_some(definition)
    }
}

impl OpenFile {
    fn firmware(&self) -> Option<&Firmware> {
        match self.contents.as_ref().ok()? {
            FirmwareFile::Image(firmware) => Some(firmware),
            FirmwareFile::Release(release) => Some(&release.keymaps[self.keymap].firmware),
        }
    }

    /// Returns the release and the index of the selected keymap.
    pub fn release(&self) -> Option<(&Release, usize)> {
        match self.contents.as_ref().ok()? {
            FirmwareFile::Image(_) => None,
            FirmwareFile::Release(release) => Some((release, self.keymap)),
        }
    }
}

/// Progress and outcome of a job.
#[derive(Default)]
pub struct Run {
    pub stages: Vec<Stage>,
    /// Index of the current stage.
    pub stage: usize,
    /// Current step within the stage, such as "Writing".
    pub step: &'static str,
    /// Completion of the current step, from 0.0 to 1.0.
    pub progress: Option<f32>,
    /// Action required from the user, if any.
    pub prompt: Option<String>,
    pub question: Option<Vec<String>>,
    /// Files saved so far, paired with the index of the stage that wrote each one.
    pub saved: Vec<(usize, PathBuf)>,
    /// `None` while the job is running.
    pub result: Option<Result<(), Stop>>,
    pub is_canceling: bool,
    is_flashing: bool,
    closing: Closing,
}

/// Whether the window can be closed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Closing {
    #[default]
    Allowed,
    /// The firmware is erased, but nothing is being written.
    AsksFirst,
    Blocked,
}

impl Run {
    /// Returns lines to append to the details.
    fn handle(&mut self, message: Message) -> Option<String> {
        match message {
            Message::Stages(stages) => self.stages = stages,
            Message::Start(stage) => {
                self.stage = self
                    .stages
                    .iter()
                    .position(|&other| other == stage)
                    .unwrap_or_default();
                self.step = "";
                self.progress = None;
                self.prompt = None;
                return Some(stage.label().to_owned());
            }
            Message::Event(event) => return self.event(event),
            Message::Saved(path) => {
                let line = format!("Saved to {}", path.display());
                self.saved.push((self.stage, path));
                return Some(line);
            }
            Message::Confirm(warnings) => self.question = Some(warnings),
            Message::AskForBootloader => {
                let prompt = "Press Fn+Esc on the keyboard to start the bootloader.".to_owned();
                self.prompt = Some(prompt.clone());
                return Some(prompt);
            }
            Message::Flashing => {
                self.is_flashing = true;
                // Clear the canceling state; a cancel arriving after the job's last check has no
                // effect.
                self.is_canceling = false;
                self.prompt = None;
            }
            Message::Keyboards(_) | Message::Readable(..) | Message::Finished(_) => {}
        }
        None
    }

    fn event(&mut self, event: Event) -> Option<String> {
        self.closing = match &event {
            Event::StartingBootloader
            | Event::Erasing
            | Event::Writing { .. }
            | Event::Verifying { .. } => Closing::Blocked,
            Event::Replug | Event::Retrying { .. } => Closing::AsksFirst,
            // The app still needs to write the image if the keyboard reports an error.
            Event::Checking | Event::ReleaseKeys => Closing::AsksFirst,
            Event::StartingFirmware => Closing::Allowed,
            // Reading only needs to finish if it goes through the bootloader.
            Event::Reading { .. } | Event::Detail(_) => self.closing,
        };
        if let Some((step, progress)) = event.step() {
            let is_new = step != self.step;
            self.step = step;
            self.progress = progress.map(|(done, total)| done as f32 / total as f32);
            self.prompt = None;
            return is_new.then(|| step.to_owned());
        }
        self.progress = None;
        match event {
            Event::Replug => {
                self.step = "";
                self.prompt = Some("Unplug the keyboard and plug it back in.".to_owned());
            }
            Event::ReleaseKeys => {
                self.step = "";
                self.prompt = Some("Release all keys on the keyboard.".to_owned());
            }
            Event::Retrying {
                error,
                attempts_left,
            } => {
                self.step = "";
                let attempts = if attempts_left == 1 {
                    "1 attempt".to_owned()
                } else {
                    format!("{attempts_left} attempts")
                };
                self.prompt = Some(format!(
                    "{error}. Trying again ({attempts} left). If the keyboard is unplugged, plug \
                     it back in."
                ));
            }
            Event::Detail(detail) => return Some(detail),
            _ => {}
        }
        self.prompt.clone()
    }

    fn finish(&mut self, result: Result<(), Stop>) {
        self.prompt = None;
        self.question = None;
        self.progress = None;
        self.is_canceling = false;
        self.closing = Closing::Allowed;
        if result.is_ok() {
            self.stage = self.stages.len();
        }
        self.result = Some(result);
    }

    pub fn can_cancel(&self) -> bool {
        self.result.is_none() && self.question.is_none() && !self.is_flashing && !self.is_canceling
    }

    pub fn closing(&self) -> Closing {
        self.closing
    }
}
