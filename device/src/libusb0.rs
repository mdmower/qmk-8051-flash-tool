// SPDX-License-Identifier: GPL-3.0-or-later

//! WCH bootloader bulk endpoints via libusb0.dll (installed in System32 by the libusb-win32 driver
//! package).
//!
//! WinUSB cannot start the WCH bootloader on a root hub port. When KMDF starts a device, it sends
//! GET_STATUS before SET_CONFIGURATION. The bootloader does not support GET_STATUS and stalls it,
//! and the CH555 continues returning STALL on endpoint 0 until firmware processes the next SETUP
//! packet. The bootloader polls the USB controller without setting bUX_INT_BUSY (which would make
//! the controller NAK until firmware handles each transfer). On a root port, the status stage of
//! SET_CONFIGURATION arrives before the bootloader has processed the request, so the host gets the
//! stale STALL and Windows reports Code 10. Behind a hub, split transactions delay the status stage
//! long enough for the bootloader to catch up. libusb-win32 avoids this because it does not send
//! GET_STATUS when starting a device.

use std::ffi::{CStr, OsString, c_char, c_int, c_ulong, c_void};
use std::io;
use std::mem;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::ptr;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

use flash_core::{BulkDevice, MissingDll, UsbId};
use windows_sys::Win32::Foundation::{ERROR_MOD_NOT_FOUND, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

const OUT_ENDPOINT: c_int = 0x02;
/// libusb0.dll returns this value negated when a transfer times out.
const ETRANSFER_TIMEDOUT: c_int = 116;
const LIBUSB_PATH_MAX: usize = 512;

// Structs from lusb0_usb.h, packed with 1-byte alignment.

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct EndpointDescriptor {
    length: u8,
    descriptor_type: u8,
    address: u8,
    attributes: u8,
    max_packet_size: u16,
    interval: u8,
    refresh: u8,
    synch_address: u8,
    extra: *const u8,
    extra_len: c_int,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct InterfaceDescriptor {
    length: u8,
    descriptor_type: u8,
    interface_number: u8,
    alternate_setting: u8,
    num_endpoints: u8,
    interface_class: u8,
    interface_subclass: u8,
    interface_protocol: u8,
    interface: u8,
    endpoint: *const EndpointDescriptor,
    extra: *const u8,
    extra_len: c_int,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Interface {
    altsetting: *const InterfaceDescriptor,
    num_altsetting: c_int,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct ConfigDescriptor {
    length: u8,
    descriptor_type: u8,
    total_length: u16,
    num_interfaces: u8,
    configuration_value: u8,
    configuration: u8,
    attributes: u8,
    max_power: u8,
    interface: *const Interface,
    extra: *const u8,
    extra_len: c_int,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct DeviceDescriptor {
    length: u8,
    descriptor_type: u8,
    usb: u16,
    device_class: u8,
    device_subclass: u8,
    device_protocol: u8,
    max_packet_size0: u8,
    vendor: u16,
    product: u16,
    device: u16,
    manufacturer: u8,
    product_string: u8,
    serial_number: u8,
    num_configurations: u8,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Device {
    next: *const Device,
    prev: *const Device,
    filename: [c_char; LIBUSB_PATH_MAX],
    bus: *const Bus,
    descriptor: DeviceDescriptor,
    config: *const ConfigDescriptor,
    dev: *const c_void,
    devnum: u8,
    num_children: u8,
    children: *const *const Device,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Bus {
    next: *const Bus,
    prev: *const Bus,
    dirname: [c_char; LIBUSB_PATH_MAX],
    devices: *const Device,
    location: c_ulong,
    root_dev: *const Device,
}

type Handle = *mut c_void;

/// libusb0.dll functions used by this module. Calling convention does not matter because x64 and
/// ARM64 Windows only have one.
struct Api {
    find_busses: unsafe extern "C" fn() -> c_int,
    find_devices: unsafe extern "C" fn() -> c_int,
    get_busses: unsafe extern "C" fn() -> *const Bus,
    open: unsafe extern "C" fn(*const Device) -> Handle,
    close: unsafe extern "C" fn(Handle) -> c_int,
    set_configuration: unsafe extern "C" fn(Handle, c_int) -> c_int,
    claim_interface: unsafe extern "C" fn(Handle, c_int) -> c_int,
    release_interface: unsafe extern "C" fn(Handle, c_int) -> c_int,
    bulk_write: unsafe extern "C" fn(Handle, c_int, *mut c_char, c_int, c_int) -> c_int,
    bulk_read: unsafe extern "C" fn(Handle, c_int, *mut c_char, c_int, c_int) -> c_int,
    strerror: unsafe extern "C" fn() -> *const c_char,
}

/// Loads libusb0.dll on first use and keeps it loaded. Failures are not cached, so the user can
/// install a missing DLL and retry without restarting. Callers must hold `LIST` to serialize
/// initialization.
fn api() -> io::Result<&'static Api> {
    static API: OnceLock<Api> = OnceLock::new();
    if let Some(api) = API.get() {
        return Ok(api);
    }
    let api = load()?;
    Ok(API.get_or_init(|| api))
}

fn load() -> io::Result<Api> {
    let name: Vec<u16> = "libusb0.dll\0".encode_utf16().collect();
    // SAFETY: the name is null-terminated. Searching only System32 prevents loading a copy from the
    // executable's directory.
    let module =
        unsafe { LoadLibraryExW(name.as_ptr(), ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if module.is_null() {
        let error = io::Error::last_os_error();
        let message = format!("could not load libusb0.dll from System32 ({error})");
        return Err(
            // Windows returns ERROR_MOD_NOT_FOUND whether libusb0.dll itself or one of its
            // dependencies is missing.
            if error.raw_os_error() != Some(ERROR_MOD_NOT_FOUND as i32) {
                io::Error::other(message)
            } else if is_in_system32("libusb0.dll") == Some(false) {
                io::Error::new(io::ErrorKind::Unsupported, "libusb0.dll is not in System32")
            } else {
                io::Error::new(io::ErrorKind::NotFound, MissingDll(message))
            },
        );
    }
    // SAFETY: each type matches the function's declaration in lusb0_usb.h.
    unsafe {
        let init: unsafe extern "C" fn() = function(module, c"usb_init")?;
        let api = Api {
            find_busses: function(module, c"usb_find_busses")?,
            find_devices: function(module, c"usb_find_devices")?,
            get_busses: function(module, c"usb_get_busses")?,
            open: function(module, c"usb_open")?,
            close: function(module, c"usb_close")?,
            set_configuration: function(module, c"usb_set_configuration")?,
            claim_interface: function(module, c"usb_claim_interface")?,
            release_interface: function(module, c"usb_release_interface")?,
            bulk_write: function(module, c"usb_bulk_write")?,
            bulk_read: function(module, c"usb_bulk_read")?,
            strerror: function(module, c"usb_strerror")?,
        };
        // Must be called once before any other libusb0.dll function.
        init();
        Ok(api)
    }
}

/// Checks whether `name` exists as a file in System32, returning `None` if the System32 directory
/// cannot be found.
fn is_in_system32(name: &str) -> Option<bool> {
    let mut buffer = [0u16; 260];
    // SAFETY: `buffer` is valid for writes up to the passed length.
    let len = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) };
    let len = usize::try_from(len)
        .ok()
        .filter(|&len| len > 0 && len < buffer.len())?;
    let folder = PathBuf::from(OsString::from_wide(&buffer[..len]));
    Some(folder.join(name).is_file())
}

type Export = unsafe extern "system" fn() -> isize;

/// Looks up the exported function `name` in `module`.
///
/// # Safety
///
/// `F` must be a function pointer type matching the function's signature.
unsafe fn function<F: Copy>(module: HMODULE, name: &CStr) -> io::Result<F> {
    const { assert!(size_of::<F>() == size_of::<Export>()) };
    // SAFETY: the name is null-terminated.
    let address = unsafe { GetProcAddress(module, name.as_ptr().cast()) }.ok_or_else(|| {
        let message = format!("libusb0.dll has no {} function", name.to_string_lossy());
        io::Error::new(io::ErrorKind::Unsupported, message)
    })?;
    // SAFETY: the caller guarantees that `F` matches the function's signature.
    Ok(unsafe { mem::transmute_copy::<Export, F>(&address) })
}

/// Serializes loading libusb0.dll and rebuilding or reading its device list.
static LIST: Mutex<()> = Mutex::new(());

/// Opens interface 0 of the device with USB ID `id`, returning `None` if libusb0.dll does not list
/// it. Because libusb0.dll does not expose device instance IDs, `id` must be unique among devices
/// using libusb-win32.
pub fn open(id: UsbId) -> io::Result<Option<Box<dyn BulkDevice>>> {
    let _list = LIST.lock().unwrap_or_else(PoisonError::into_inner);
    let api = api()?;
    let mut found = Vec::new();
    // SAFETY: libusb0.dll keeps the device list valid until the next `usb_find_devices` call, which
    // holding `LIST` prevents.
    unsafe {
        (api.find_busses)();
        (api.find_devices)();
        let mut bus = (api.get_busses)();
        while !bus.is_null() {
            let mut device = bus.read_unaligned().devices;
            while !device.is_null() {
                let descriptor = device.read_unaligned().descriptor;
                if UsbId::new(descriptor.vendor, descriptor.product) == id {
                    found.push(device);
                }
                device = device.read_unaligned().next;
            }
            bus = bus.read_unaligned().next;
        }
    }
    let device = match found[..] {
        [] => return Ok(None),
        [device] => device,
        _ => {
            let count = found.len();
            let message = format!("libusb0.dll lists {count} devices with USB ID {id}");
            return Err(io::Error::other(message));
        }
    };
    // SAFETY: `device` is in libusb0.dll's current list, which stays valid while `LIST` is held.
    let ((configuration, input), handle) = unsafe {
        let input = bulk_input(device)
            .ok_or_else(|| io::Error::other("the bootloader has no bulk IN endpoint"))?;
        (input, (api.open)(device))
    };
    if handle.is_null() {
        return Err(error(api, "usb_open", -1));
    }
    let endpoints = Endpoints {
        api,
        handle,
        input: input.address.into(),
        max_packet_size: input.max_packet_size.into(),
    };
    // The driver selects configuration 1 on startup. If it is already set, this returns without
    // sending a USB request; otherwise it sends SET_CONFIGURATION.
    // SAFETY: the handle is open.
    let result = unsafe { (api.set_configuration)(handle, configuration.into()) };
    check(api, "usb_set_configuration", result)?;
    // SAFETY: the handle is open.
    let result = unsafe { (api.claim_interface)(handle, 0) };
    check(api, "usb_claim_interface", result)?;
    Ok(Some(Box::new(endpoints)))
}

/// Returns the configuration value and the first bulk IN endpoint of interface 0.
///
/// # Safety
///
/// `device` must point to a device in libusb0.dll's current list.
unsafe fn bulk_input(device: *const Device) -> Option<(u8, EndpointDescriptor)> {
    const BULK: u8 = 2;
    // SAFETY: libusb0.dll populates these pointers and counts from the device's descriptors.
    unsafe {
        let config = device.read_unaligned().config;
        if config.is_null() {
            return None;
        }
        let config = config.read_unaligned();
        if config.num_interfaces == 0 || config.interface.is_null() {
            return None;
        }
        let interface = config.interface.read_unaligned();
        if interface.num_altsetting < 1 || interface.altsetting.is_null() {
            return None;
        }
        let setting = interface.altsetting.read_unaligned();
        if setting.endpoint.is_null() {
            return None;
        }
        let input = (0..usize::from(setting.num_endpoints))
            .map(|index| setting.endpoint.add(index).read_unaligned())
            .find(|endpoint| endpoint.address & 0x80 != 0 && endpoint.attributes & 3 == BULK)?;
        Some((config.configuration_value, input))
    }
}

fn error(api: &Api, function: &str, result: c_int) -> io::Error {
    // SAFETY: libusb0.dll returns a null-terminated string in a static buffer.
    let message = unsafe {
        let message = (api.strerror)();
        if message.is_null() {
            String::new()
        } else {
            CStr::from_ptr(message)
                .to_string_lossy()
                .trim_end()
                .to_owned()
        }
    };
    io::Error::other(format!("{function} failed ({result}): {message}"))
}

/// Maps negative libusb0.dll results to `io::Error`. For transfers, callers must also check the
/// returned length: libusb0.dll returns 0 when Windows rejects a transfer immediately.
fn check(api: &Api, function: &str, result: c_int) -> io::Result<usize> {
    match result {
        result if result == -ETRANSFER_TIMEDOUT => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "timed out waiting for a reply",
        )),
        result if result < 0 => Err(error(api, function, result)),
        result => Ok(result as usize),
    }
}

/// Converts a timeout to milliseconds. libusb0.dll treats 0 as an infinite timeout.
fn millis(timeout: Duration) -> c_int {
    c_int::try_from(timeout.as_millis())
        .unwrap_or(c_int::MAX)
        .max(1)
}

struct Endpoints {
    api: &'static Api,
    handle: Handle,
    input: c_int,
    max_packet_size: usize,
}

impl BulkDevice for Endpoints {
    fn write(&mut self, packet: &[u8], timeout: Duration) -> io::Result<()> {
        let mut packet = packet.to_vec();
        let len = c_int::try_from(packet.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
        // SAFETY: the handle is open, and `packet` holds `len` bytes.
        let result = unsafe {
            (self.api.bulk_write)(
                self.handle,
                OUT_ENDPOINT,
                packet.as_mut_ptr().cast(),
                len,
                millis(timeout),
            )
        };
        if check(self.api, "usb_bulk_write", result)? != packet.len() {
            return Err(error(self.api, "usb_bulk_write", result));
        }
        Ok(())
    }

    fn read(&mut self, timeout: Duration) -> io::Result<Vec<u8>> {
        let mut buffer = vec![0u8; self.max_packet_size];
        // SAFETY: the handle is open, and `buffer` holds `max_packet_size` bytes.
        let result = unsafe {
            (self.api.bulk_read)(
                self.handle,
                self.input,
                buffer.as_mut_ptr().cast(),
                self.max_packet_size as c_int,
                millis(timeout),
            )
        };
        let len = check(self.api, "usb_bulk_read", result)?;
        if len == 0 {
            return Err(error(self.api, "usb_bulk_read", result));
        }
        buffer.truncate(len);
        Ok(buffer)
    }
}

impl Drop for Endpoints {
    fn drop(&mut self) {
        // SAFETY: the handle is open and will not be used again.
        unsafe {
            (self.api.release_interface)(self.handle, 0);
            (self.api.close)(self.handle);
        }
    }
}
