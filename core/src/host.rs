// SPDX-License-Identifier: GPL-3.0-or-later

//! Interface between the protocols and the host: finding USB devices, sending reports and
//! packets, and waiting.

use std::fmt;
use std::io;
use std::time::Duration;

use crate::error::Cause;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UsbId {
    pub vendor: u16,
    pub product: u16,
}

impl UsbId {
    pub const fn new(vendor: u16, product: u16) -> Self {
        Self { vendor, product }
    }
}

impl fmt::Display for UsbId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04x}:{:04x}", self.vendor, self.product)
    }
}

impl fmt::Debug for UsbId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsbDevice {
    pub id: UsbId,
    /// The USB port the device is connected to, in the OS's native format. A keyboard that restarts
    /// with a different USB ID reappears at the same port.
    pub port: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HidChannel {
    /// Interface 1 of a CH555 keyboard running stock firmware or the Evision bootloader.
    Evision,
    /// Feature reports 5 and 6 of an SH68F90A keyboard. Firmware exposes only report 5 (6 bytes
    /// including the report ID); the bootloader exposes both (report 6 is 2,050 bytes).
    Sinowealth,
    /// QMK's raw HID interface.
    Raw,
}

/// Access to USB devices and time.
pub trait Host {
    /// Returns all connected USB devices, including ones that cannot be opened yet.
    fn devices(&mut self) -> Vec<UsbDevice>;

    /// Opens a HID device. Waits a few seconds if the OS is not yet ready for a newly connected
    /// device, and fails if the device lacks the channel's reports.
    fn open_hid(
        &mut self,
        device: &UsbDevice,
        channel: HidChannel,
    ) -> io::Result<Box<dyn HidDevice>>;

    /// Opens the WCH bootloader's bulk endpoints. Waits a few seconds if the OS is not yet ready
    /// for a newly connected device, but fails immediately if waiting will not help (for example,
    /// if Windows bound a different driver).
    fn open_bulk(&mut self, device: &UsbDevice) -> io::Result<Box<dyn BulkDevice>>;

    /// Returns the elapsed time since a fixed point in the past.
    fn now(&self) -> Duration;

    fn sleep(&mut self, duration: Duration);
}

/// An open HID device. Every report starts with its report ID, or 0 if the device does not use
/// report IDs.
pub trait HidDevice {
    fn write(&mut self, report: &[u8]) -> io::Result<()>;

    /// Reads one input report, failing with `ErrorKind::TimedOut` if none arrives in time.
    fn read(&mut self, timeout: Duration) -> io::Result<Vec<u8>>;

    fn set_feature(&mut self, report: &[u8]) -> io::Result<()>;

    /// Reads a feature report of up to `len` bytes, including the report ID.
    fn get_feature(&mut self, report_id: u8, len: usize) -> io::Result<Vec<u8>>;
}

pub trait BulkDevice {
    fn write(&mut self, packet: &[u8], timeout: Duration) -> io::Result<()>;

    fn read(&mut self, timeout: Duration) -> io::Result<Vec<u8>>;
}

/// Returns the single connected device matching one of the given IDs. Fails if multiple devices
/// match, since different keyboard models share stock and bootloader IDs.
pub fn find_only(host: &mut dyn Host, ids: &[UsbId]) -> Result<UsbDevice, Cause> {
    let mut found = host.devices();
    found.retain(|device| ids.contains(&device.id));
    match found.len() {
        0 => Err(Cause::NotFound(ids.to_vec())),
        1 => Ok(found.remove(0)),
        _ => Err(Cause::SeveralFound(found)),
    }
}

/// Waits for a device with the given ID to appear at the given port.
pub fn wait_at_port(
    host: &mut dyn Host,
    port: &str,
    id: UsbId,
    timeout: Duration,
) -> Result<UsbDevice, Cause> {
    let deadline = host.now() + timeout;
    loop {
        let found = host
            .devices()
            .into_iter()
            .find(|device| device.port == port && device.id == id);
        if let Some(device) = found {
            return Ok(device);
        }
        if host.now() >= deadline {
            return Err(Cause::DidNotAppear(id));
        }
        host.sleep(POLL_INTERVAL);
    }
}

pub(crate) const POLL_INTERVAL: Duration = Duration::from_millis(250);
