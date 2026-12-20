// SPDX-License-Identifier: GPL-3.0-or-later

//! Implements `flash-core`'s `Host` trait for real keyboards on Linux and Windows.

mod bulk;
#[cfg(target_os = "linux")]
mod descriptor;
#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod os;
#[cfg(windows)]
#[path = "windows.rs"]
mod os;

use std::io;
use std::thread;
use std::time::{Duration, Instant};

use flash_core::{BulkDevice, HidChannel, HidDevice, Host, UsbDevice};

/// How long to wait for the OS to make a newly connected device usable. Windows takes several
/// seconds the first time it sees a USB ID.
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
const OPEN_INTERVAL: Duration = Duration::from_millis(100);

pub struct UsbHost {
    start: Instant,
}

impl UsbHost {
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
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
        retry(|| os::open_hid(device, channel))
    }

    fn open_bulk(&mut self, device: &UsbDevice) -> io::Result<Box<dyn BulkDevice>> {
        retry(|| bulk::open(device))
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
fn retry<T>(mut open: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let deadline = Instant::now() + OPEN_TIMEOUT;
    loop {
        match open() {
            Err(_) if Instant::now() < deadline => thread::sleep(OPEN_INTERVAL),
            result => return result,
        }
    }
}
