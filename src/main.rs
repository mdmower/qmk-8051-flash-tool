// SPDX-License-Identifier: GPL-3.0-or-later

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod job;
mod state;
#[cfg(test)]
mod tests;
#[cfg(target_os = "linux")]
mod theme;
mod window;
mod worker;

use std::path::PathBuf;

use eframe::egui;
use flash_device::UsbHost;

use state::State;
use window::{DriverChecker, Window};
use worker::Worker;

const APP_NAME: &str = "QMK-8051 Flash Tool";

fn main() -> eframe::Result {
    #[cfg(target_os = "linux")]
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == flash_device::udev::COMMAND)
    {
        install_udev_rules();
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size(window::SIZE)
            .with_min_inner_size(window::SIZE)
            .with_icon(
                eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png"))
                    .expect("assets/icon.png is a valid PNG"),
            ),
        ..Default::default()
    };
    eframe::run_native(
        APP_NAME,
        options,
        Box::new(|cc| {
            #[cfg(target_os = "linux")]
            cc.egui_ctx
                .set_theme(theme::desktop().unwrap_or(egui::Theme::Dark));
            let ctx = cc.egui_ctx.clone();
            let worker = Worker::new(
                |open_timeout| {
                    Box::new(open_timeout.map_or_else(UsbHost::new, UsbHost::with_open_timeout))
                },
                move || ctx.request_repaint(),
            );
            let mut state = State::new(worker, saved_files_folder());
            state.set_rules_missing(rules_missing());
            let mut window = Window::new(state);
            if let Some(checker) = driver_checker() {
                window.check_driver(checker);
            }
            Ok(Box::new(window))
        }),
    )
}

/// Runs the `install-udev-rules` subcommand. The GUI invokes this through `pkexec` to install the
/// rules as root.
#[cfg(target_os = "linux")]
fn install_udev_rules() -> ! {
    if let Err(error) = flash_device::udev::run_subcommand() {
        eprintln!("Error: {error}");
        std::process::exit(1);
    }
    std::process::exit(0);
}

fn rules_missing() -> bool {
    #[cfg(target_os = "linux")]
    return !flash_device::udev::missing().is_empty();
    #[cfg(not(target_os = "linux"))]
    false
}

fn driver_checker() -> Option<DriverChecker> {
    #[cfg(windows)]
    return Some(std::sync::Arc::new(flash_device::driver::check));
    #[cfg(not(windows))]
    None
}

fn saved_files_folder() -> PathBuf {
    dirs::document_dir()
        .filter(|folder| folder.is_dir())
        .or_else(dirs::home_dir)
        .unwrap_or_default()
}

fn version() -> String {
    format!(
        "{} {}, {} {}",
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    )
}
