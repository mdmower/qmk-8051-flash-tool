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
use window::Window;
use worker::Worker;

const APP_NAME: &str = "QMK-8051 Flash Tool";

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size(window::SIZE)
            .with_min_inner_size(window::SIZE),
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
            Ok(Box::new(Window::new(State::new(
                worker,
                saved_files_folder(),
            ))))
        }),
    )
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
