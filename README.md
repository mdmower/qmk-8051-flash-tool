# QMK-8051 Flash Tool

A desktop app and command-line tool for backing up keyboards and flashing
[qmk-8051](https://github.com/mdmower/qmk-8051) firmware on Windows and Linux.

![QMK-8051 Flash Tool after updating QMK on a Redragon K580RGB Vata, with its settings preserved](assets/promo.png)

This is an unofficial tool and isn't affiliated with or endorsed by QMK. For the official QMK flasher, see [QMK
Toolbox](https://github.com/qmk/qmk_toolbox).

## Download

Download the zip for your PC from the [releases page](https://github.com/mdmower/qmk-8051-flash-tool/releases): `windows-x64` or `linux-x64` for most PCs, and `windows-arm64` or `linux-arm64` if yours has an ARM processor. Each zip contains the desktop app (`qmk-8051-flash-tool`), the command-line tool (`qmk-8051-flash-cli`), and license files. Unzip it and run the app. There's nothing to install.

### Windows driver for CH555 keyboards

On Windows, if you have a CH555 keyboard (K551, K552, K556, K580, K582, or K589), you'll need two things before flashing:

- The libusb-win32 driver for the WCH bootloader. Install it with [Zadig](https://zadig.akeo.ie) by following the [qmk-8051 WCH ISP bootloader guide](https://github.com/mdmower/qmk-8051/blob/mcs51/docs/wch_isp_bootloader.md#requirements).
- The Microsoft [Visual C++ Redistributable](https://learn.microsoft.com/cpp/windows/latest-supported-vc-redist) v14 for your processor (x64 or ARM64). Zadig doesn't mention it, but the libusb-win32 version it installs (1.4.0.0) needs this runtime ([libusb-win32 issue #81](https://github.com/mcuee/libusb-win32/issues/81)).

## Desktop app

Connect your keyboard and open a `qmk-8051` release zip, a firmware image, or a backup. From there, you can back up your
current firmware, install QMK, update QMK, or restore a firmware backup. The app supports carrying over settings when
updating QMK so long as your keyboard is running `qmk-8051` 0.35.2-mcs51.3 or later.

## Command line

`qmk-8051-flash-cli` supports these commands:

| Command | What it does |
|---|---|
| `list` | Lists connected keyboards and their current firmware |
| `check FILE` | Shows which keyboard a firmware file is for, and lists the keymaps in a release zip |
| `backup FILE` | Saves a copy of the keyboard's flash memory |
| `flash FILE` | Installs, updates, or restores firmware |
| `install-udev-rules` | Installs udev rules for keyboard access (Linux only) |

`FILE` can be a release zip, a firmware image, or a backup. When flashing from a release zip, pass `--keymap` with one
of the keymap names that `check` lists:

Linux:

```
./qmk-8051-flash-cli flash redragon_k580_0.35.2-mcs51.3.zip --keymap via
```

Windows PowerShell:

```
.\qmk-8051-flash-cli.exe flash redragon_k580_0.35.2-mcs51.3.zip --keymap via
```

If the keyboard is running stock firmware, `flash` backs it up to the current directory first (pass `--no-backup` to
skip this). You need that file if you ever want to restore the stock firmware.

By default, `flash` resets your settings to defaults when updating QMK, including your VIA layout and
macros. Pass `--keep-settings` to preserve them; this also saves a backup with those settings to the current directory.
To load settings from an existing backup instead, pass `--settings FILE`. Flashing a backup from a keyboard running QMK
restores the settings stored in it.

Using `--keep-settings`, or running `backup` when QMK is already installed, requires `qmk-8051` 0.35.2-mcs51.3 or later
on the keyboard.

Run `qmk-8051-flash-cli flash --help` to see other options.

## License

Licensed under the GNU General Public License v3.0 or later. See [LICENSE](LICENSE).
