# QMK-8051 Flash Tool

A desktop app and command-line tool for backing up keyboards and flashing
[qmk-8051](https://github.com/mdmower/qmk-8051) firmware on Windows and Linux.

This is an unofficial tool and isn't affiliated with or endorsed by QMK. For the official QMK flasher, see [QMK
Toolbox](https://github.com/qmk/qmk_toolbox).

## Download

Download the zip for your PC from the [releases page](https://github.com/mdmower/qmk-8051-flash-tool/releases): `windows-x64` or `linux-x64` for most PCs, and `windows-arm64` or `linux-arm64` if yours has an ARM processor. Each zip contains the desktop app (`qmk-8051-flash-tool`), the command-line tool (`qmk-8051-flash-cli`), and license files. Unzip it and run the app. There's nothing to install.

### Windows driver for CH555 keyboards

On Windows, if you have a CH555 keyboard (K551, K552, K556, K580, K582, or K589), you'll need two things before flashing:

- The libusb-win32 driver for the WCH bootloader. Install it with [Zadig](https://zadig.akeo.ie) by following the [qmk-8051 WCH ISP bootloader guide](https://github.com/mdmower/qmk-8051/blob/mcs51/docs/wch_isp_bootloader.md#requirements).
- The Microsoft [Visual C++ Redistributable](https://learn.microsoft.com/cpp/windows/latest-supported-vc-redist) v14 for your processor (x64 or ARM64). Zadig doesn't mention it, but the libusb-win32 version it installs (1.4.0.0) needs this runtime ([libusb-win32 issue #81](https://github.com/mcuee/libusb-win32/issues/81)).

## Desktop app

Connect your keyboard and open a `qmk-8051` release zip, a firmware image, or a backup. The app can install or update
QMK, or restore a backup of your stock firmware. It saves a backup before replacing the stock firmware, and keeps your
settings during QMK updates if your keyboard supports it.

## Command line

`qmk-8051-flash-cli` supports these commands:

| Command | What it does |
|---|---|
| `list` | Lists connected keyboards and their current firmware |
| `check FILE` | Shows which keyboard a firmware file is for |
| `backup FILE` | Saves a copy of the keyboard's flash memory |
| `flash FILE` | Installs, updates, or restores firmware |
| `install-udev-rules` | Installs udev rules for keyboard access (Linux only) |

`FILE` can be a release zip, a firmware image, or a backup. When flashing from a release zip, pass `--keymap` to pick
the keymap you want:

```
qmk-8051-flash-cli flash redragon_k580_0.35.2-mcs51.1.zip --keymap via
```

Run `qmk-8051-flash-cli flash --help` to see other options, such as keeping your settings during an update.

## License

Licensed under the GNU General Public License v3.0 or later. See [LICENSE](LICENSE).
