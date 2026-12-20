# QMK-8051 Flash Tool

A desktop app and command-line tool for backing up keyboards and flashing
[qmk-8051](https://github.com/mdmower/qmk-8051) firmware on Windows and Linux.

**Not ready to use yet.** There are no releases, and the desktop app only opens a test window. In the meantime, follow
the [qmk-8051 download instructions](https://github.com/mdmower/qmk-8051#download).

This is an unofficial tool and isn't affiliated with or endorsed by QMK. For the official QMK flasher, see [QMK
Toolbox](https://github.com/qmk/qmk_toolbox).

## Command line

`qmk-8051-flash-cli` supports these commands:

| Command | What it does |
|---|---|
| `list` | Lists connected keyboards and their current firmware |
| `check FILE` | Shows which keyboard a firmware file is for |
| `backup FILE` | Saves a copy of the keyboard's flash memory |
| `flash FILE` | Installs, updates, or restores firmware |

Run `qmk-8051-flash-cli flash --help` to see options like keeping your settings during an update.

## License

Licensed under the GNU General Public License v3.0 or later. See [LICENSE](LICENSE).
