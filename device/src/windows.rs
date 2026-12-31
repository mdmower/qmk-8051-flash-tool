// SPDX-License-Identifier: GPL-3.0-or-later

//! Device access via cfgmgr32 and hid.dll (no extra driver or administrator rights required), and
//! via libusb0.dll for the WCH bootloader (requires the libusb-win32 driver).

use std::io;
use std::iter;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr;
use std::thread;
use std::time::{Duration, Instant};

use flash_core::protocol::{evision, sinowealth};
use flash_core::{BulkDevice, HidChannel, HidDevice, UsbDevice, UsbId};
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_DRP_LOCATION_INFORMATION, CM_DRP_LOCATION_PATHS, CM_DRP_SERVICE,
    CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_GETIDLIST_FILTER_ENUMERATOR,
    CM_GETIDLIST_FILTER_PRESENT, CM_Get_Child, CM_Get_DevNode_Registry_PropertyW,
    CM_Get_DevNode_Status, CM_Get_Device_ID_List_SizeW, CM_Get_Device_ID_ListW, CM_Get_Device_IDW,
    CM_Get_Device_Interface_List_SizeW, CM_Get_Device_Interface_ListW, CM_Get_Sibling,
    CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW, CR_BUFFER_SMALL, CR_SUCCESS, DN_HAS_PROBLEM,
    DN_STARTED, MAX_DEVICE_ID_LEN,
};
use windows_sys::Win32::Devices::HumanInterfaceDevice::{
    HIDP_CAPS, HidD_FreePreparsedData, HidD_GetHidGuid, HidD_GetPreparsedData, HidP_GetCaps,
};
use windows_sys::Win32::Foundation::{
    ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, ReadFile,
    WriteFile,
};
use windows_sys::Win32::System::IO::{
    CancelIoEx, DeviceIoControl, GetOverlappedResult, OVERLAPPED,
};
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows_sys::core::GUID;

const IOCTL_HID_SET_FEATURE: u32 = 0x000B_0191;
const IOCTL_HID_GET_FEATURE: u32 = 0x000B_0192;

/// Matches the Linux kernel's control transfer timeout.
const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(iter::once(0)).collect()
}

/// Splits a list of null-terminated strings.
fn strings(list: &[u16]) -> Vec<String> {
    list.split(|&unit| unit == 0)
        .filter(|text| !text.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

pub fn devices() -> Vec<UsbDevice> {
    let mut devices: Vec<_> = instance_ids()
        .into_iter()
        .filter_map(|instance| {
            Some(UsbDevice {
                id: usb_id(&instance)?,
                port: location(&instance)?,
            })
        })
        .collect();
    devices.sort_by(|a, b| a.port.cmp(&b.port));
    devices
}

/// Returns the instance IDs of connected USB devices and interfaces, including those without a
/// driver.
fn instance_ids() -> Vec<String> {
    let enumerator = wide("USB");
    let flags = CM_GETIDLIST_FILTER_ENUMERATOR | CM_GETIDLIST_FILTER_PRESENT;
    loop {
        let mut len = 0;
        // SAFETY: both pointers are valid, and `enumerator` is null-terminated.
        let result = unsafe { CM_Get_Device_ID_List_SizeW(&mut len, enumerator.as_ptr(), flags) };
        if result != CR_SUCCESS {
            return Vec::new();
        }
        let mut list = vec![0; len as usize];
        // SAFETY: `list` has space for `len` elements.
        let result =
            unsafe { CM_Get_Device_ID_ListW(enumerator.as_ptr(), list.as_mut_ptr(), len, flags) };
        match result {
            CR_SUCCESS => return strings(&list),
            // A device connected between the two calls.
            CR_BUFFER_SMALL => {}
            _ => return Vec::new(),
        }
    }
}

/// Parses a USB ID from an instance ID like `USB\VID_320F&PID_5000\...`. Returns `None` for
/// composite device interfaces, which have `&MI_xx` after the product ID.
fn usb_id(instance: &str) -> Option<UsbId> {
    let hardware = instance.split('\\').nth(1)?.to_ascii_uppercase();
    let (vendor, product) = hardware.strip_prefix("VID_")?.split_once("&PID_")?;
    Some(UsbId::new(
        u16::from_str_radix(vendor, 16).ok()?,
        u16::from_str_radix(product, 16).ok()?,
    ))
}

/// Returns the interface number from an instance ID, or `None` if the device is not composite.
fn interface_number(instance: &str) -> Option<u8> {
    let (_, rest) = instance.split_once("&MI_")?;
    u8::from_str_radix(rest.get(..2)?, 16).ok()
}

fn locate(instance: &str) -> Option<u32> {
    let mut node = 0;
    // SAFETY: the instance ID is null-terminated.
    let result =
        unsafe { CM_Locate_DevNodeW(&mut node, wide(instance).as_ptr(), CM_LOCATE_DEVNODE_NORMAL) };
    (result == CR_SUCCESS).then_some(node)
}

/// Returns the device's location path, which depends only on the port.
fn location(instance: &str) -> Option<String> {
    let node = locate(instance)?;
    let property = |property| node_strings(node, property).into_iter().next();
    property(CM_DRP_LOCATION_PATHS)
        .or_else(|| property(CM_DRP_LOCATION_INFORMATION))
        .or_else(|| Some(instance.to_owned()))
}

fn node_strings(node: u32, property: u32) -> Vec<String> {
    let mut buffer = [0u16; 1024];
    let mut len = size_of_val(&buffer) as u32;
    // SAFETY: `len` is the size of `buffer` in bytes.
    let result = unsafe {
        CM_Get_DevNode_Registry_PropertyW(
            node,
            property,
            ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut len,
            0,
        )
    };
    if result != CR_SUCCESS {
        return Vec::new();
    }
    strings(&buffer[..len as usize / 2])
}

/// Returns the status flags and problem code for a device node.
fn node_status(node: u32) -> (u32, u32) {
    let (mut status, mut problem) = (0, 0);
    // SAFETY: both pointers are valid for writes.
    let result = unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, node, 0) };
    if result != CR_SUCCESS {
        return (0, 0);
    }
    (status, problem)
}

/// Returns the device node for `device`, or `None` if it is not connected.
fn find_node(device: &UsbDevice) -> Option<u32> {
    instance_ids()
        .iter()
        .find(|instance| {
            usb_id(instance) == Some(device.id)
                && location(instance).as_deref() == Some(device.port.as_str())
        })
        .and_then(|instance| locate(instance))
}

/// Returns all device nodes below `node`.
fn descendants(node: u32) -> Vec<u32> {
    let mut nodes = Vec::new();
    let mut child = 0;
    // SAFETY: `child` is valid for writes.
    let mut result = unsafe { CM_Get_Child(&mut child, node, 0) };
    while result == CR_SUCCESS {
        nodes.push(child);
        nodes.extend(descendants(child));
        let previous = child;
        // SAFETY: `child` is valid for writes.
        result = unsafe { CM_Get_Sibling(&mut child, previous, 0) };
    }
    nodes
}

fn instance_id(node: u32) -> Option<String> {
    let mut buffer = [0; MAX_DEVICE_ID_LEN as usize + 1];
    // SAFETY: the length passed matches `buffer`.
    let result = unsafe { CM_Get_Device_IDW(node, buffer.as_mut_ptr(), buffer.len() as u32, 0) };
    (result == CR_SUCCESS).then(|| strings(&buffer).into_iter().next())?
}

/// Returns the path for opening a HID collection, or `None` if `instance` is not a HID
/// collection.
fn hid_path(instance: &str) -> Option<String> {
    let mut guid = GUID::from_u128(0);
    // SAFETY: `guid` is valid for writes.
    unsafe { HidD_GetHidGuid(&mut guid) };
    let instance = wide(instance);
    let mut len = 0;
    // SAFETY: the pointers are valid, and `instance` is null-terminated.
    let result = unsafe {
        CM_Get_Device_Interface_List_SizeW(
            &mut len,
            &guid,
            instance.as_ptr(),
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
        )
    };
    if result != CR_SUCCESS {
        return None;
    }
    let mut list = vec![0; len as usize];
    // SAFETY: `list` has space for `len` elements.
    let result = unsafe {
        CM_Get_Device_Interface_ListW(
            &guid,
            instance.as_ptr(),
            list.as_mut_ptr(),
            len,
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
        )
    };
    (result == CR_SUCCESS).then(|| strings(&list).into_iter().next())?
}

/// Opens every collection used by `channel`. Windows splits an interface into one
/// collection per top-level usage, so the Sinowealth bootloader's two reports are in
/// separate collections.
pub fn open_hid(device: &UsbDevice, channel: HidChannel) -> io::Result<Box<dyn HidDevice>> {
    let not_found = |text| io::Error::new(io::ErrorKind::NotFound, text);
    let node = find_node(device).ok_or_else(|| not_found("the keyboard was disconnected"))?;
    let mut collections = Vec::new();
    for instance in descendants(node).into_iter().filter_map(instance_id) {
        let Some(path) = hid_path(&instance) else {
            continue;
        };
        // Without requesting read or write access, Windows allows opening even collections it
        // reserves for itself.
        let Ok(caps) = open_file(&path, 0).and_then(|handle| capabilities(&handle)) else {
            continue;
        };
        if uses_collection(device.id, channel, interface_number(&instance), &caps) {
            collections.push(Collection {
                handle: open_file(&path, GENERIC_READ | GENERIC_WRITE)?,
                caps,
            });
        }
    }
    let expected = if device.id == sinowealth::BOOTLOADER_ID {
        2
    } else {
        1
    };
    if collections.len() != expected {
        return Err(not_found(
            "the keyboard does not have the expected HID interface",
        ));
    }
    Ok(Box::new(Collections(collections)))
}

/// Opens the WCH bootloader. Waits up to `timeout` for Windows to start the libusb-win32 driver,
/// but fails immediately if a different driver is bound, since Windows will not switch drivers on
/// its own.
pub fn open_bulk(device: &UsbDevice, timeout: Duration) -> io::Result<Box<dyn BulkDevice>> {
    let deadline = Instant::now() + timeout;
    loop {
        let error = match find_node(device) {
            None => io::Error::new(io::ErrorKind::NotFound, "the keyboard was disconnected"),
            Some(node) => {
                let service = node_strings(node, CM_DRP_SERVICE).into_iter().next();
                let (status, problem) = node_status(node);
                match service {
                    Some(service) if service.eq_ignore_ascii_case("libusb0") => {
                        if status & DN_HAS_PROBLEM != 0 {
                            io::Error::other(format!(
                                "libusb-win32 could not start the WCH bootloader (problem code \
                                 {problem})"
                            ))
                        } else if status & DN_STARTED != 0
                            && let Some(bulk) = crate::libusb0::open(device.id)?
                        {
                            return Ok(bulk);
                        } else {
                            // libusb0.dll only lists a device after the driver starts it.
                            io::Error::other(
                                "the WCH bootloader uses libusb-win32, but libusb0.dll does not \
                                 list it",
                            )
                        }
                    }
                    Some(service) => {
                        return Err(io::Error::new(
                            io::ErrorKind::Unsupported,
                            format!(
                                "the WCH bootloader uses the {service} driver instead of \
                                 libusb-win32"
                            ),
                        ));
                    }
                    None => io::Error::new(
                        io::ErrorKind::Unsupported,
                        "the WCH bootloader has no driver",
                    ),
                }
            }
        };
        if Instant::now() >= deadline {
            return Err(error);
        }
        thread::sleep(crate::OPEN_INTERVAL);
    }
}

fn uses_collection(
    id: UsbId,
    channel: HidChannel,
    interface: Option<u8>,
    caps: &HIDP_CAPS,
) -> bool {
    const STOCK_PAGE: u16 = 0xFF1C;
    const CONSUMER_PAGE: u16 = 0x000C;
    const VENDOR_PAGE: u16 = 0xFF00;
    const RAW_HID_PAGE: u16 = 0xFF60;
    match channel {
        HidChannel::Evision => {
            let page = if id == evision::BOOTLOADER_ID {
                CONSUMER_PAGE
            } else {
                STOCK_PAGE
            };
            interface == Some(1) && caps.UsagePage == page
        }
        HidChannel::Sinowealth => {
            caps.UsagePage == VENDOR_PAGE && matches!(caps.FeatureReportByteLength, 6 | 2050)
        }
        HidChannel::Raw => interface == Some(1) && caps.UsagePage == RAW_HID_PAGE,
    }
}

fn open_file(path: &str, access: u32) -> io::Result<OwnedHandle> {
    // SAFETY: the path is null-terminated.
    let handle = unsafe {
        CreateFileW(
            wide(path).as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the handle is valid and not owned by anything else.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn capabilities(handle: &OwnedHandle) -> io::Result<HIDP_CAPS> {
    let mut data = 0;
    // SAFETY: the handle is an open HID collection, and `data` is freed below.
    if !unsafe { HidD_GetPreparsedData(handle.as_raw_handle(), &mut data) } {
        return Err(io::Error::last_os_error());
    }
    let mut caps = HIDP_CAPS::default();
    // SAFETY: `data` is valid until it is freed.
    unsafe {
        HidP_GetCaps(data, &mut caps);
        HidD_FreePreparsedData(data);
    }
    Ok(caps)
}

struct Collection {
    handle: OwnedHandle,
    caps: HIDP_CAPS,
}

impl Collection {
    /// Starts an overlapped operation and waits for it to finish. Returns the number of bytes
    /// transferred.
    fn run(
        &self,
        timeout: Duration,
        start: impl FnOnce(HANDLE, *mut OVERLAPPED) -> i32,
    ) -> io::Result<usize> {
        let handle = self.handle.as_raw_handle();
        // SAFETY: null is valid for the optional pointer arguments.
        let event = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the handle is valid and not owned by anything else.
        let event = unsafe { OwnedHandle::from_raw_handle(event) };
        let mut overlapped = OVERLAPPED {
            hEvent: event.as_raw_handle(),
            ..Default::default()
        };
        let mut len = 0;
        // SAFETY: `overlapped` and the caller's buffer stay valid until the operation finishes,
        // because we wait for completion even after canceling.
        unsafe {
            if start(handle, &mut overlapped) == 0 && GetLastError() != ERROR_IO_PENDING {
                return Err(io::Error::last_os_error());
            }
            let timeout = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
            if WaitForSingleObject(event.as_raw_handle(), timeout) != WAIT_OBJECT_0 {
                CancelIoEx(handle, &overlapped);
                // The I/O may have completed before CancelIoEx took effect.
                if GetOverlappedResult(handle, &overlapped, &mut len, 1) != 0 {
                    return Ok(len as usize);
                }
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "timed out waiting for a reply",
                ));
            }
            if GetOverlappedResult(handle, &overlapped, &mut len, 0) == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(len as usize)
    }

    fn feature_ioctl(&self, code: u32, report: &mut [u8]) -> io::Result<usize> {
        let len = report.len() as u32;
        let data = report.as_mut_ptr();
        let (output, output_len) = if code == IOCTL_HID_GET_FEATURE {
            (data, len)
        } else {
            (ptr::null_mut(), 0)
        };
        self.run(CONTROL_TIMEOUT, |handle, overlapped| {
            // SAFETY: `run` waits for the operation to finish, so `report` outlives it.
            unsafe {
                DeviceIoControl(
                    handle,
                    code,
                    data.cast(),
                    len,
                    output.cast(),
                    output_len,
                    ptr::null_mut(),
                    overlapped,
                )
            }
        })
    }
}

struct Collections(Vec<Collection>);

impl Collections {
    /// Returns the collection with the shortest feature report that fits `len` bytes, along
    /// with a buffer sized as Windows requires for that collection's reports.
    fn feature(&self, len: usize) -> io::Result<(&Collection, Vec<u8>)> {
        let feature_len =
            |collection: &&Collection| usize::from(collection.caps.FeatureReportByteLength);
        let collection = self
            .0
            .iter()
            .filter(|collection| feature_len(collection) >= len)
            .min_by_key(feature_len)
            .ok_or(io::ErrorKind::InvalidInput)?;
        Ok((collection, vec![0; feature_len(&collection)]))
    }
}

impl HidDevice for Collections {
    fn write(&mut self, report: &[u8]) -> io::Result<()> {
        let collection = &self.0[0];
        if report.len() != usize::from(collection.caps.OutputReportByteLength) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        collection.run(CONTROL_TIMEOUT, |handle, overlapped| {
            // SAFETY: `run` waits for the operation to finish, so `report` outlives it.
            unsafe {
                WriteFile(
                    handle,
                    report.as_ptr(),
                    report.len() as u32,
                    ptr::null_mut(),
                    overlapped,
                )
            }
        })?;
        Ok(())
    }

    fn read(&mut self, timeout: Duration) -> io::Result<Vec<u8>> {
        let collection = &self.0[0];
        let mut report = vec![0; usize::from(collection.caps.InputReportByteLength)];
        let (data, len) = (report.as_mut_ptr(), report.len() as u32);
        let len = collection.run(timeout, |handle, overlapped| {
            // SAFETY: `run` waits for the operation to finish, so `report` outlives it.
            unsafe { ReadFile(handle, data, len, ptr::null_mut(), overlapped) }
        })?;
        report.truncate(len);
        Ok(report)
    }

    fn set_feature(&mut self, report: &[u8]) -> io::Result<()> {
        let (collection, mut buffer) = self.feature(report.len())?;
        buffer[..report.len()].copy_from_slice(report);
        collection.feature_ioctl(IOCTL_HID_SET_FEATURE, &mut buffer)?;
        Ok(())
    }

    fn get_feature(&mut self, report_id: u8, len: usize) -> io::Result<Vec<u8>> {
        let (collection, mut buffer) = self.feature(len)?;
        buffer[0] = report_id;
        // Some drivers report a length of 0 even though they filled the buffer.
        let received = match collection.feature_ioctl(IOCTL_HID_GET_FEATURE, &mut buffer)? {
            0 => buffer.len(),
            received => received,
        };
        buffer.truncate(received.min(len));
        Ok(buffer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_instance_ids() {
        let device = r"USB\VID_320F&PID_5000\5&1A2B3C4D&0&3";
        assert_eq!(usb_id(device), Some(UsbId::new(0x320F, 0x5000)));
        assert_eq!(interface_number(device), None);

        let interface = r"HID\VID_320F&PID_5000&MI_01&Col02\7&1A2B3C4D&0&0001";
        assert_eq!(usb_id(interface), None);
        assert_eq!(interface_number(interface), Some(1));
        assert_eq!(usb_id(r"USB\ROOT_HUB30\4&1A2B3C4D&0&0"), None);
    }
}
