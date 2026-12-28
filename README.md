# QMK-8051 Flash Tool

A desktop app and command-line tool for backing up keyboards and flashing
[qmk-8051](https://github.com/mdmower/qmk-8051) firmware on Windows and Linux.

**Not ready to use yet.** There are no releases, so follow the [qmk-8051 download
instructions](https://github.com/mdmower/qmk-8051#download) in the meantime.

This is an unofficial tool and isn't affiliated with or endorsed by QMK. For the official QMK flasher, see [QMK
Toolbox](https://github.com/qmk/qmk_toolbox).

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
