// SPDX-License-Identifier: GPL-3.0-or-later

//! Terminal output, user prompts, and Ctrl+C handling.

use std::io::{self, BufRead, IsTerminal, Write};
use std::process;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use flash_core::Event;
use flash_core::recording::Log;

pub trait Ui {
    fn line(&mut self, text: &str);

    fn confirm(&mut self, question: &str) -> bool;

    /// Prompts the user to put a CH555 keyboard running QMK into bootloader mode.
    fn ask_for_bootloader(&mut self);

    fn event(&mut self, event: Event);

    /// Called when an event-reporting operation finishes.
    fn finish(&mut self);
}

/// Current activity that Ctrl+C would interrupt.
static ACTIVITY: AtomicU8 = AtomicU8::new(IDLE);
const IDLE: u8 = 0;
/// Keyboard is in bootloader mode; nothing has been erased yet.
const IN_BOOTLOADER: u8 = 1;
const WRITING: u8 = 2;
/// Flash is erased, and the next step waits for the user.
const ERASED: u8 = 3;

/// Whether the cursor is at the end of an unfinished progress line.
static IN_PROGRESS_LINE: AtomicBool = AtomicBool::new(false);

pub fn handle_ctrl_c() {
    // If registering the handler fails, fall back to the default Ctrl+C behavior (immediate
    // exit).
    let _ = ctrlc::set_handler(|| {
        end_line();
        match ACTIVITY.load(Ordering::SeqCst) {
            WRITING => {
                eprintln!("Can't stop while flashing the keyboard.");
                return;
            }
            IN_BOOTLOADER => {
                eprintln!("Unplug the keyboard and plug it back in to use it again.");
            }
            ERASED => {
                eprintln!("The keyboard won't work until you run this command again.");
            }
            _ => {}
        }
        process::exit(130);
    });
}

pub fn end_line() {
    if IN_PROGRESS_LINE.swap(false, Ordering::SeqCst) {
        println!();
    }
}

pub struct Screen {
    log: Option<Log>,
    is_terminal: bool,
    step: &'static str,
    percent: Option<usize>,
}

impl Screen {
    pub fn new(log: Option<Log>) -> Self {
        Self {
            log,
            is_terminal: io::stdout().is_terminal(),
            step: "",
            percent: None,
        }
    }

    /// Displays a step and its progress on a single line, or just the step name when output
    /// isn't a terminal.
    fn step(&mut self, step: &'static str, progress: Option<(usize, usize)>) {
        let percent = progress.map(|(done, total)| done * 100 / total);
        let is_new = step != self.step || percent < self.percent;
        if !is_new && percent == self.percent {
            return;
        }
        if is_new {
            end_line();
            self.note(step);
        }
        self.step = step;
        self.percent = percent;
        if !self.is_terminal {
            if is_new {
                println!("{step}");
            }
            return;
        }
        match percent {
            Some(percent) => print!("\r{step}: {percent}%"),
            None => print!("{step}"),
        }
        let _ = io::stdout().flush();
        IN_PROGRESS_LINE.store(true, Ordering::SeqCst);
    }

    fn note(&self, text: &str) {
        if let Some(log) = &self.log {
            log.note(text);
        }
    }
}

impl Ui for Screen {
    fn line(&mut self, text: &str) {
        end_line();
        self.step = "";
        println!("{text}");
    }

    fn confirm(&mut self, question: &str) -> bool {
        end_line();
        print!("{question} [y/N] ");
        let _ = io::stdout().flush();
        let mut answer = String::new();
        let _ = io::stdin().lock().read_line(&mut answer);
        matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
    }

    fn ask_for_bootloader(&mut self) {
        self.line("Press Fn+Esc on the keyboard to start the bootloader.");
    }

    fn event(&mut self, event: Event) {
        let activity = match event {
            Event::StartingBootloader | Event::Reading { .. } => IN_BOOTLOADER,
            Event::Erasing | Event::Writing { .. } | Event::Verifying { .. } => WRITING,
            Event::Replug | Event::Retrying { .. } => ERASED,
            Event::StartingFirmware => IDLE,
            Event::Detail(_) => ACTIVITY.load(Ordering::SeqCst),
        };
        ACTIVITY.store(activity, Ordering::SeqCst);
        match event {
            Event::StartingBootloader => self.step("Starting the bootloader", None),
            Event::Reading { done, total } => self.step("Reading", Some((done, total))),
            Event::Erasing => self.step("Erasing", None),
            Event::Writing { done, total } => self.step("Writing", Some((done, total))),
            Event::Verifying { done, total } => self.step("Verifying", Some((done, total))),
            Event::StartingFirmware => self.step("Starting the firmware", None),
            Event::Replug => {
                self.note("waiting for a replug");
                self.line("Unplug the keyboard and plug it back in.");
            }
            Event::Retrying {
                error,
                attempts_left,
            } => {
                self.note(&format!("failed: {error}"));
                let attempts = if attempts_left == 1 {
                    "1 attempt".to_owned()
                } else {
                    format!("{attempts_left} attempts")
                };
                self.line(&format!("{error}. Trying again ({attempts} left)."));
            }
            Event::Detail(detail) => self.note(&detail),
        }
    }

    fn finish(&mut self) {
        ACTIVITY.store(IDLE, Ordering::SeqCst);
        end_line();
        self.step = "";
    }
}
