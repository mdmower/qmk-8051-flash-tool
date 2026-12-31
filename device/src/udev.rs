// SPDX-License-Identifier: GPL-3.0-or-later

//! Udev rules that give the logged-in user access to keyboards and their bootloaders.
//!
//! The files use the same names and rules as `util/udev/` in `qmk-8051`, so installing from
//! either overwrites the same files.

use std::collections::HashSet;
use std::env;
use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;
use std::process::{Command, Stdio};

pub struct RulesFile {
    pub name: &'static str,
    pub contents: &'static str,
}

pub const FILES: [RulesFile; 3] = [
    RulesFile {
        name: "70-redragon.rules",
        contents: include_str!("../udev/70-redragon.rules"),
    },
    RulesFile {
        name: "70-wch-isp.rules",
        contents: include_str!("../udev/70-wch-isp.rules"),
    },
    RulesFile {
        name: "70-sinowealth-isp.rules",
        contents: include_str!("../udev/70-sinowealth-isp.rules"),
    },
];

const INSTALL_FOLDER: &str = "/etc/udev/rules.d";

/// Folders udev reads rules files from, highest priority first. When multiple folders contain a
/// file with the same name, udev only reads the one in the earliest folder (udev(7)). `/lib` is for
/// systems without a merged `/usr`.
const RULES_FOLDERS: [&str; 5] = [
    "/etc/udev/rules.d",
    "/run/udev/rules.d",
    "/usr/local/lib/udev/rules.d",
    "/usr/lib/udev/rules.d",
    "/lib/udev/rules.d",
];

/// Subcommand name used by the app and CLI to install udev rules.
pub const COMMAND: &str = "install-udev-rules";

/// `pkexec` exit status when the user dismisses the password dialog.
const DISMISSED: i32 = 126;

/// Returns the rules in `FILES` not found in any rules file udev reads. Rules match if they differ
/// only in whitespace, so they can come from any file name or an older version.
pub fn missing() -> Vec<&'static str> {
    missing_from(&RULES_FOLDERS.map(Path::new))
}

fn missing_from(folders: &[&Path]) -> Vec<&'static str> {
    let mut names = HashSet::new();
    let mut read = HashSet::new();
    for folder in folders {
        let Ok(entries) = fs::read_dir(folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if !name.to_string_lossy().ends_with(".rules") || !names.insert(name) {
                continue;
            }
            // A symlink to /dev/null in an earlier folder masks a same-named file in a later one
            // and reads as empty. Decode UTF-8 lossily so invalid bytes on one line do not hide
            // valid rules on other lines.
            let contents = fs::read(entry.path()).unwrap_or_default();
            let contents = String::from_utf8_lossy(&contents);
            read.extend(rules(&contents).map(normalize));
        }
    }
    FILES
        .iter()
        .flat_map(|file| rules(file.contents))
        .filter(|rule| !read.contains(&normalize(rule)))
        .collect()
}

/// Returns the lines udev treats as rules (everything except blank lines and comments).
fn rules(contents: &str) -> impl Iterator<Item = &str> {
    contents
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
}

fn normalize(rule: &str) -> String {
    rule.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[derive(Debug, PartialEq, Eq)]
pub enum InstallError {
    /// The user dismissed the password dialog.
    Canceled,
    /// `pkexec` is missing, authorization failed, or the `install-udev-rules` subcommand failed.
    /// Holds the first non-empty line of stderr, or a fallback message if stderr is empty. Only the
    /// first line is kept because `pkexec` appends "This incident has been reported." after its
    /// error.
    Failed(String),
}

/// Installs the udev rules by running this program's `install-udev-rules` subcommand as root via
/// `pkexec`. The `pkexec` password dialog truncates long command lines to their first and last 38
/// characters, so invoking a subcommand keeps the prompt readable.
pub fn install() -> Result<(), InstallError> {
    let program = env::current_exe().map_err(|error| InstallError::Failed(no_path(&error)))?;
    install_with(Path::new("pkexec"), &program)
}

fn install_with(pkexec: &Path, program: &Path) -> Result<(), InstallError> {
    let output = Command::new(pkexec)
        .arg(program)
        .arg(COMMAND)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => InstallError::Failed("pkexec is not installed".to_owned()),
            _ => InstallError::Failed(format!("pkexec: {error}")),
        })?;
    match output.status.code() {
        Some(0) => Ok(()),
        Some(DISMISSED) => Err(InstallError::Canceled),
        _ => {
            let errors = String::from_utf8_lossy(&output.stderr);
            let first = errors.lines().find(|line| !line.trim().is_empty());
            let message = first.map_or_else(
                || format!("pkexec failed ({})", output.status),
                |line| line.trim().to_owned(),
            );
            Err(InstallError::Failed(message))
        }
    }
}

/// Runs the `install-udev-rules` subcommand for the app or CLI. When running as root, installs the
/// rules directly. Otherwise, if any rules are missing, prints the files to be installed and
/// re-runs the subcommand via `sudo` to prompt for a password in the terminal. On failure, returns
/// the message to print after "Error: ".
pub fn run_subcommand() -> Result<(), String> {
    // SAFETY: geteuid has no preconditions and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        install_in(Path::new(INSTALL_FOLDER), Path::new("udevadm"))?;
        println!("udev rules installed.");
        return Ok(());
    }
    if missing().is_empty() {
        println!("udev rules are already installed.");
        return Ok(());
    }
    let program = env::current_exe().map_err(|error| no_path(&error))?;
    let names: Vec<_> = FILES.iter().map(|file| file.name).collect();
    let (last, others) = names.split_last().expect("FILES isn't empty");
    let names = format!("{}, and {last}", others.join(", "));
    println!("Installing {names} in {INSTALL_FOLDER}. sudo will ask for your password.");
    run_sudo(Path::new("sudo"), &program)
}

const NOT_INSTALLED: &str = "The udev rules weren't installed";
const NO_SUDO: &str = "sudo is not installed. Run this command as root.";

fn run_sudo(sudo: &Path, program: &Path) -> Result<(), String> {
    match Command::new(sudo).arg(program).arg(COMMAND).status() {
        Ok(status) if status.success() => Ok(()),
        Ok(_) => Err(NOT_INSTALLED.to_owned()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Err(NO_SUDO.to_owned()),
        Err(error) => Err(format!("sudo: {error}")),
    }
}

fn no_path(error: &io::Error) -> String {
    format!("Couldn't find this program's path: {error}")
}

/// Writes the udev rules files to `folder` and runs `udevadm` to apply them to connected devices.
/// Each file is written with a `.new` suffix and renamed into place so udev never reads a partial
/// file. File permissions are explicitly set to 0644 regardless of root's umask so the app can read
/// and verify them as a normal user.
fn install_in(folder: &Path, udevadm: &Path) -> Result<(), String> {
    let path_error = |path: &Path, error: io::Error| format!("{}: {error}", path.display());
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(folder)
        .map_err(|error| path_error(folder, error))?;
    for file in &FILES {
        let path = folder.join(file.name);
        let new = folder.join(format!("{}.new", file.name));
        fs::write(&new, file.contents)
            .and_then(|()| fs::set_permissions(&new, fs::Permissions::from_mode(0o644)))
            .and_then(|()| fs::rename(&new, &path))
            .map_err(|error| path_error(&path, error))?;
    }
    for args in [&["control", "--reload"][..], &["trigger"]] {
        let status = Command::new(udevadm)
            .args(args)
            .status()
            .map_err(|error| format!("udevadm: {error}"))?;
        if !status.success() {
            return Err(format!("udevadm {} failed ({status})", args.join(" ")));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::PathBuf;
    use std::sync::{Mutex, MutexGuard, PoisonError};

    use flash_core::protocol::{evision, sinowealth, wch};
    use flash_core::{KEYBOARDS, UsbId};

    use super::*;

    /// Creates `count` rules folders in a temporary folder, highest priority first.
    fn folders(count: usize) -> (tempfile::TempDir, Vec<PathBuf>) {
        let root = tempfile::tempdir().unwrap();
        let folders: Vec<_> = (0..count)
            .map(|index| root.path().join(index.to_string()))
            .collect();
        for folder in &folders {
            fs::create_dir(folder).unwrap();
        }
        (root, folders)
    }

    fn missing_in(folders: &[PathBuf]) -> Vec<&'static str> {
        let folders: Vec<_> = folders.iter().map(PathBuf::as_path).collect();
        missing_from(&folders)
    }

    fn write_all(folder: &Path) {
        for file in &FILES {
            fs::write(folder.join(file.name), file.contents).unwrap();
        }
    }

    fn all_rules() -> Vec<&'static str> {
        FILES.iter().flat_map(|file| rules(file.contents)).collect()
    }

    #[test]
    fn finds_rules_in_any_folder() {
        let (_root, folders) = folders(3);
        assert_eq!(missing_in(&folders), all_rules());
        write_all(&folders[2]);
        assert!(missing_in(&folders).is_empty());
    }

    #[test]
    fn reports_rules_missing_from_an_older_file() {
        let (_root, folders) = folders(1);
        write_all(&folders[0]);
        let redragon = folders[0].join(FILES[0].name);
        let contents = FILES[0]
            .contents
            .replace("0003:5244:0589", "0003:5244:9999");
        fs::write(&redragon, contents).unwrap();
        let missing = missing_in(&folders);
        assert_eq!(missing.len(), 1);
        assert!(missing[0].contains("0003:5244:0589"));
    }

    #[test]
    fn accepts_other_names_and_whitespace() {
        let (_root, folders) = folders(1);
        let contents: Vec<_> = all_rules()
            .iter()
            .map(|rule| format!("  {}", rule.replace(", ", ",   ")))
            .collect();
        fs::write(folders[0].join("99-local.rules"), contents.join("\n")).unwrap();
        assert!(missing_in(&folders).is_empty());
    }

    #[test]
    fn reads_files_with_invalid_utf8() {
        let (_root, folders) = folders(1);
        let mut contents = b"# \xFF\n".to_vec();
        contents.extend(all_rules().join("\n").bytes());
        fs::write(folders[0].join("99-local.rules"), contents).unwrap();
        assert!(missing_in(&folders).is_empty());
    }

    #[test]
    fn ignores_files_without_the_rules_extension() {
        let (_root, folders) = folders(1);
        for file in &FILES {
            fs::write(folders[0].join(format!("{}.new", file.name)), file.contents).unwrap();
        }
        assert_eq!(missing_in(&folders), all_rules());
    }

    #[test]
    fn earlier_folders_replace_files_of_the_same_name() {
        let (_root, folders) = folders(2);
        write_all(&folders[1]);
        symlink("/dev/null", folders[0].join(FILES[1].name)).unwrap();
        assert_eq!(
            missing_in(&folders),
            rules(FILES[1].contents).collect::<Vec<_>>()
        );
    }

    /// Serializes tests that write and execute temporary scripts. A child process forked by a
    /// concurrent test can inherit the open write descriptor until it calls `exec`, causing the
    /// script to fail with `ETXTBSY` ("Text file busy").
    static SCRIPTS: Mutex<()> = Mutex::new(());

    fn lock_scripts() -> MutexGuard<'static, ()> {
        SCRIPTS.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Writes an executable shell script named `name` to `folder`.
    fn script(folder: &Path, name: &str, body: &str) -> PathBuf {
        let path = folder.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// Creates a script named `name` in `bin` that appends its arguments to `bin/calls` and exits
    /// with `status`.
    fn logging_script(bin: &Path, name: &str, status: i32) -> PathBuf {
        let log = r#"echo "$@" >> "$(dirname "$0")/calls""#;
        script(bin, name, &format!("{log}\nexit {status}"))
    }

    fn calls(bin: &Path) -> String {
        fs::read_to_string(bin.join("calls")).unwrap_or_default()
    }

    const PROGRAM: &str = "/opt/qmk-8051-flash-tool";

    #[test]
    fn installs_the_files() {
        let _scripts = lock_scripts();
        let (_root, folders) = folders(2);
        let udevadm = logging_script(&folders[0], "udevadm", 0);
        let installed = folders[1].join("rules.d");
        assert_eq!(install_in(&installed, &udevadm), Ok(()));
        let mut names: Vec<_> = fs::read_dir(&installed)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "70-redragon.rules",
                "70-sinowealth-isp.rules",
                "70-wch-isp.rules"
            ]
        );
        for file in &FILES {
            let path = installed.join(file.name);
            assert_eq!(fs::read_to_string(&path).unwrap(), file.contents);
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o644);
        }
        assert_eq!(calls(&folders[0]), "control --reload\ntrigger\n");
    }

    #[test]
    fn stops_when_udevadm_fails() {
        let _scripts = lock_scripts();
        let (_root, folders) = folders(2);
        let udevadm = logging_script(&folders[0], "udevadm", 1);
        let error = install_in(&folders[1], &udevadm).unwrap_err();
        assert!(
            error.starts_with("udevadm control --reload failed"),
            "{error}"
        );
        assert_eq!(calls(&folders[0]), "control --reload\n");
    }

    #[test]
    fn runs_the_subcommand_through_pkexec() {
        let _scripts = lock_scripts();
        let (_root, folders) = folders(1);
        let pkexec = logging_script(&folders[0], "pkexec", 0);
        assert_eq!(install_with(&pkexec, Path::new(PROGRAM)), Ok(()));
        assert_eq!(
            calls(&folders[0]),
            format!("{PROGRAM} install-udev-rules\n")
        );
    }

    #[test]
    fn reports_pkexec_errors() {
        let _scripts = lock_scripts();
        let (_root, folders) = folders(1);
        let bin = &folders[0];
        let program = Path::new(PROGRAM);
        let dismissed = script(bin, "dismissed", "exit 126");
        assert_eq!(
            install_with(&dismissed, program),
            Err(InstallError::Canceled)
        );
        let refused = script(
            bin,
            "refused",
            "printf 'Not authorized\\n\\nThis incident has been reported.\\n' >&2\nexit 127",
        );
        let failure = InstallError::Failed("Not authorized".to_owned());
        assert_eq!(install_with(&refused, program), Err(failure));
        let failed = script(bin, "failed", "echo 'Error: read-only' >&2\nexit 1");
        let failure = InstallError::Failed("Error: read-only".to_owned());
        assert_eq!(install_with(&failed, program), Err(failure));
        let missing = bin.join("missing");
        let failure = InstallError::Failed("pkexec is not installed".to_owned());
        assert_eq!(install_with(&missing, program), Err(failure));
    }

    #[test]
    fn runs_the_subcommand_through_sudo() {
        let _scripts = lock_scripts();
        let (_root, folders) = folders(1);
        let bin = &folders[0];
        let program = Path::new(PROGRAM);
        let sudo = logging_script(bin, "sudo", 0);
        assert_eq!(run_sudo(&sudo, program), Ok(()));
        assert_eq!(calls(bin), format!("{PROGRAM} install-udev-rules\n"));
        let refused = logging_script(bin, "refused", 1);
        assert_eq!(run_sudo(&refused, program), Err(NOT_INSTALLED.to_owned()));
        let missing = bin.join("missing");
        assert_eq!(run_sudo(&missing, program), Err(NO_SUDO.to_owned()));
    }

    #[test]
    fn rules_cover_every_keyboard_and_bootloader() {
        let rules = all_rules();
        let has_hidraw = |id: UsbId| {
            let devpath = format!("/0003:{:04X}:{:04X}.", id.vendor, id.product);
            rules.iter().any(|rule| rule.contains(&devpath))
        };
        let has_usb = |id: UsbId| {
            let vendor = format!("{{idVendor}}==\"{:04x}\"", id.vendor);
            let product = format!("{{idProduct}}==\"{:04x}\"", id.product);
            rules
                .iter()
                .any(|rule| rule.contains(&vendor) && rule.contains(&product))
        };
        for keyboard in &KEYBOARDS {
            for id in [keyboard.stock_id, keyboard.qmk_id] {
                assert!(has_hidraw(id), "{} ({id})", keyboard.name);
            }
        }
        assert!(has_hidraw(evision::BOOTLOADER_ID));
        assert!(has_usb(wch::BOOTLOADER_ID));
        assert!(has_usb(sinowealth::BOOTLOADER_ID));
    }
}
