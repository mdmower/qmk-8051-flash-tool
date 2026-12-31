// SPDX-License-Identifier: GPL-3.0-or-later

mod commands;
mod failure;
mod files;
mod screen;
#[cfg(test)]
mod tests;

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use flash_core::recording::{Log, RecordingHost};
use flash_core::{DriverProblem, Host};
use flash_device::UsbHost;
use flash_device::clock::LocalTime;

use commands::FlashOptions;
use failure::Failure;
use screen::Screen;

/// Back up and flash keyboards that run qmk-8051 firmware
///
/// This is an unofficial tool and isn't affiliated with QMK.
#[derive(Parser)]
#[command(version, disable_help_subcommand = true, max_term_width = 100)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List connected keyboards and their current firmware
    List,
    /// Check a firmware file without a keyboard connected
    Check {
        /// Release zip, firmware image, or backup (.zip, .bin, or .hex)
        file: PathBuf,
    },
    /// Save the keyboard's flash memory to a file
    ///
    /// You can flash the saved file later to restore the keyboard. The keyboard must be running
    /// firmware, not a bootloader. On CH555 keyboards running QMK, the firmware reads flash itself,
    /// so keyboards on older qmk-8051 releases without flash-read support cannot be backed up.
    Backup {
        /// Path for the new backup file
        file: PathBuf,
        #[command(flatten)]
        log: LogOption,
    },
    /// Install, update, or restore firmware
    ///
    /// If the keyboard is running stock firmware, a backup is saved to the current folder
    /// first.
    Flash(FlashArgs),
    /// Install udev rules for keyboard access
    #[cfg(target_os = "linux")]
    #[command(name = flash_device::udev::COMMAND)]
    InstallUdevRules,
}

#[derive(Args)]
struct FlashArgs {
    /// Release zip, firmware image, or backup (.zip, .bin, or .hex)
    file: PathBuf,
    /// Keymap to flash from a release zip
    #[arg(long, value_name = "NAME")]
    keymap: Option<String>,
    /// Keep the keyboard's QMK settings
    ///
    /// Also saves a backup containing those settings to the current folder. Without this option or
    /// --settings, the keyboard resets to defaults unless FILE is a backup with its own settings.
    #[arg(long)]
    keep_settings: bool,
    /// Load settings from a QMK backup
    #[arg(long, value_name = "FILE", conflicts_with = "keep_settings")]
    settings: Option<PathBuf>,
    /// Skip backing up the stock firmware (needed to restore it later)
    #[arg(long)]
    no_backup: bool,
    /// Don't ask for confirmation
    #[arg(short, long)]
    yes: bool,
    #[command(flatten)]
    log: LogOption,
}

#[derive(Args)]
struct LogOption {
    /// Append all USB requests and replies to a file
    #[arg(long, value_name = "FILE")]
    log: Option<PathBuf>,
}

impl LogOption {
    fn open(&self) -> Result<Option<Log>, Failure> {
        let Some(path) = &self.log else {
            return Ok(None);
        };
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|error| Failure::file(path, &error))?;
        let log = Log::new(file);
        log.note(format_args!(
            "{} {}, {} {}, {}",
            env!("CARGO_PKG_NAME"),
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH,
            LocalTime::now()
        ));
        Ok(Some(log))
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    screen::handle_ctrl_c();
    match run(cli.command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            screen::end_line();
            eprintln!("{failure}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> Result<(), Failure> {
    let mut usb = UsbHost::new();
    match command {
        Command::List => {
            commands::list(&mut usb, &mut Screen::new(None));
            Ok(())
        }
        Command::Check { file } => commands::check(&file, &mut Screen::new(None)),
        Command::Backup { file, log } => {
            require_udev_rules()?;
            let log = log.open()?;
            with_log(&mut usb, log.clone(), |host| {
                commands::back_up(host, &file, &mut Screen::new(log))
            })
        }
        Command::Flash(args) => {
            require_udev_rules()?;
            let log = args.log.open()?;
            let options = FlashOptions {
                file: args.file,
                keymap: args.keymap,
                keep_settings: args.keep_settings,
                settings: args.settings,
                no_backup: args.no_backup,
                yes: args.yes,
                folder: Path::new("").to_owned(),
                driver: driver_problem(),
                program: program(),
            };
            with_log(&mut usb, log.clone(), |host| {
                commands::flash(host, &options, &mut Screen::new(log))
            })
        }
        #[cfg(target_os = "linux")]
        Command::InstallUdevRules => flash_device::udev::run_subcommand().map_err(Failure::new),
    }
}

/// Checks for missing udev rules before opening any device. On a first-time CH555 install, the WCH
/// bootloader only appears after the stock firmware is replaced, so hitting a missing rule then
/// would abort the install halfway through.
fn require_udev_rules() -> Result<(), Failure> {
    #[cfg(target_os = "linux")]
    if !flash_device::udev::missing().is_empty() {
        let mut failure = Failure::from(flash_core::Cause::MissingUdevRules);
        let command = format!(
            "{} {}",
            commands::program(&program()),
            flash_device::udev::COMMAND
        );
        failure.help = vec![format!("To install them, run:\n  {command}")];
        return Err(failure);
    }
    Ok(())
}

/// Returns the program path as invoked (argv[0]), falling back to the package name. This keeps
/// printed commands working from the same directory even if the binary was renamed or is not on
/// PATH.
fn program() -> String {
    std::env::args_os().next().map_or_else(
        || env!("CARGO_PKG_NAME").to_owned(),
        |program| program.to_string_lossy().into_owned(),
    )
}

/// Checks for the WCH bootloader's Windows driver before opening any device (see
/// `require_udev_rules` for why this runs upfront).
fn driver_problem() -> Option<DriverProblem> {
    #[cfg(windows)]
    return flash_device::driver::check();
    #[cfg(not(windows))]
    None
}

fn with_log<T>(host: &mut dyn Host, log: Option<Log>, run: impl FnOnce(&mut dyn Host) -> T) -> T {
    match log {
        Some(log) => run(&mut RecordingHost::new(host, log)),
        None => run(host),
    }
}
