// SPDX-License-Identifier: GPL-3.0-or-later

//! A `Host` that logs every request and reply with its start time and duration in seconds.

use std::cell::RefCell;
use std::fmt::Display;
use std::io::{self, Write};
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::connected::Connected;
use crate::host::{BulkDevice, HidChannel, HidDevice, Host, UsbDevice};
use crate::protocol::hex;

/// A shared log that all clones write to.
#[derive(Clone)]
pub struct Log {
    output: Rc<RefCell<Box<dyn Write>>>,
    start: Instant,
}

impl Log {
    pub fn new(output: impl Write + 'static) -> Self {
        Self {
            output: Rc::new(RefCell::new(Box::new(output))),
            start: Instant::now(),
        }
    }

    pub fn note(&self, text: impl Display) {
        self.line(self.start.elapsed(), Duration::ZERO, text);
    }

    /// Ignores errors so a full disk cannot interrupt a flash.
    fn line(&self, at: Duration, took: Duration, text: impl Display) {
        let (at, took) = (at.as_secs_f64(), took.as_secs_f64());
        let _ = writeln!(self.output.borrow_mut(), "{at:10.4} {took:8.4}  {text}");
    }

    /// Runs a request and logs it. `describe` formats the data in the reply.
    fn request<T>(
        &self,
        request: impl Display,
        run: impl FnOnce() -> io::Result<T>,
        describe: impl FnOnce(&T) -> String,
    ) -> io::Result<T> {
        let at = self.start.elapsed();
        let result = run();
        let took = self.start.elapsed() - at;
        match &result {
            Ok(reply) => self.line(at, took, format_args!("{request}{}", describe(reply))),
            Err(error) => self.line(at, took, format_args!("{request}: failed: {error}")),
        }
        result
    }
}

pub struct RecordingHost<'a> {
    host: &'a mut dyn Host,
    log: Log,
    /// Keyboards connected when `devices` was last called.
    keyboards: Vec<UsbDevice>,
}

impl<'a> RecordingHost<'a> {
    pub fn new(host: &'a mut dyn Host, log: Log) -> Self {
        Self {
            host,
            log,
            keyboards: Vec::new(),
        }
    }
}

impl Host for RecordingHost<'_> {
    /// Logs only supported keyboards, and only when one connects or disconnects.
    fn devices(&mut self) -> Vec<UsbDevice> {
        let devices = self.host.devices();
        let is_keyboard = |device: &&UsbDevice| Connected::identify((*device).clone()).is_some();
        let keyboards: Vec<_> = devices.iter().filter(is_keyboard).cloned().collect();
        for device in &self.keyboards {
            if !keyboards.contains(device) {
                let UsbDevice { id, port } = device;
                self.log.note(format_args!("disconnected: {id} at {port}"));
            }
        }
        for device in &keyboards {
            if !self.keyboards.contains(device) {
                let UsbDevice { id, port } = device;
                self.log.note(format_args!("connected: {id} at {port}"));
            }
        }
        self.keyboards = keyboards;
        devices
    }

    fn open_hid(
        &mut self,
        device: &UsbDevice,
        channel: HidChannel,
    ) -> io::Result<Box<dyn HidDevice>> {
        let request = format!("open {} {channel:?} HID", device.id);
        let hid = self
            .log
            .request(request, || self.host.open_hid(device, channel), no_data)?;
        Ok(Box::new(RecordingDevice {
            device: hid,
            log: self.log.clone(),
        }))
    }

    fn open_bulk(&mut self, device: &UsbDevice) -> io::Result<Box<dyn BulkDevice>> {
        let request = format!("open {} bulk", device.id);
        let bulk = self
            .log
            .request(request, || self.host.open_bulk(device), no_data)?;
        Ok(Box::new(RecordingDevice {
            device: bulk,
            log: self.log.clone(),
        }))
    }

    fn now(&self) -> Duration {
        self.host.now()
    }

    fn sleep(&mut self, duration: Duration) {
        self.host.sleep(duration);
    }
}

struct RecordingDevice<T: ?Sized> {
    log: Log,
    device: Box<T>,
}

impl HidDevice for RecordingDevice<dyn HidDevice> {
    fn write(&mut self, report: &[u8]) -> io::Result<()> {
        let request = format!("write {}", hex(report));
        let device = &mut self.device;
        self.log.request(request, || device.write(report), no_data)
    }

    fn read(&mut self, timeout: Duration) -> io::Result<Vec<u8>> {
        let device = &mut self.device;
        self.log.request("read", || device.read(timeout), data)
    }

    fn set_feature(&mut self, report: &[u8]) -> io::Result<()> {
        let request = format!("set feature {}", hex(report));
        let device = &mut self.device;
        self.log
            .request(request, || device.set_feature(report), no_data)
    }

    fn get_feature(&mut self, report_id: u8, len: usize) -> io::Result<Vec<u8>> {
        let request = format!("get feature {report_id}");
        let device = &mut self.device;
        self.log
            .request(request, || device.get_feature(report_id, len), data)
    }
}

impl BulkDevice for RecordingDevice<dyn BulkDevice> {
    fn write(&mut self, packet: &[u8], timeout: Duration) -> io::Result<()> {
        let request = format!("write {}", hex(packet));
        let device = &mut self.device;
        self.log
            .request(request, || device.write(packet, timeout), no_data)
    }

    fn read(&mut self, timeout: Duration) -> io::Result<Vec<u8>> {
        let device = &mut self.device;
        self.log.request("read", || device.read(timeout), data)
    }
}

fn no_data<T>(_: &T) -> String {
    String::new()
}

fn data(reply: &impl AsRef<[u8]>) -> String {
    format!(": {}", hex(reply.as_ref()))
}
