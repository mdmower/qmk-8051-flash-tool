// SPDX-License-Identifier: GPL-3.0-or-later

//! Pre-flight check for whether Windows can open the WCH bootloader.
//!
//! On a first install, the WCH bootloader does not appear until the stock firmware has been
//! replaced, so we verify the driver setup before starting.

use std::ffi::OsString;
use std::fs;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr;

use flash_core::DriverProblem;
use flash_core::protocol::wch;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    INF_STYLE_WIN4, INFCONTEXT, SetupCloseInfFile, SetupFindFirstLineW, SetupFindNextLine,
    SetupGetFieldCount, SetupGetStringFieldW, SetupOpenInfFileW,
};
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::System::SystemInformation::{
    GetSystemWindowsDirectoryW, IMAGE_FILE_MACHINE, IMAGE_FILE_MACHINE_ARM64,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, IsWow64Process2};

/// `[Version]` Provider string written by Zadig (libwdi) for libusb-win32.
const PROVIDER: &str = "libusb-win32";

/// Returns the reason Windows cannot open the WCH bootloader, or `None` if no problem is found.
pub fn check() -> Option<DriverProblem> {
    if is_emulated() {
        return Some(DriverProblem::Emulated);
    }
    (!is_installed()).then_some(DriverProblem::NotInstalled)
}

/// Returns whether this process is an x64 build running on ARM64 Windows.
fn is_emulated() -> bool {
    if !cfg!(target_arch = "x86_64") {
        return false;
    }
    let (mut process, mut native): (IMAGE_FILE_MACHINE, IMAGE_FILE_MACHINE) = (0, 0);
    // SAFETY: Both output pointers are valid for writes; the process handle is a pseudo-handle and
    // does not need to be closed.
    let result = unsafe { IsWow64Process2(GetCurrentProcess(), &mut process, &mut native) };
    result != 0 && native == IMAGE_FILE_MACHINE_ARM64
}

/// Checks whether any published `oem<N>.inf` package installs libusb-win32 for the WCH bootloader.
///
/// Windows registers third-party driver packages as `oem<N>.inf` files in the system INF directory;
/// Zadig publishes one even when the device is not plugged in. Returns `true` if the directory is
/// unreadable, leaving `Host::open_bulk` to report the real driver state later.
fn is_installed() -> bool {
    let Some(folder) = inf_folder() else {
        return true;
    };
    let Ok(entries) = fs::read_dir(folder) else {
        return true;
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| is_published_inf(path))
        .any(|path| installs_libusb_win32(&path))
}

fn inf_folder() -> Option<PathBuf> {
    let mut buffer = [0u16; 260];
    // SAFETY: `buffer` is valid for writes up to the passed length.
    let len = unsafe { GetSystemWindowsDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) };
    let len = usize::try_from(len)
        .ok()
        .filter(|&len| len > 0 && len < buffer.len())?;
    Some(PathBuf::from(OsString::from_wide(&buffer[..len])).join("INF"))
}

fn is_published_inf(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let name = name.to_ascii_lowercase();
    name.starts_with("oem") && name.ends_with(".inf")
}

/// Returns whether the INF at `path` specifies libusb-win32 as its provider and lists the WCH
/// bootloader's hardware ID in one of its models sections.
fn installs_libusb_win32(path: &Path) -> bool {
    let Some(inf) = Inf::open(path) else {
        return false;
    };
    let provider = inf.first_line("Version", Some("Provider"));
    if !provider.is_some_and(|line| inf.field(&line, 1).eq_ignore_ascii_case(PROVIDER)) {
        return false;
    }
    let id = wch::BOOTLOADER_ID;
    let hardware_id = format!("USB\\VID_{:04X}&PID_{:04X}", id.vendor, id.product);
    // Each `[Manufacturer]` entry gives a models section name followed by target decorations. For
    // example, `Devices, NT, NTAMD64, NTARM64` expands to `Devices`, `Devices.NT`,
    // `Devices.NTAMD64`, and `Devices.NTARM64`.
    inf.lines("Manufacturer").iter().any(|line| {
        let models = inf.field(line, 1);
        let decorations = (2..=inf.field_count(line)).map(|index| inf.field(line, index));
        let sections = [models.clone()]
            .into_iter()
            .chain(decorations.map(|decoration| format!("{models}.{decoration}")));
        sections.into_iter().any(|section| {
            // Model lines have the form `description = install section, hardware ID, compatible
            // IDs`.
            inf.lines(&section).iter().any(|model| {
                (2..=inf.field_count(model))
                    .any(|index| inf.field(model, index).eq_ignore_ascii_case(&hardware_id))
            })
        })
    })
}

/// Wrapper around a SetupAPI INF handle. Using SetupAPI handles both ANSI and UTF-16 encodings and
/// expands `%strkey%` tokens from `[Strings]`.
struct Inf(*mut std::ffi::c_void);

impl Inf {
    fn open(path: &Path) -> Option<Self> {
        let path = wide(path.as_os_str());
        // SAFETY: The path is null-terminated; SetupAPI allows null for the class name and error
        // line.
        let handle = unsafe {
            SetupOpenInfFileW(path.as_ptr(), ptr::null(), INF_STYLE_WIN4, ptr::null_mut())
        };
        (handle != INVALID_HANDLE_VALUE).then_some(Self(handle))
    }

    /// Returns the first line in `section`, or the first matching `key` if specified.
    fn first_line(&self, section: &str, key: Option<&str>) -> Option<INFCONTEXT> {
        let section = wide(section.as_ref());
        let key = key.map(|key| wide(key.as_ref()));
        let mut line = INFCONTEXT::default();
        // SAFETY: The INF handle is open, all passed strings are null-terminated, and `line` is
        // valid for writes.
        let found = unsafe {
            SetupFindFirstLineW(
                self.0,
                section.as_ptr(),
                key.as_ref().map_or(ptr::null(), |key| key.as_ptr()),
                &mut line,
            )
        };
        (found != 0).then_some(line)
    }

    /// Returns all lines in `section`, or an empty list if the section does not exist.
    fn lines(&self, section: &str) -> Vec<INFCONTEXT> {
        let mut lines = Vec::new();
        let mut next = self.first_line(section, None);
        while let Some(line) = next {
            lines.push(line);
            let mut following = INFCONTEXT::default();
            // SAFETY: `line` belongs to this open INF handle, and `following` is valid for writes.
            let found = unsafe { SetupFindNextLine(&line, &mut following) };
            next = (found != 0).then_some(following);
        }
        lines
    }

    fn field_count(&self, line: &INFCONTEXT) -> u32 {
        // SAFETY: `line` belongs to this open INF handle.
        unsafe { SetupGetFieldCount(line) }
    }

    /// Returns field `index` of `line`, where 1 is the first value after `=`, or an empty string on
    /// failure.
    fn field(&self, line: &INFCONTEXT, index: u32) -> String {
        let mut len = 0;
        // SAFETY: `line` belongs to this open INF handle; passing a null buffer queries the
        // required length without writing.
        let found = unsafe { SetupGetStringFieldW(line, index, ptr::null_mut(), 0, &mut len) };
        if found == 0 || len == 0 {
            return String::new();
        }
        let mut buffer = vec![0u16; len as usize];
        // SAFETY: `buffer` has space for `len` UTF-16 code units.
        let found =
            unsafe { SetupGetStringFieldW(line, index, buffer.as_mut_ptr(), len, ptr::null_mut()) };
        if found == 0 {
            return String::new();
        }
        let end = buffer
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(buffer.len());
        String::from_utf16_lossy(&buffer[..end])
    }
}

impl Drop for Inf {
    fn drop(&mut self) {
        // SAFETY: The handle is open and will not be used again.
        unsafe { SetupCloseInfFile(self.0) };
    }
}

fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Mirrors the INF structure Zadig generates for libusb-win32.
    const LIBUSB_WIN32: &str = r#"
[Strings]
DeviceName = "WCH ISP Bootloader"
VendorName = "Insert Manufacturer Name"
DeviceID   = "VID_4348&PID_55E0"

[Version]
Signature   = "$Windows NT$"
Class       = "libusb-win32 devices"
ClassGuid   = {EB781AAF-9C70-4523-A5DF-642A87ECA567}
Provider    = "libusb-win32"
DriverVer   = 01/01/2024, 1.4.0.0

[Manufacturer]
%VendorName% = Devices, NT, NTAMD64, NTARM64

[Devices.NTAMD64]
%DeviceName% = LIBUSB_WIN32_DEV.NTAMD64, USB\%DeviceID%
"#;

    fn installs(contents: &str) -> bool {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("oem1.inf");
        fs::write(&path, contents).unwrap();
        installs_libusb_win32(&path)
    }

    #[test]
    fn finds_the_bootloader_in_a_libusb_win32_inf() {
        assert!(installs(LIBUSB_WIN32));
    }

    #[test]
    fn ignores_other_drivers_and_devices() {
        let winusb =
            LIBUSB_WIN32.replace(r#"Provider    = "libusb-win32""#, r#"Provider = "libwdi""#);
        assert!(!installs(&winusb));
        let other = LIBUSB_WIN32.replace("PID_55E0", "PID_55E1");
        assert!(!installs(&other));
    }

    #[test]
    fn recognizes_published_inf_names() {
        assert!(is_published_inf(Path::new(r"C:\Windows\INF\oem12.inf")));
        assert!(is_published_inf(Path::new(r"C:\Windows\INF\OEM3.INF")));
        assert!(!is_published_inf(Path::new(r"C:\Windows\INF\usb.inf")));
        assert!(!is_published_inf(Path::new(r"C:\Windows\INF\oem12.PNF")));
    }
}
