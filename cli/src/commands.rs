// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::{Path, PathBuf};
use std::time::Duration;

use flash_core::files::NewFile;
use flash_core::image::ch555;
use flash_core::keyboard::any_of;
use flash_core::settings::DataFlash;
use flash_core::{
    Cause, Connected, DriverProblem, Firmware, FirmwareFile, Host, Mcu, Running, connected,
    operation, settings,
};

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
    if let Some(path) = &settings_file {
        let file = flash_core::files::read(path)?;
        let option = if options.keep_settings {
            "--keep-settings"
        } else {
            "--settings"
        };
        firmware = settings::merge(&firmware, &file)
            .map_err(|error| Failure::settings(path, &error, option))?;
        notices = settings::notices(&firmware, &file);
    }

    if keyboard.running == Running::Stock && !options.no_backup {
        let file = NewFile::dated(&options.folder, &format!("{model}_stock"))?;
        let path = save_backup(host, file, ui)?;
        if keyboard.mcu == Mcu::Ch555 {
            ch555::check_stock_backup(&flash_core::files::read(&path)?)
                .map_err(|error| Failure::file(&path, &error))?;
        }
    }

    ui.line(&describe(&options.file, &firmware));
    for notice in notices {
        ui.line(notice);
    }
    if !options.yes && !ui.confirm(&question(&firmware, &keyboard)) {
        ui.line("Canceled");
        return Ok(());
    }

    if operation::needs_bootloader_key(&keyboard) {
        ui.ask_for_bootloader();
        wait_for_bootloader(host);
    }
    let data_flash = if options.keep_settings {
        DataFlash::Keep
    } else {
        settings::data_flash(&firmware)
    };
    let retry = retry_command(options, settings_file.as_deref());
    screen::set_retry_command(retry.clone());
    let result = operation::flash(host, &firmware, &data_flash, &mut |event| {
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
    let file = NewFile::dated(&options.folder, &format!("{model}_settings"))?;
    let saved = settings::back_up(host, &mut |event| ui.event(event));
    ui.finish();
    let saved = saved?;
    let path = file.save(&saved.file)?;
    ui.line(&format!("Saved {}", path.display()));
    require_restart(saved.restarted)?;
    Ok(path)
}

fn question(firmware: &Firmware, keyboard: &Connected) -> String {
    match (firmware.keyboards(), keyboard.keyboards.as_slice()) {
        ([for_keyboard], [_]) => format!("Flash the {}?", for_keyboard.name),
        ([for_keyboard], _) => format!(
            "Is the connected keyboard a {}? Check its label before continuing.",
            for_keyboard.name
        ),
        _ => "Is this backup from the connected keyboard?".to_owned(),
    }
}

fn wait_for_bootloader(host: &mut dyn Host) {
    const INTERVAL: Duration = Duration::from_millis(250);
    while !connected::find(host).is_ok_and(|keyboard| keyboard.running.is_bootloader()) {
        host.sleep(INTERVAL);
    }
}

fn retry_command(options: &FlashOptions, settings: Option<&Path>) -> String {
    let file = options.file.display();
    let mut command = format!("{} flash \"{file}\"", env!("CARGO_PKG_NAME"));
    if let Some(keymap) = &options.keymap {
        command += &format!(" --keymap {keymap}");
    }
    if let Some(settings) = settings {
        command += &format!(" --settings \"{}\"", settings.display());
    }
    command
}
