// SPDX-License-Identifier: GPL-3.0-or-later

//! Runs keyboard backup and flash jobs, including user prompts along the way.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use flash_core::files::{FileError, NewFile};
use flash_core::image::{Format, Kind, ch555};
use flash_core::settings::{self, DataFlash, SettingsError};
use flash_core::{
    BulkDevice, Cause, Connected, Error, Event, Firmware, HidChannel, HidDevice, Host, Keyboard,
    KeyboardState, Mcu, Running, UsbDevice, connected, files, operation,
};
use flash_device::clock::LocalTime;

#[derive(Debug)]
pub enum Job {
    BackUp(BackUp),
    Flash(Flash),
}

#[derive(Debug)]
pub struct BackUp {
    pub keyboard: Connected,
    /// `None` if the model can't be detected and wasn't selected.
    pub model: Option<&'static Keyboard>,
    pub folder: PathBuf,
}

#[derive(Debug)]
pub struct Flash {
    pub keyboard: Connected,
    pub model: &'static Keyboard,
    pub firmware: Firmware,
    pub settings: Settings,
    /// Whether to back up stock firmware first.
    pub backs_up: bool,
    /// Where to save backups and settings.
    pub folder: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Settings {
    Keep,
    Reset,
    File(PathBuf),
    /// Use the settings from the backup being restored.
    Backup,
}

/// Effect of flashing a firmware file onto a keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Install,
    Update,
    RestoreQmk,
    RestoreStock,
}

impl Action {
    pub fn new(firmware: &Firmware, running: Running) -> Self {
        match (firmware.is_qmk(), firmware.kind()) {
            (false, _) => Self::RestoreStock,
            (true, Kind::Backup) => Self::RestoreQmk,
            (true, Kind::Firmware) if running == Running::Qmk => Self::Update,
            (true, Kind::Firmware) => Self::Install,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Install => "Install QMK",
            Self::Update => "Update QMK",
            Self::RestoreQmk => "Restore QMK backup",
            Self::RestoreStock => "Restore stock firmware",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    BackUp,
    BackUpStock,
    SaveSettings,
    StartWchBootloader,
    WriteQmk,
    WriteStock,
}

impl Stage {
    pub fn label(self) -> &'static str {
        match self {
            Self::BackUp => "Back up the keyboard",
            Self::BackUpStock => "Back up the stock firmware",
            Self::SaveSettings => "Save the current settings",
            Self::StartWchBootloader => "Start the WCH bootloader",
            Self::WriteQmk => "Write and verify QMK",
            Self::WriteStock => "Write and verify the stock firmware",
        }
    }
}

/// Reports job progress and prompts the user.
pub trait Monitor {
    /// Reports the ordered stages of the job.
    fn stages(&mut self, stages: &[Stage]);

    fn start(&mut self, stage: Stage);

    fn event(&mut self, event: Event);

    fn saved(&mut self, path: &Path);

    /// Asks the user whether to continue despite `warnings`.
    fn confirm(&mut self, warnings: &[&str]) -> bool;

    /// Prompts the user to start the bootloader with Fn+Esc.
    fn ask_for_bootloader(&mut self);

    /// Called when the job can no longer be canceled.
    fn flashing(&mut self);
}

/// Lets the window cancel a job running on another thread.
#[derive(Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn set(&self, canceled: bool) {
        self.0.store(canceled, Ordering::SeqCst);
    }

    fn is_set(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    fn check(&self) -> Result<(), Stop> {
        if self.is_set() {
            Err(Stop::Canceled)
        } else {
            Ok(())
        }
    }
}

/// Why a job ended early.
#[derive(Debug)]
pub enum Stop {
    Canceled,
    Failed(Failure),
}

#[derive(Debug)]
pub struct Failure {
    pub message: String,
    pub help: Vec<String>,
    /// Settings file to use on the next attempt; set only if the keyboard must be flashed again.
    pub settings: Option<PathBuf>,
}

impl Failure {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            help: Vec::new(),
            settings: None,
        }
    }
}

impl<T: Into<Failure>> From<T> for Stop {
    fn from(failure: T) -> Self {
        Self::Failed(failure.into())
    }
}

impl From<Cause> for Failure {
    fn from(cause: Cause) -> Self {
        Self {
            help: cause.help().map(str::to_owned).into_iter().collect(),
            ..Self::new(cause.to_string())
        }
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        error.cause.into()
    }
}

impl From<FileError> for Failure {
    fn from(error: FileError) -> Self {
        Self::new(error.to_string())
    }
}

pub fn run(
    host: &mut dyn Host,
    job: &Job,
    cancel: &Cancel,
    monitor: &mut dyn Monitor,
) -> Result<(), Stop> {
    match job {
        Job::BackUp(job) => {
            check_keyboard(host, &job.keyboard)?;
            monitor.stages(&[Stage::BackUp]);
            monitor.start(Stage::BackUp);
            let suffix = match job.keyboard.running {
                Running::Stock => "stock",
                _ => "backup",
            };
            let model = job.model.map_or("keyboard", |model| model.target);
            let name = format!("{model}_{suffix}");
            save_backup(host, &name, &job.folder, cancel, monitor)?;
            Ok(())
        }
        Job::Flash(job) => flash(host, job, cancel, monitor),
    }
}

/// Fails if the keyboard has changed since the window last listed it.
fn check_keyboard(host: &mut dyn Host, expected: &Connected) -> Result<(), Stop> {
    Ok(operation::check_unchanged(host, expected)?)
}

/// Fails like `check_keyboard` if the keyboard has changed before a flash job writes to it.
///
/// If a keyboard is connected, the failure also notes that nothing was written and names the button
/// to click to try again. The label is computed from the keyboard connected now, since its state
/// (for example, bootloader or QMK) may differ from what was listed and the window shows the button
/// for that keyboard.
fn check_before_writing(host: &mut dyn Host, job: &Flash) -> Result<(), Stop> {
    let Err(cause) = operation::check_unchanged(host, &job.keyboard) else {
        return Ok(());
    };
    let mut failure = Failure::from(cause);
    if let Ok(keyboard) = connected::find(host) {
        let action = Action::new(&job.firmware, keyboard.running);
        failure.help.push(format!(
            "Nothing was written to the keyboard. To try again, click {}.",
            action.label()
        ));
    }
    Err(failure.into())
}

fn flash(
    host: &mut dyn Host,
    job: &Flash,
    cancel: &Cancel,
    monitor: &mut dyn Monitor,
) -> Result<(), Stop> {
    let Flash {
        keyboard,
        model,
        folder,
        ..
    } = job;
    check_before_writing(host, job)?;
    operation::check_match(&job.firmware, keyboard)?;

    let backs_up = keyboard.running == Running::Stock && job.backs_up;
    let replaces_evision = keyboard.mcu == Mcu::Ch555
        && matches!(
            keyboard.running,
            Running::Stock | Running::EvisionBootloader
        );
    let needs_key = operation::needs_bootloader_key(keyboard);
    let write = if job.firmware.is_qmk() {
        Stage::WriteQmk
    } else {
        Stage::WriteStock
    };
    let stages = [
        (backs_up, Stage::BackUpStock),
        (job.settings == Settings::Keep, Stage::SaveSettings),
        (needs_key || replaces_evision, Stage::StartWchBootloader),
        (true, write),
    ];
    let stages: Vec<_> = stages
        .into_iter()
        .filter_map(|(is_needed, stage)| is_needed.then_some(stage))
        .collect();
    monitor.stages(&stages);

    let mut warnings = Vec::new();
    if keyboard.running == Running::Stock && !job.backs_up {
        warnings.push(
            "The stock firmware won't be backed up. Without a backup, you won't be able to \
             restore it later.",
        );
    }
    // Every stock firmware USB ID is shared with other keyboards, including unsupported ones.
    if !job.firmware.is_qmk() {
        warnings.push(match job.firmware.kind() {
            Kind::Backup => {
                "The app can't tell which keyboard model a stock firmware backup is for. Only \
                 continue if the backup came from this keyboard."
            }
            Kind::Firmware => {
                "The app can't tell which keyboard model this stock firmware is for. Only continue \
                 if it is for this keyboard's model."
            }
        });
    }
    if !warnings.is_empty() {
        confirm(&warnings, monitor)?;
        check_before_writing(host, job)?;
    }

    if backs_up {
        monitor.start(Stage::BackUpStock);
        let name = format!("{}_stock", model.target);
        let path = save_backup(host, &name, folder, cancel, monitor)?;
        let backup = files::read(&path)?;
        match keyboard.mcu {
            Mcu::Ch555 => ch555::check_stock_backup(&backup)
                .map_err(|error| Failure::new(format!("{}: {error}", path.display())))?,
            // Restoring SH68F90A stock firmware runs the same validation as any other image, which
            // can reject a backup from a keyboard with an unknown bootloader. Checking the backup
            // now lets the user decide whether to continue before stock firmware is erased.
            Mcu::Sh68f90a => {
                if let Err(error) = Firmware::parse(&backup, Format::Binary) {
                    let warning = format!(
                        "The app saved the stock firmware, but it won't be able to restore this \
                         backup later. {error}."
                    );
                    confirm(&[&warning], monitor)?;
                    check_before_writing(host, job)?;
                }
            }
        }
    }

    let mut firmware = job.firmware.clone();
    let reset = |firmware: &Firmware| {
        settings::reset(firmware).map_err(|error| settings_failure(&job.settings, &error))
    };
    let mut settings_file = match &job.settings {
        // Only QMK firmware has selectable settings.
        _ if !firmware.is_qmk() => None,
        Settings::Keep => {
            monitor.start(Stage::SaveSettings);
            Some(save_settings(host, model, folder, cancel, monitor)?)
        }
        Settings::Reset => {
            firmware = reset(&firmware)?;
            None
        }
        Settings::File(path) => Some(path.clone()),
        Settings::Backup => None,
    };
    if let Some(path) = &settings_file {
        let file = files::read(path)?;
        match settings::merge(&firmware, &file) {
            Ok(merged) => {
                firmware = merged;
                let notices = settings::notices(&firmware, &file);
                if !notices.is_empty() {
                    confirm(&notices, monitor)?;
                    check_before_writing(host, job)?;
                }
            }
            // The keyboard still has default settings, so the saved file has nothing to restore;
            // reset them and clear settings_file so a retry after failure does the same.
            Err(SettingsError::NotSaved) if job.settings == Settings::Keep => {
                firmware = reset(&firmware)?;
                settings_file = None;
            }
            Err(error) => return Err(settings_failure(&job.settings, &error).into()),
        }
    }
    // Leave data flash untouched when keeping the current settings.
    let data_flash = if firmware.is_qmk() && job.settings == Settings::Keep {
        DataFlash::Keep
    } else {
        settings::data_flash(&firmware)
    };

    if needs_key {
        monitor.start(Stage::StartWchBootloader);
        monitor.ask_for_bootloader();
        wait_for_bootloader(host, cancel)?;
    }
    cancel.check()?;
    monitor.flashing();
    monitor.start(if replaces_evision {
        Stage::StartWchBootloader
    } else {
        write
    });
    let mut has_written = false;
    let result = operation::flash(host, keyboard, &firmware, &data_flash, &mut |event| {
        match event {
            Event::Writing { .. } => has_written = true,
            // The stepping stone is written, and the rest goes through the WCH bootloader.
            Event::StartingBootloader if replaces_evision && has_written => monitor.start(write),
            _ => {}
        }
        monitor.event(event);
    });
    result.map_err(|error| {
        let needs_flash = matches!(
            error.keyboard,
            KeyboardState::NeedsFlash
                | KeyboardState::FirstPageIncomplete
                | KeyboardState::Unconfirmed
        );
        // After a failure, the keyboard is in the bootloader unless the new firmware already
        // started. That difference can change the retry button's label.
        let running = if error.keyboard == KeyboardState::Started {
            Running::Qmk
        } else {
            Running::WchBootloader
        };
        let action = Action::new(&firmware, running);
        Stop::Failed(Failure {
            message: error.to_string(),
            help: error.help(&format!("click {}.", action.label())),
            settings: settings_file.filter(|_| needs_flash),
        })
    })
}

fn confirm(warnings: &[&str], monitor: &mut dyn Monitor) -> Result<(), Stop> {
    if warnings.is_empty() || monitor.confirm(warnings) {
        Ok(())
    } else {
        Err(Stop::Canceled)
    }
}

/// Describes a failure to copy settings into the firmware.
fn settings_failure(settings: &Settings, error: &SettingsError) -> Failure {
    let mut failure = match settings {
        Settings::File(path) => Failure::new(format!("{}: {error}", path.display())),
        Settings::Keep | Settings::Reset | Settings::Backup => Failure::new(error.to_string()),
    };
    if *error == SettingsError::Incompatible {
        failure.help.push(
            "Nothing was written to the keyboard. To flash without these settings, change Settings \
             to \"Reset to defaults\"."
                .to_owned(),
        );
    }
    failure
}

fn save_backup(
    host: &mut dyn Host,
    name: &str,
    folder: &Path,
    cancel: &Cancel,
    monitor: &mut dyn Monitor,
) -> Result<PathBuf, Stop> {
    let file = NewFile::dated(folder, name, &LocalTime::now().date())?;
    let mut host = CancelableHost { host, cancel };
    let backup = match operation::back_up(&mut host, &mut |event| monitor.event(event)) {
        Err(error) if is_canceled(&error) => return Err(Stop::Canceled),
        backup => backup?,
    };
    // Skip the cancel check if the keyboard did not restart so the job still tells the user to
    // replug it.
    if backup.restarted {
        cancel.check()?;
    }
    save(file, &backup.flash, backup.restarted, monitor)
}

fn save_settings(
    host: &mut dyn Host,
    model: &Keyboard,
    folder: &Path,
    cancel: &Cancel,
    monitor: &mut dyn Monitor,
) -> Result<PathBuf, Stop> {
    let file = NewFile::dated(
        folder,
        &format!("{}_settings", model.target),
        &LocalTime::now().date(),
    )?;
    let saved = settings::back_up(host, &mut |event| monitor.event(event))?;
    if saved.restarted {
        cancel.check()?;
    }
    save(file, &saved.file, saved.restarted, monitor)
}

fn save(
    file: NewFile,
    data: &[u8],
    restarted: bool,
    monitor: &mut dyn Monitor,
) -> Result<PathBuf, Stop> {
    let path = file.save(data)?;
    monitor.saved(&path);
    if !restarted {
        let message = "The keyboard didn't restart. Unplug it and plug it back in.";
        return Err(Failure::new(message).into());
    }
    Ok(path)
}

/// Waits until the keyboard enters bootloader mode, failing if another keyboard is connected so the
/// flash cannot target the wrong one.
fn wait_for_bootloader(host: &mut dyn Host, cancel: &Cancel) -> Result<(), Stop> {
    const INTERVAL: Duration = Duration::from_millis(250);
    loop {
        match connected::find(host) {
            Ok(keyboard) if keyboard.running.is_bootloader() => return Ok(()),
            Err(cause @ Cause::SeveralFound(_)) => {
                let mut failure = Failure::from(cause);
                failure
                    .help
                    .push("Nothing was written to the keyboard.".to_owned());
                return Err(failure.into());
            }
            _ => {}
        }
        cancel.check()?;
        host.sleep(INTERVAL);
    }
}

/// Fails requests to stock CH555 firmware once the job is canceled, since backing it up takes
/// several seconds. Other backups take about a second, and interrupting them would leave the
/// keyboard in its bootloader.
struct CancelableHost<'a> {
    host: &'a mut dyn Host,
    cancel: &'a Cancel,
}

impl Host for CancelableHost<'_> {
    fn devices(&mut self) -> Vec<UsbDevice> {
        self.host.devices()
    }

    fn open_hid(
        &mut self,
        device: &UsbDevice,
        channel: HidChannel,
    ) -> io::Result<Box<dyn HidDevice>> {
        let hid = self.host.open_hid(device, channel)?;
        if channel != HidChannel::Evision {
            return Ok(hid);
        }
        Ok(Box::new(CancelableHid {
            hid,
            cancel: self.cancel.clone(),
        }))
    }

    fn open_bulk(&mut self, device: &UsbDevice) -> io::Result<Box<dyn BulkDevice>> {
        self.host.open_bulk(device)
    }

    fn now(&self) -> Duration {
        self.host.now()
    }

    fn sleep(&mut self, duration: Duration) {
        self.host.sleep(duration);
    }
}

struct CancelableHid {
    hid: Box<dyn HidDevice>,
    cancel: Cancel,
}

/// Marker error returned by `CancelableHid` after cancellation.
#[derive(Debug)]
struct Canceled;

impl fmt::Display for Canceled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "canceled")
    }
}

impl std::error::Error for Canceled {}

fn is_canceled(error: &Error) -> bool {
    matches!(&error.cause, Cause::Usb(error) if error.get_ref().is_some_and(|inner| inner.is::<Canceled>()))
}

impl HidDevice for CancelableHid {
    fn write(&mut self, report: &[u8]) -> io::Result<()> {
        if self.cancel.is_set() {
            return Err(io::Error::other(Canceled));
        }
        self.hid.write(report)
    }

    fn read(&mut self, timeout: Duration) -> io::Result<Vec<u8>> {
        self.hid.read(timeout)
    }

    fn set_feature(&mut self, report: &[u8]) -> io::Result<()> {
        self.hid.set_feature(report)
    }

    fn get_feature(&mut self, report_id: u8, len: usize) -> io::Result<Vec<u8>> {
        self.hid.get_feature(report_id, len)
    }
}
