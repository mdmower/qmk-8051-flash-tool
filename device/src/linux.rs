// SPDX-License-Identifier: GPL-3.0-or-later

//! Device access through sysfs, hidraw, and usbfs.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use flash_core::protocol::sinowealth;
use flash_core::{BulkDevice, HidChannel, HidDevice, UsbDevice, UsbId};
use nusb::transfer::{ControlIn, ControlOut, ControlType, Recipient};
use nusb::{Interface, MaybeFuture};

use crate::bulk;
use crate::descriptor::{ReportDescriptor, has_channel};

const SYSFS_DEVICES: &str = "/sys/bus/usb/devices";

pub fn devices() -> Vec<UsbDevice> {
    let Ok(entries) = fs::read_dir(SYSFS_DEVICES) else {
        return Vec::new();
    };
    let mut devices: Vec<_> = entries
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            // Interfaces are also listed here, but they have no IDs.
            Some(UsbDevice {
                id: UsbId::new(hex_file(&path, "idVendor")?, hex_file(&path, "idProduct")?),
                port: path.file_name()?.to_str()?.to_owned(),
            })
        })
        .collect();
    devices.sort_by(|a, b| a.port.cmp(&b.port));
    devices
}

fn hex_file(directory: &Path, name: &str) -> Option<u16> {
    let text = fs::read_to_string(directory.join(name)).ok()?;
    u16::from_str_radix(text.trim(), 16).ok()
}

/// Returns the device's sysfs name, such as `1-6.2`.
pub fn port(info: &nusb::DeviceInfo) -> Option<String> {
    Some(info.sysfs_path().file_name()?.to_str()?.to_owned())
}

pub fn open_hid(device: &UsbDevice, channel: HidChannel) -> io::Result<Box<dyn HidDevice>> {
    if device.id == sinowealth::BOOTLOADER_ID {
        return Ok(Box::new(ControlHid::open(device)?));
    }
    for (number, node, descriptor) in hid_nodes(device)? {
        if has_channel(channel, number, &descriptor) {
            return Ok(Box::new(HidRaw {
                file: OpenOptions::new().read(true).write(true).open(node)?,
                has_report_ids: descriptor.has_report_ids(),
            }));
        }
    }
    Err(no_channel())
}

pub fn open_bulk(device: &UsbDevice, timeout: Duration) -> io::Result<Box<dyn BulkDevice>> {
    crate::retry(timeout, || bulk::open(device))
}

fn no_channel() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        "the keyboard does not have the expected HID interface",
    )
}

/// Returns the interface number, hidraw node, and report descriptor for each HID interface
/// on `device`.
fn hid_nodes(device: &UsbDevice) -> io::Result<Vec<(u8, PathBuf, ReportDescriptor)>> {
    let directory = Path::new(SYSFS_DEVICES).join(&device.port);
    // Verify the USB ID in case a different device was plugged into this port after `device` was
    // listed.
    let id = hex_file(&directory, "idVendor").zip(hex_file(&directory, "idProduct"));
    if id != Some((device.id.vendor, device.id.product)) {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "the keyboard was disconnected",
        ));
    }
    let mut nodes = Vec::new();
    for interface in subdirectories(&directory)? {
        let Some(number) = hex_file(&interface, "bInterfaceNumber") else {
            continue;
        };
        for hid in subdirectories(&interface)? {
            let Ok(descriptor) = fs::read(hid.join("report_descriptor")) else {
                continue;
            };
            // A missing hidraw directory here is not fatal; another HID device on the keyboard may
            // still have one.
            let Ok(hidraws) = subdirectories(&hid.join("hidraw")) else {
                continue;
            };
            for hidraw in hidraws {
                let node = Path::new("/dev").join(hidraw.file_name().unwrap_or_default());
                nodes.push((number as u8, node, ReportDescriptor::parse(&descriptor)));
            }
        }
    }
    Ok(nodes)
}

fn subdirectories(directory: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = fs::read_dir(directory)?.collect::<io::Result<Vec<_>>>()?;
    let paths = entries.into_iter().map(|entry| entry.path());
    Ok(paths.filter(|path| path.is_dir()).collect())
}

struct HidRaw {
    file: File,
    has_report_ids: bool,
}

const MAX_REPORT_LEN: usize = 4096;

impl HidRaw {
    /// Runs the `HIDIOCSFEATURE` or `HIDIOCGFEATURE` ioctl and returns the number of bytes
    /// transferred.
    fn feature_ioctl(&self, number: libc::c_ulong, report: &mut [u8]) -> io::Result<usize> {
        const READ_WRITE: libc::c_ulong = 3;
        let request = READ_WRITE << 30
            | (report.len() as libc::c_ulong) << 16
            | libc::c_ulong::from(b'H') << 8
            | number;
        // SAFETY: the request encodes `report`'s length, and the kernel will not access past it.
        let result =
            unsafe { libc::ioctl(self.file.as_raw_fd(), request as _, report.as_mut_ptr()) };
        usize::try_from(result).map_err(|_| io::Error::last_os_error())
    }
}

impl HidDevice for HidRaw {
    fn write(&mut self, report: &[u8]) -> io::Result<()> {
        self.file.write_all(report)
    }

    fn read(&mut self, timeout: Duration) -> io::Result<Vec<u8>> {
        let deadline = Instant::now() + timeout;
        loop {
            let mut poll = libc::pollfd {
                fd: self.file.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let remaining = deadline.saturating_duration_since(Instant::now());
            let timeout = i32::try_from(remaining.as_millis()).unwrap_or(i32::MAX);
            // SAFETY: `poll` points to one valid entry.
            match unsafe { libc::poll(&mut poll, 1, timeout) } {
                0 => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "timed out waiting for a reply",
                    ));
                }
                result if result > 0 => break,
                _ => {
                    // Retry if `poll` was interrupted by a signal (for example, Ctrl+C in the CLI).
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::Interrupted {
                        return Err(error);
                    }
                }
            }
        }
        // hidraw only includes a report ID if the device uses report IDs.
        let mut report = vec![0; MAX_REPORT_LEN];
        let start = usize::from(!self.has_report_ids);
        let len = self.file.read(&mut report[start..])?;
        report.truncate(start + len);
        Ok(report)
    }

    fn set_feature(&mut self, report: &[u8]) -> io::Result<()> {
        const SET_FEATURE: libc::c_ulong = 0x06;
        self.feature_ioctl(SET_FEATURE, &mut report.to_vec())?;
        Ok(())
    }

    fn get_feature(&mut self, report_id: u8, len: usize) -> io::Result<Vec<u8>> {
        const GET_FEATURE: libc::c_ulong = 0x07;
        let mut report = vec![0; len];
        report[0] = report_id;
        let len = self.feature_ioctl(GET_FEATURE, &mut report)?;
        report.truncate(len);
        Ok(report)
    }
}

/// HID access for the Sinowealth bootloader via control transfers. Its interface descriptor
/// declares no endpoints, so the kernel's HID driver ignores it and creates no hidraw node.
struct ControlHid {
    interface: Interface,
}

const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);

impl ControlHid {
    fn open(device: &UsbDevice) -> io::Result<Self> {
        let device = bulk::find(device)?.open().wait()?;
        let interface = device.claim_interface(0).wait()?;
        let hid = Self { interface };
        let descriptor = ReportDescriptor::parse(&hid.report_descriptor()?);
        if !has_channel(HidChannel::Sinowealth, 0, &descriptor)
            || !descriptor.has_feature_report(6, 2050)
        {
            return Err(no_channel());
        }
        Ok(hid)
    }

    fn report_descriptor(&self) -> io::Result<Vec<u8>> {
        const GET_DESCRIPTOR: u8 = 0x06;
        const REPORT_DESCRIPTOR: u16 = 0x2200;
        self.control_in(
            ControlType::Standard,
            GET_DESCRIPTOR,
            REPORT_DESCRIPTOR,
            1024,
        )
    }

    fn control_in(
        &self,
        control_type: ControlType,
        request: u8,
        value: u16,
        length: u16,
    ) -> io::Result<Vec<u8>> {
        let request = ControlIn {
            control_type,
            recipient: Recipient::Interface,
            request,
            value,
            index: 0,
            length,
        };
        let reply = self.interface.control_in(request, CONTROL_TIMEOUT).wait();
        reply.map_err(bulk::transfer_error)
    }
}

/// Returns the `wValue` field for a HID class feature report request.
fn feature_value(report_id: u8) -> u16 {
    const FEATURE: u8 = 3;
    u16::from_be_bytes([FEATURE, report_id])
}

impl HidDevice for ControlHid {
    fn write(&mut self, _report: &[u8]) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn read(&mut self, _timeout: Duration) -> io::Result<Vec<u8>> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn set_feature(&mut self, report: &[u8]) -> io::Result<()> {
        const SET_REPORT: u8 = 0x09;
        let request = ControlOut {
            control_type: ControlType::Class,
            recipient: Recipient::Interface,
            request: SET_REPORT,
            value: feature_value(report[0]),
            index: 0,
            data: report,
        };
        let reply = self.interface.control_out(request, CONTROL_TIMEOUT).wait();
        reply.map_err(bulk::transfer_error)
    }

    fn get_feature(&mut self, report_id: u8, len: usize) -> io::Result<Vec<u8>> {
        const GET_REPORT: u8 = 0x01;
        let len = len as u16;
        self.control_in(
            ControlType::Class,
            GET_REPORT,
            feature_value(report_id),
            len,
        )
    }
}
