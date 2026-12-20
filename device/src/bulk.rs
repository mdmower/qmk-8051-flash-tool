// SPDX-License-Identifier: GPL-3.0-or-later

//! WCH bootloader bulk endpoints. On Windows, these require the WinUSB driver.

use std::io;
use std::time::Duration;

use flash_core::{BulkDevice, UsbDevice};
use nusb::descriptors::TransferType;
use nusb::transfer::{Bulk, Direction, In, Out, TransferError};
use nusb::{Endpoint, MaybeFuture};

use crate::os;

const OUT_ENDPOINT: u8 = 0x02;

struct BulkEndpoints {
    input: Endpoint<Bulk, In>,
    output: Endpoint<Bulk, Out>,
}

pub fn open(device: &UsbDevice) -> io::Result<Box<dyn BulkDevice>> {
    let info = find(device)?;
    #[cfg(windows)]
    if !info
        .driver()
        .is_some_and(|driver| driver.eq_ignore_ascii_case("WinUSB"))
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the WCH bootloader's WinUSB driver is not installed",
        ));
    }
    let interface = info.open().wait()?.claim_interface(0).wait()?;
    let descriptor = interface
        .descriptor()
        .ok_or_else(|| io::Error::other("the bootloader's USB interface has no descriptor"))?;
    let input = descriptor
        .endpoints()
        .find(|endpoint| {
            endpoint.direction() == Direction::In && endpoint.transfer_type() == TransferType::Bulk
        })
        .ok_or_else(|| io::Error::other("the bootloader has no bulk IN endpoint"))?
        .address();
    Ok(Box::new(BulkEndpoints {
        input: interface.endpoint(input)?,
        output: interface.endpoint(OUT_ENDPOINT)?,
    }))
}

/// Finds the `nusb` entry for a device.
pub fn find(device: &UsbDevice) -> io::Result<nusb::DeviceInfo> {
    nusb::list_devices()
        .wait()?
        .find(|info| {
            info.vendor_id() == device.id.vendor
                && info.product_id() == device.id.product
                && os::port(info).as_deref() == Some(device.port.as_str())
        })
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "the keyboard was disconnected"))
}

impl BulkDevice for BulkEndpoints {
    fn write(&mut self, packet: &[u8], timeout: Duration) -> io::Result<()> {
        let completion = self
            .output
            .transfer_blocking(packet.to_vec().into(), timeout);
        completion.status.map_err(transfer_error)
    }

    fn read(&mut self, timeout: Duration) -> io::Result<Vec<u8>> {
        let buffer = nusb::transfer::Buffer::new(self.input.max_packet_size());
        let completion = self.input.transfer_blocking(buffer, timeout);
        completion.status.map_err(transfer_error)?;
        Ok(completion.buffer.into_vec())
    }
}

/// `nusb` reports timeouts as canceled transfers.
pub fn transfer_error(error: TransferError) -> io::Error {
    match error {
        TransferError::Cancelled => {
            io::Error::new(io::ErrorKind::TimedOut, "timed out waiting for a reply")
        }
        error => error.into(),
    }
}
