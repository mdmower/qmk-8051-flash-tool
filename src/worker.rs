// SPDX-License-Identifier: GPL-3.0-or-later

//! Background worker thread for all USB access, keeping the window responsive.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use flash_core::recording::{Log, RecordingHost};
use flash_core::{Cause, Connected, Event, Host, connected, operation};

use crate::job::{self, Cancel, Job, Monitor, Stage, Stop};

/// How often to poll for connected keyboards between jobs.
const POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Limits how long a keymap without raw HID blocks the thread.
const READ_CHECK_TIMEOUT: Duration = Duration::from_secs(2);
/// Number of attempts for a failing settings check, spaced about 2.5 seconds apart. Windows can
/// take several seconds to make a newly connected device usable, and on Linux newly installed udev
/// rules take a moment to apply after the install command finishes.
const READ_CHECK_ATTEMPTS: usize = 4;

pub enum Command {
    Run(Job),
    /// Check whether the keyboard can be backed up and its settings read.
    CheckReadable(Connected),
}

/// Outcome of checking whether a keyboard's flash can be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Readable {
    Yes,
    /// The keyboard is running QMK firmware too old to answer read requests.
    OldFirmware,
    No(String),
}

#[derive(Debug)]
pub enum Message {
    /// Sent when a keyboard connects or disconnects, and after every job.
    Keyboards(Vec<Connected>),
    Readable(Connected, Readable),
    Stages(Vec<Stage>),
    Start(Stage),
    Event(Event),
    Saved(PathBuf),
    /// The job blocks until the user responds.
    Confirm(Vec<String>),
    AskForBootloader,
    Flashing,
    Finished(Result<(), Stop>),
}

/// In-memory log of connected keyboards and USB requests/replies since startup.
#[derive(Clone, Default)]
pub struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl LogBuffer {
    pub fn contents(&self) -> Vec<u8> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl io::Write for LogBuffer {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub struct Worker {
    pub messages: Receiver<Message>,
    pub cancel: Cancel,
    pub log: LogBuffer,
    commands: Sender<Command>,
    answers: Sender<bool>,
}

impl Worker {
    /// Starts the worker thread. `new_host` takes an optional open timeout (or `None` for the
    /// default); `wake` is called after each message.
    pub fn new(
        new_host: impl Fn(Option<Duration>) -> Box<dyn Host> + Send + 'static,
        wake: impl Fn() + Send + 'static,
    ) -> Self {
        let (commands, command_receiver) = mpsc::channel();
        let (message_sender, messages) = mpsc::channel();
        let (answers, answer_receiver) = mpsc::channel();
        let cancel = Cancel::default();
        let log = LogBuffer::default();
        let reporter = Reporter {
            messages: message_sender,
            wake: Box::new(wake),
            answers: answer_receiver,
            log: log.clone(),
        };
        let for_thread = cancel.clone();
        thread::spawn(move || work(&new_host, &command_receiver, &for_thread, &reporter));
        Self {
            messages,
            cancel,
            log,
            commands,
            answers,
        }
    }

    pub fn send(&self, command: Command) {
        // Only fails if the thread panicked.
        let _ = self.commands.send(command);
    }

    pub fn answer(&self, answer: bool) {
        let _ = self.answers.send(answer);
    }
}

struct Reporter {
    messages: Sender<Message>,
    wake: Box<dyn Fn() + Send>,
    answers: Receiver<bool>,
    log: LogBuffer,
}

impl Reporter {
    fn send(&self, message: Message) {
        let _ = self.messages.send(message);
        (self.wake)();
    }
}

fn work(
    new_host: &dyn Fn(Option<Duration>) -> Box<dyn Host>,
    commands: &Receiver<Command>,
    cancel: &Cancel,
    reporter: &Reporter,
) {
    let log = Log::new(reporter.log.clone());
    log.note(format_args!(
        "{}, {}",
        crate::version(),
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
    ));
    let mut host = new_host(None);
    let mut host = RecordingHost::new(host.as_mut(), log.clone());
    let mut keyboards = None;
    // The keyboard being checked and the remaining attempt count. The loop keeps polling for
    // keyboards between attempts; if the set of connected keyboards changes, this check is canceled
    // and the window requests a fresh one.
    let mut check: Option<(Connected, usize)> = None;
    loop {
        let found = connected::list(&mut host);
        if keyboards.as_ref() != Some(&found) {
            keyboards = Some(found.clone());
            check = None;
            reporter.send(Message::Keyboards(found));
        }
        if let Some((keyboard, attempts_left)) = check.take() {
            match check_readable(new_host, &log, &keyboard) {
                Readable::No(_) if attempts_left > 1 => check = Some((keyboard, attempts_left - 1)),
                readable => reporter.send(Message::Readable(keyboard, readable)),
            }
        }
        match commands.recv_timeout(POLL_INTERVAL) {
            Ok(Command::Run(job)) => {
                let result = run(&mut host, &job, cancel, reporter, &log);
                reporter.send(Message::Finished(result));
                keyboards = None;
            }
            Ok(Command::CheckReadable(keyboard)) => check = Some((keyboard, READ_CHECK_ATTEMPTS)),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn check_readable(
    new_host: &dyn Fn(Option<Duration>) -> Box<dyn Host>,
    log: &Log,
    keyboard: &Connected,
) -> Readable {
    let mut host = new_host(Some(READ_CHECK_TIMEOUT));
    let mut host = RecordingHost::new(host.as_mut(), log.clone());
    match operation::check_backup(&mut host, keyboard) {
        Ok(()) => Readable::Yes,
        Err(Cause::OldFirmware) => Readable::OldFirmware,
        Err(cause) => Readable::No(match cause.help() {
            Some(help) => format!("{cause}. {help}"),
            None => cause.to_string(),
        }),
    }
}

fn run(
    host: &mut dyn Host,
    job: &Job,
    cancel: &Cancel,
    reporter: &Reporter,
    log: &Log,
) -> Result<(), Stop> {
    let mut monitor = JobMonitor {
        reporter,
        log: log.clone(),
        step: "",
    };
    let result = job::run(host, job, cancel, &mut monitor);
    match &result {
        Ok(()) => log.note("done"),
        Err(Stop::Canceled) => log.note("canceled"),
        Err(Stop::Failed(failure)) => log.note(format_args!("failed: {}", failure.message)),
    }
    result
}

struct JobMonitor<'a> {
    reporter: &'a Reporter,
    log: Log,
    step: &'static str,
}

impl Monitor for JobMonitor<'_> {
    fn stages(&mut self, stages: &[Stage]) {
        self.reporter.send(Message::Stages(stages.to_vec()));
    }

    fn start(&mut self, stage: Stage) {
        self.log.note(stage.label());
        self.step = "";
        self.reporter.send(Message::Start(stage));
    }

    fn event(&mut self, event: Event) {
        if let Some((step, _)) = event.step().filter(|(step, _)| *step != self.step) {
            self.log.note(step);
            self.step = step;
        }
        match &event {
            Event::Replug => self.log.note("waiting for a replug"),
            Event::ReleaseKeys => self.log.note("the bootloader started again"),
            Event::Retrying { error, .. } => self.log.note(format_args!("failed: {error}")),
            Event::Detail(detail) => self.log.note(detail),
            _ => {}
        }
        self.reporter.send(Message::Event(event));
    }

    fn saved(&mut self, path: &Path) {
        // Omit the directory path, which may contain the user's username, since logs are often
        // shared.
        let name = path.file_name().unwrap_or_default();
        self.log.note(format_args!("saved {}", name.display()));
        self.reporter.send(Message::Saved(path.to_owned()));
    }

    fn confirm(&mut self, warnings: &[&str]) -> bool {
        let warnings = warnings.iter().map(|&warning| warning.to_owned()).collect();
        self.reporter.send(Message::Confirm(warnings));
        self.reporter.answers.recv().unwrap_or(false)
    }

    fn ask_for_bootloader(&mut self) {
        self.log.note("waiting for Fn+Esc");
        self.reporter.send(Message::AskForBootloader);
    }

    fn flashing(&mut self) {
        self.reporter.send(Message::Flashing);
    }
}
