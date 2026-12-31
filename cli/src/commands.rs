// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::{Path, PathBuf};
use std::time::Duration;

use flash_core::files::NewFile;
use flash_core::image::{Format, Kind, ch555};
use flash_core::keyboard::any_of;
use flash_core::settings::DataFlash;
use flash_core::shell;
use flash_core::{
    Cause, Connected, DriverProblem, Firmware, FirmwareFile, Host, Mcu, Running, connected,
    operation, settings,
};
use flash_device::clock::LocalTime;

use crate::failure::Failure;
use crate::files;
use crate::screen::{self, Ui};

pub fn list(host: &mut dyn Host, ui: &mut dyn Ui) {
    let keyboards = connected::list(host);
    if keyboards.is_empty() {
        ui.line("No supported keyboard found");
    }
    for keyboard in keyboards {
        let names = if keyboard.running.is_bootloader() {
            match keyboard.mcu {
                Mcu::Ch555 => "a CH555 keyboard".to_owned(),
                Mcu::Sh68f90a => "an SH68F90A keyboard".to_owned(),
            }
        } else {
            any_of(&keyboard.keyboards)
        };
        ui.line(&format!(
            "{}  {}: {names}",
            keyboard.device.id, keyboard.running
        ));
    }
}

pub fn check(file: &Path, ui: &mut dyn Ui) -> Result<(), Failure> {
    match files::open(file)? {
        FirmwareFile::Image(firmware) => ui.line(&describe(file, &firmware)),
        FirmwareFile::Release(release) => {
            ui.line(&describe(file, &release.keymaps[0].firmware));
            ui.line(&format!("Keymaps: {}", files::keymap_names(&release)));
        }
    }
    Ok(())
}

fn describe(file: &Path, firmware: &Firmware) -> String {
    let file = file.file_name().unwrap_or(file.as_os_str());
    format!("{} is {firmware}.", file.display())
}

pub fn back_up(host: &mut dyn Host, file: &Path, ui: &mut dyn Ui) -> Result<(), Failure> {
    // Backups are raw binary, whereas `check` and `flash` interpret files with a HEX extension as
    // Intel HEX.
    if Format::from_file_name(&file.to_string_lossy()) == Format::IntelHex {
        return Err(Failure::file(
            file,
            &"Backups are saved as binary data. Use a name ending in .bin instead",
        ));
    }
    let file = NewFile::new(file)?;
    save_backup(host, file, ui)?;
    Ok(())
}

fn save_backup(host: &mut dyn Host, file: NewFile, ui: &mut dyn Ui) -> Result<PathBuf, Failure> {
    let backup = operation::back_up(host, &mut |event| ui.event(event));
    ui.finish();
    let backup = backup?;
    let path = file.save(&backup.flash)?;
    ui.line(&format!("Saved {}", path.display()));
    require_restart(backup.restarted)?;
    Ok(path)
}

fn require_restart(restarted: bool) -> Result<(), Failure> {
    if restarted {
        Ok(())
    } else {
        Err(Failure::new(
            "The keyboard didn't restart. Unplug it and plug it back in.",
        ))
    }
}

pub struct FlashOptions {
    pub file: PathBuf,
    pub keymap: Option<String>,
    pub keep_settings: bool,
    pub settings: Option<PathBuf>,
    pub no_backup: bool,
    pub yes: bool,
    /// Where to save backups and settings.
    pub folder: PathBuf,
    /// Driver problem from `flash_device::driver::check` on Windows, if any.
    pub driver: Option<DriverProblem>,
    /// Command used to invoke the CLI, printed at the start of retry commands.
    pub program: String,
}

pub fn flash(host: &mut dyn Host, options: &FlashOptions, ui: &mut dyn Ui) -> Result<(), Failure> {
    let mut firmware = files::read_firmware(&options.file, options.keymap.as_deref())?;
    let keyboard = connected::find(host)?;
    operation::check_match(&firmware, &keyboard)?;
    if let Some(problem) = options.driver.filter(|problem| problem.blocks(&keyboard)) {
        return Err(Cause::Driver(problem).into());
    }
    let model = model(&firmware, &keyboard);

    let mut settings_file = options.settings.clone();
    if options.keep_settings {
        if !firmware.is_qmk() {
            return Err(settings::SettingsError::StockFirmware.into());
        }
        settings_file = Some(save_settings(host, model, options, ui)?);
    }
    let mut notices = Vec::new();
    if let Some(path) = settings_file.clone() {
        let file = flash_core::files::read(&path)?;
        let option = if options.keep_settings {
            "--keep-settings"
        } else {
            "--settings"
        };
        match settings::merge(&firmware, &file) {
            Ok(merged) => {
                firmware = merged;
                notices = settings::notices(&firmware, &file);
            }
            // The keyboard still has default settings, so the saved file has nothing to restore;
            // reset them and clear settings_file so the retry command does the same.
            Err(settings::SettingsError::NotSaved) if options.keep_settings => {
                firmware = settings::reset(&firmware)?;
                settings_file = None;
            }
            Err(error) => return Err(Failure::settings(&path, &error, option)),
        }
    }

    let mut backup_warning = None;
    if keyboard.running == Running::Stock && !options.no_backup {
        let file = NewFile::dated(
            &options.folder,
            &format!("{model}_stock"),
            &LocalTime::now().date(),
        )?;
        let path = save_backup(host, file, ui)?;
        let backup = flash_core::files::read(&path)?;
        match keyboard.mcu {
            Mcu::Ch555 => {
                ch555::check_stock_backup(&backup).map_err(|error| Failure::file(&path, &error))?;
            }
            // Restoring SH68F90A stock firmware runs the same validation as any other image, which
            // can reject a backup from a keyboard with an unknown bootloader. Checking the backup
            // now lets the user decide whether to continue before stock firmware is erased.
            Mcu::Sh68f90a => {
                if let Err(error) = Firmware::parse(&backup, Format::Binary) {
                    backup_warning = Some(format!(
                        "This tool won't be able to restore the stock firmware backup. {error}."
                    ));
                }
            }
        }
    }

    ui.line(&describe(&options.file, &firmware));
    for notice in backup_warning.as_deref().into_iter().chain(notices) {
        ui.line(notice);
    }
    if !options.yes && !ui.confirm(&question(&firmware, &keyboard)) {
        return Err(Failure::canceled());
    }
    let retry = retry_command(options, settings_file.as_deref());
    operation::check_unchanged(host, &keyboard).map_err(|cause| not_written(cause, &retry))?;

    if operation::needs_bootloader_key(&keyboard) {
        ui.ask_for_bootloader();
        wait_for_bootloader(host).map_err(|cause| not_written(cause, &retry))?;
        ui.bootloader_started();
    }
    let data_flash = if options.keep_settings {
        DataFlash::Keep
    } else {
        settings::data_flash(&firmware)
    };
    screen::set_retry_command(retry.clone());
    let result = operation::flash(host, &keyboard, &firmware, &data_flash, &mut |event| {
        ui.event(event);
    });
    ui.finish();
    result.map_err(|error| Failure::flash(&error, &retry))?;
    ui.line("Done");
    Ok(())
}

/// Returns the name to use for saved files: the keyboard's name, unless it could match
/// multiple models.
fn model(firmware: &Firmware, keyboard: &Connected) -> &'static str {
    let candidates = firmware.keyboards().iter();
    let mut candidates =
        candidates.filter(|for_keyboard| keyboard.keyboards.contains(for_keyboard));
    match (candidates.next(), candidates.next()) {
        (Some(only), None) => only.target,
        _ => "keyboard",
    }
}

fn save_settings(
    host: &mut dyn Host,
    model: &str,
    options: &FlashOptions,
    ui: &mut dyn Ui,
) -> Result<PathBuf, Failure> {
    let file = NewFile::dated(
        &options.folder,
        &format!("{model}_settings"),
        &LocalTime::now().date(),
    )?;
    let saved = settings::back_up(host, &mut |event| ui.event(event));
    ui.finish();
    let saved = saved?;
    let path = file.save(&saved.file)?;
    ui.line(&format!("Saved {}", path.display()));
    require_restart(saved.restarted)?;
    Ok(path)
}

fn question(firmware: &Firmware, keyboard: &Connected) -> String {
    let name = firmware.keyboards()[0].name;
    if !firmware.is_qmk() && firmware.kind() == Kind::Backup {
        "Is this backup from the connected keyboard?".to_owned()
    } else if !firmware.is_qmk() {
        "Is this stock firmware for the connected keyboard's model?".to_owned()
    } else if keyboard.model().is_some() {
        format!("Flash the {name}?")
    } else {
        format!("Is the connected keyboard a {name}? Check its label before continuing.")
    }
}

/// Creates a failure for a flash that stopped before writing anything, with `retry` as the command
/// to try again.
fn not_written(cause: Cause, retry: &str) -> Failure {
    let mut failure = Failure::from(cause);
    failure.help.push(format!(
        "Nothing was written to the keyboard. To try again, run:\n  {retry}"
    ));
    failure
}

/// Waits until the keyboard enters bootloader mode, failing if another keyboard is connected so the
/// flash cannot target the wrong one.
fn wait_for_bootloader(host: &mut dyn Host) -> Result<(), Cause> {
    const INTERVAL: Duration = Duration::from_millis(250);
    loop {
        match connected::find(host) {
            Ok(keyboard) if keyboard.running.is_bootloader() => return Ok(()),
            Err(cause @ Cause::SeveralFound(_)) => return Err(cause),
            _ => {}
        }
        host.sleep(INTERVAL);
    }
}

fn retry_command(options: &FlashOptions, settings: Option<&Path>) -> String {
    let path = |path: &Path| quote(&path.to_string_lossy());
    let mut command = format!(
        "{} flash {}",
        program(&options.program),
        path(&options.file)
    );
    if let Some(keymap) = &options.keymap {
        command += &format!(" --keymap {}", quote(keymap));
    }
    if let Some(settings) = settings {
        command += &format!(" --settings {}", path(settings));
    }
    command
}

/// Formats `path` as the executable at the start of a printed command. On Windows, prepends `&`
/// because PowerShell requires the call operator to invoke a quoted path.
pub fn program(path: &str) -> String {
    if cfg!(windows) {
        format!("& {}", shell::powershell(path))
    } else {
        shell::posix(path)
    }
}

/// Quotes an argument for the platform's shell (PowerShell on Windows, POSIX shell on Linux).
fn quote(arg: &str) -> String {
    if cfg!(windows) {
        shell::powershell(arg)
    } else {
        shell::posix(arg)
    }
}
