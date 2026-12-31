// SPDX-License-Identifier: GPL-3.0-or-later

use std::fmt;
use std::io;

use crate::connected::{Connected, Running};
use crate::host::{UsbDevice, UsbId};
use crate::keyboard::Mcu;

const UDEV_HELP: &str = "Install the udev rules with the install-udev-rules command.";
const UDEV_ACCESS_HELP: &str = "Unplug the keyboard and plug it back in so the udev rules apply to \
    it. If that doesn't help, install the rules again with the install-udev-rules command.";
const DRIVER_HELP: &str = "Install the libusb-win32 driver with Zadig: \
    https://github.com/mdmower/qmk-8051/blob/mcs51/docs/wch_isp_bootloader.md";
const RUNTIME_HELP: &str = "libusb0.dll needs the Microsoft Visual C++ Redistributable. \
    Install the version for your PC (x64 or ARM64): \
    https://learn.microsoft.com/cpp/windows/latest-supported-vc-redist";
const ARM64_HELP: &str =
    "Download the ARM64 version: https://github.com/mdmower/qmk-8051-flash-tool/releases";

#[derive(Debug)]
pub enum Cause {
    NoKeyboard,
    /// Linux only: some of the app's udev rules are missing, either because they were never
    /// installed or because the installed rules are outdated.
    MissingUdevRules,
    Driver(DriverProblem),
    NotFound(Vec<UsbId>),
    SeveralFound(Vec<UsbDevice>),
    DidNotAppear(UsbId),
    /// The keyboard restarted with a USB ID that does not match the firmware.
    OtherId {
        expected: UsbId,
        found: UsbId,
    },
    NotReplugged,
    /// The keyboard kept entering the bootloader instead of starting the firmware after the checker
    /// ran.
    BootloaderReturned,
    OtherKeyboard,
    /// A keyboard appeared on a different USB port than the one being flashed.
    OtherPort,
    InBootloader,
    /// The CH555 keyboard's QMK firmware is too old to answer read requests.
    OldFirmware,
    WrongFirmware,
    ReadsDiffer,
    NoQmkSettings,
    UnexpectedReply(String),
    Mismatch {
        address: usize,
    },
    /// CH555 data flash contents do not match what was written.
    DataFlashMismatch {
        address: usize,
    },
    Usb(io::Error),
}

impl Cause {
    pub(crate) fn with(self, keyboard: KeyboardState) -> Error {
        Error {
            cause: self,
            keyboard,
        }
    }

    /// Returns advice on how to resolve this error.
    pub fn help(&self) -> Option<&'static str> {
        match self {
            Self::NoKeyboard => Some("If the keyboard has a wireless mode switch, set it to OFF."),
            Self::InBootloader => Some("Unplug the keyboard, plug it back in, and try again."),
            Self::BootloaderReturned => Some("Release all keys on the keyboard."),
            Self::OtherId { .. } => Some("Check the firmware's USB ID."),
            Self::MissingUdevRules => Some(UDEV_HELP),
            Self::Driver(DriverProblem::NotInstalled) => Some(DRIVER_HELP),
            Self::Driver(DriverProblem::Emulated) => Some(ARM64_HELP),
            Self::Usb(error)
                if cfg!(target_os = "linux") && error.kind() == io::ErrorKind::PermissionDenied =>
            {
                Some(UDEV_ACCESS_HELP)
            }
            Self::Usb(error)
                if error
                    .get_ref()
                    .is_some_and(|inner| inner.is::<MissingDll>()) =>
            {
                Some(RUNTIME_HELP)
            }
            Self::Usb(error) if cfg!(windows) && error.kind() == io::ErrorKind::Unsupported => {
                Some(DRIVER_HELP)
            }
            _ => None,
        }
    }
}

impl From<io::Error> for Cause {
    fn from(error: io::Error) -> Self {
        Self::Usb(error)
    }
}

impl fmt::Display for Cause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoKeyboard => write!(f, "No supported keyboard found"),
            Self::MissingUdevRules => write!(f, "The udev rules are missing or out of date"),
            Self::Driver(DriverProblem::NotInstalled) => write!(
                f,
                "The libusb-win32 driver for the WCH bootloader is not installed"
            ),
            Self::Driver(DriverProblem::Emulated) => write!(
                f,
                "The x64 version of QMK-8051 Flash Tool can't flash this keyboard on an ARM64 PC"
            ),
            Self::NotFound(ids) => {
                let ids: Vec<_> = ids.iter().map(UsbId::to_string).collect();
                write!(f, "No keyboard found ({})", ids.join(", "))
            }
            Self::SeveralFound(devices) => {
                let devices: Vec<_> = devices
                    .iter()
                    .map(|device| format!("{} at {}", device.id, device.port))
                    .collect();
                write!(
                    f,
                    "Multiple keyboards found ({}). Unplug all but the one you want to use.",
                    devices.join(", ")
                )
            }
            Self::DidNotAppear(id) => write!(f, "{id} did not appear"),
            Self::OtherId { expected, found } => {
                write!(f, "{expected} did not appear, but {found} did")
            }
            Self::NotReplugged => write!(f, "The keyboard was not unplugged and plugged back in"),
            Self::BootloaderReturned => write!(
                f,
                "The keyboard kept starting the bootloader instead of the firmware"
            ),
            Self::OtherKeyboard => write!(f, "A different keyboard was plugged in"),
            Self::OtherPort => write!(f, "The keyboard was plugged into a different USB port"),
            Self::InBootloader => write!(f, "The keyboard is already in bootloader mode"),
            Self::OldFirmware => write!(
                f,
                "The firmware on this keyboard is too old for the app to read"
            ),
            Self::WrongFirmware => write!(f, "This firmware is for a different keyboard"),
            Self::ReadsDiffer => write!(f, "Reading the flash twice returned different data"),
            Self::NoQmkSettings => write!(
                f,
                "The keyboard is running stock firmware, so it has no QMK settings to keep"
            ),
            Self::UnexpectedReply(reply) => write!(f, "Unexpected reply: {reply}"),
            Self::Mismatch { address } => {
                write!(f, "The flash does not match the image at 0x{address:04X}")
            }
            Self::DataFlashMismatch { address } => write!(
                f,
                "The lighting and keyboard settings in data flash do not match what was written \
                 at 0x{address:04X}"
            ),
            Self::Usb(error) => write!(f, "USB error: {error}"),
        }
    }
}

/// Windows only: why the app cannot open the WCH bootloader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriverProblem {
    /// No libusb-win32 driver package found for the WCH bootloader's USB ID.
    NotInstalled,
    /// Running an x64 build on ARM64 Windows, where libusb-win32 installs only an ARM64 libusb0.dll
    /// that an x64 process cannot load.
    Emulated,
}

impl DriverProblem {
    /// Returns whether this problem prevents flashing `keyboard`.
    ///
    /// Only CH555 keyboards use the WCH bootloader. `NotInstalled` does not block a keyboard that
    /// is already in the WCH bootloader: opening the device depends on whatever driver Windows
    /// bound to it, and `Host::open_bulk` reports a missing or wrong driver.
    pub fn blocks(self, keyboard: &Connected) -> bool {
        keyboard.mcu == Mcu::Ch555
            && match self {
                Self::NotInstalled => keyboard.running != Running::WchBootloader,
                Self::Emulated => true,
            }
    }
}

/// Error inside the `io::Error` returned by `Host::open_bulk` when a driver DLL or one of its
/// dependencies is missing on Windows.
#[derive(Debug)]
pub struct MissingDll(pub String);

impl fmt::Display for MissingDll {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for MissingDll {}

/// Keyboard state after a failed operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyboardState {
    /// Nothing was written. After a replug, the keyboard starts as it did before.
    Unchanged,
    /// Nothing was written, but the keyboard was already in bootloader mode when the flash began.
    /// If a prior failed flash left it there, replugging will keep it in the bootloader.
    AlreadyInBootloader,
    /// Flash does not contain a complete firmware image. The keyboard stays in the bootloader (or
    /// enters it after a replug) until a flash completes.
    NeedsFlash,
    /// The first page of a CH555 keyboard is being written. Unplugging now can leave the keyboard
    /// unable to boot either the firmware or the bootloader, so the flash must be retried without
    /// replugging.
    FirstPageIncomplete,
    /// The firmware is complete, but the keyboard did not start it before the timeout. A replug
    /// will start it.
    Written,
    /// The image was written, but whether the keyboard accepted it is unknown (either the keyboard
    /// verifies it on restart, or the enable request failed). If it was accepted, replugging will
    /// start the firmware; otherwise, the keyboard will stay in the bootloader until another flash
    /// succeeds.
    Unconfirmed,
    /// The firmware started, but CH555 data flash could not be verified against what was written.
    Started,
}

#[derive(Debug)]
pub struct Error {
    pub cause: Cause,
    pub keyboard: KeyboardState,
}

impl Error {
    /// Returns recovery steps after a failed flash. `retry` completes the sentence "To try again,
    /// ...".
    pub fn help(&self, retry: &str) -> Vec<String> {
        let state = match self.keyboard {
            KeyboardState::Unchanged => "Nothing was written. If the keyboard isn't working, \
                unplug it and plug it back in."
                .to_owned(),
            KeyboardState::AlreadyInBootloader => format!(
                "Nothing was written. If the keyboard stays in bootloader mode after you unplug it \
                 and plug it back in, it needs to be flashed. To try again, {retry}"
            ),
            KeyboardState::NeedsFlash => {
                format!("The keyboard won't work until it's flashed. To try again, {retry}")
            }
            KeyboardState::FirstPageIncomplete => format!(
                "Don't unplug the keyboard, or it might not start again. To try again, {retry}"
            ),
            KeyboardState::Written => "The firmware was written, but the keyboard didn't restart. \
                Unplug it and plug it back in."
                .to_owned(),
            KeyboardState::Unconfirmed => format!(
                "The firmware was written, but the keyboard may not have accepted it. Unplug it \
                 and plug it back in. If it still doesn't work, {retry}"
            ),
            KeyboardState::Started => format!(
                "The new firmware is running, but its lighting and keyboard settings may not be \
                 the ones you chose. To write them again, {retry}"
            ),
        };
        let cause = self.cause.help().map(str::to_owned);
        cause.into_iter().chain([state]).collect()
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.cause.fmt(f)
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.cause {
            Cause::Usb(error) => Some(error),
            _ => None,
        }
    }
}
