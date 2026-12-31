// SPDX-License-Identifier: GPL-3.0-or-later

//! Implements `flash-core`'s `Host` trait for real keyboards on Linux and Windows.

#[cfg(target_os = "linux")]
mod bulk;
pub mod clock;
#[cfg(target_os = "linux")]
mod descriptor;
#[cfg(windows)]
pub mod driver;
#[cfg(windows)]
mod libusb0;
#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod os;
#[cfg(windows)]
#[path = "windows.rs"]
mod os;
#[cfg(target_os = "linux")]
pub mod udev;

use std::io;
use std::thread;
use std::time::{Duration, Instant};

use flash_core::{BulkDevice, HidChannel, HidDevice, Host, UsbDevice};

/// How long to wait for the OS to make a newly connected device usable. Windows takes several
/// seconds the first time it sees a USB ID.
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const OPEN_INTERVAL: Duration = Duration::from_millis(100);

pub struct UsbHost {
    start: Instant,
    open_timeout: Duration,
}

impl UsbHost {
    pub fn new() -> Self {
        Self::with_open_timeout(OPEN_TIMEOUT)
    }

    /// Creates an instance with a custom open timeout. Use this for keyboards that have been
    /// connected for a while, where an open error is likely permanent.
    pub fn with_open_timeout(open_timeout: Duration) -> Self {
        Self {
            start: Instant::now(),
            open_timeout,
        }
    }
}

impl Default for UsbHost {
    fn default() -> Self {
        Self::new()
    }
}

impl Host for UsbHost {
    fn devices(&mut self) -> Vec<UsbDevice> {
        os::devices()
    }

    fn open_hid(
        &mut self,
        device: &UsbDevice,
        channel: HidChannel,
    ) -> io::Result<Box<dyn HidDevice>> {
        retry(self.open_timeout, || os::open_hid(device, channel))
    }

    fn open_bulk(&mut self, device: &UsbDevice) -> io::Result<Box<dyn BulkDevice>> {
        os::open_bulk(device, self.open_timeout)
    }

    fn now(&self) -> Duration {
        self.start.elapsed()
    }

    fn sleep(&mut self, duration: Duration) {
        thread::sleep(duration);
    }
}

/// Retries `open` until it succeeds or the timeout expires, returning the last error on
/// failure.
pub(crate) fn retry<T>(
    timeout: Duration,
    mut open: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    let deadline = Instant::now() + timeout;
    loop {
        match open() {
            Err(_) if Instant::now() < deadline => thread::sleep(OPEN_INTERVAL),
            result => return result,
        }
    }
}
