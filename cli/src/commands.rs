// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::{Path, PathBuf};
use std::time::Duration;

use flash_core::image::{Kind, ch555};
use flash_core::{
    Connected, Firmware, Host, Keyboard, Mcu, Running, connected, operation, settings,
};

use crate::failure::Failure;
use crate::files::{self, NewFile};
use crate::screen::Ui;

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

/// Formats names as "A", "A or B", or "A, B, or C".
fn any_of(keyboards: &[&Keyboard]) -> String {
    let names: Vec<_> = keyboards.iter().map(|keyboard| keyboard.name).collect();
    match names.as_slice() {
        [] => String::new(),
        [name] => (*name).to_owned(),
        [first, second] => format!("{first} or {second}"),
        [names @ .., last] => format!("{}, or {last}", names.join(", ")),
    }
}

pub fn check(file: &Path, ui: &mut dyn Ui) -> Result<(), Failure> {
    let firmware = files::read_firmware(file)?;
    ui.line(&describe(file, &firmware));
    Ok(())
}

fn describe(file: &Path, firmware: &Firmware) -> String {
    let what = match (firmware.is_qmk(), firmware.kind()) {
        (true, Kind::Firmware) => "QMK firmware",
        (true, Kind::Backup) => "a QMK firmware backup",
        (false, _) => "a stock firmware backup",
    };
    let file = file.file_name().unwrap_or(file.as_os_str());
    let names = any_of(firmware.keyboards());
    format!("{} is {what} for {names}.", file.display())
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
    pub keep_settings: bool,
    pub settings: Option<PathBuf>,
    pub no_backup: bool,
    pub yes: bool,
    /// Where to save backups and settings.
    pub folder: PathBuf,
}

pub fn flash(host: &mut dyn Host, options: &FlashOptions, ui: &mut dyn Ui) -> Result<(), Failure> {
    let mut firmware = files::read_firmware(&options.file)?;
    let keyboard = connected::find(host)?;
    operation::check_match(&firmware, &keyboard)?;
    let model = model(&firmware, &keyboard);

    let mut settings_file = options.settings.clone();
    if options.keep_settings {
        if !firmware.is_qmk() {
            return Err(settings::SettingsError::StockFirmware.into());
        }
        settings_file = Some(save_settings(host, model, options, ui)?);
    }
    let mut via_resets_layout = false;
    let mut resets_keyboard_data = false;
    if let Some(path) = &settings_file {
        let file = files::read(path)?;
        let option = if options.keep_settings {
            "--keep-settings"
        } else {
            "--settings"
        };
        firmware = settings::merge(&firmware, &file)
            .map_err(|error| Failure::settings(path, &error, option))?;
        via_resets_layout = settings::via_resets_layout(&firmware, &file);
        resets_keyboard_data = settings::resets_keyboard_data(&firmware);
    }

    if keyboard.running == Running::Stock && !options.no_backup {
        let file = NewFile::dated(&options.folder, &format!("{model}_stock"))?;
        let path = save_backup(host, file, ui)?;
        if keyboard.mcu == Mcu::Ch555 {
            ch555::check_stock_backup(&files::read(&path)?)
                .map_err(|error| Failure::file(&path, &error))?;
        }
    }

    ui.line(&describe(&options.file, &firmware));
    if resets_keyboard_data {
        ui.line(
            "This firmware will reset your lighting and some other keyboard settings to their \
             defaults because it stores them differently.",
        );
    }
    if via_resets_layout {
        ui.line(
            "VIA will reset your key layout and macros because this firmware has a different build \
             date. To keep them, export your layout in VIA first.",
        );
    }
    if !options.yes && !ui.confirm(&question(&firmware, &keyboard)) {
        ui.line("Canceled");
        return Ok(());
    }

    if operation::needs_bootloader_key(&keyboard) {
        ui.ask_for_bootloader();
        wait_for_bootloader(host);
    }
    let result = operation::flash(host, &firmware, &mut |event| ui.event(event));
    ui.finish();
    result.map_err(|error| {
        Failure::flash(
            &error,
            &retry_command(&options.file, settings_file.as_deref()),
        )
    })?;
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

fn retry_command(file: &Path, settings: Option<&Path>) -> String {
    let mut command = format!("{} flash \"{}\"", env!("CARGO_PKG_NAME"), file.display());
    if let Some(settings) = settings {
        command += &format!(" --settings \"{}\"", settings.display());
    }
    command
}
