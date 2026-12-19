// SPDX-License-Identifier: GPL-3.0-or-later

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use eframe::egui;

const APP_NAME: &str = "QMK-8051 Flash Tool";

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([560.0, 240.0]),
        ..Default::default()
    };
    eframe::run_native(APP_NAME, options, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}

struct App {
    graphics: String,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        Self {
            graphics: graphics_info(cc),
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.heading(APP_NAME);
            ui.label("This is a test window. It can't back up or flash a keyboard yet.");
            ui.label("This app is unofficial and not affiliated with QMK.");
            ui.separator();
            egui::Grid::new("build").num_columns(2).show(ui, |ui| {
                ui.label("Version");
                ui.label(env!("CARGO_PKG_VERSION"));
                ui.end_row();
                ui.label("Platform");
                ui.label(format!(
                    "{} {}",
                    std::env::consts::OS,
                    std::env::consts::ARCH
                ));
                ui.end_row();
                ui.label("Graphics");
                ui.label(&self.graphics);
                ui.end_row();
            });
        });
    }
}

#[cfg(target_os = "linux")]
fn graphics_info(cc: &eframe::CreationContext<'_>) -> String {
    use eframe::glow::{self, HasContext as _};

    let Some(gl) = &cc.gl else {
        return "unknown".to_owned();
    };
    // SAFETY: eframe makes the OpenGL context current before creating the app.
    unsafe {
        format!(
            "OpenGL {}, {}",
            gl.get_parameter_string(glow::VERSION),
            gl.get_parameter_string(glow::RENDERER)
        )
    }
}

#[cfg(windows)]
fn graphics_info(cc: &eframe::CreationContext<'_>) -> String {
    let Some(state) = &cc.wgpu_render_state else {
        return "unknown".to_owned();
    };
    let info = state.adapter.get_info();
    format!("{}, {}, {:?}", info.backend, info.name, info.device_type)
}
