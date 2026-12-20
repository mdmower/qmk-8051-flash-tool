// SPDX-License-Identifier: GPL-3.0-or-later

use crate::host::UsbId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mcu {
    Ch555,
    Sh68f90a,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Keyboard {
    pub name: &'static str,
    /// Name used in QMK targets (`redragon/k580`) and release filenames (`redragon_k580_via.bin`).
    pub target: &'static str,
    pub mcu: Mcu,
    /// USB ID of the stock firmware; shared by several keyboards.
    pub stock_id: UsbId,
    pub qmk_id: UsbId,
    /// Whether the keyboard has a wireless mode switch. USB only works when the switch is set to
    /// OFF.
    pub has_mode_switch: bool,
    /// Whether at least one keymap supports preserving settings across flashes.
    pub keeps_settings: bool,
}

pub const CH555_STOCK_ID: UsbId = UsbId::new(0x320f, 0x5000);

const fn ch555(name: &'static str, target: &'static str, qmk_product: u16) -> Keyboard {
    Keyboard {
        name,
        target,
        mcu: Mcu::Ch555,
        stock_id: CH555_STOCK_ID,
        qmk_id: UsbId::new(0x5244, qmk_product),
        has_mode_switch: false,
        keeps_settings: false,
    }
}

const fn sh68f90a(
    name: &'static str,
    target: &'static str,
    stock_product: u16,
    qmk_product: u16,
    has_mode_switch: bool,
) -> Keyboard {
    Keyboard {
        name,
        target,
        mcu: Mcu::Sh68f90a,
        stock_id: UsbId::new(0x258a, stock_product),
        qmk_id: UsbId::new(0x5244, qmk_product),
        has_mode_switch,
        keeps_settings: true,
    }
}

pub static KEYBOARDS: [Keyboard; 11] = [
    ch555("Redragon K551RGB-1 Mitra", "k551", 0x0551),
    ch555("Redragon K552RGB-2 Kumara", "k552", 0x0552),
    ch555("Redragon K556RGB Devarajas", "k556", 0x0556),
    Keyboard {
        // Supported by the `macro` keymap.
        keeps_settings: true,
        ..ch555("Redragon K580RGB Vata", "k580", 0x0580)
    },
    ch555("Redragon K582RGB Surara", "k582", 0x0582),
    ch555("Redragon K589RGB Shrapnel", "k589", 0x0589),
    sh68f90a("Redragon K668-RGB Trundle", "k668", 0x0049, 0x0668, false),
    sh68f90a(
        "Redragon K686-RGB-PRO Eisa",
        "k686_pro",
        0x010c,
        0x1686,
        true,
    ),
    sh68f90a("Redragon K689-RGB Wyvern", "k689", 0x010c, 0x0689, false),
    sh68f90a(
        "Redragon K689-RGB-PRO Wyvern",
        "k689_pro",
        0x010c,
        0x1689,
        true,
    ),
    sh68f90a(
        "Redragon K761-RGB-PRO Wyvern LCD",
        "k761_pro",
        0x019d,
        0x1761,
        true,
    ),
];

/// Formats keyboard names as "A", "A or B", or "A, B, or C".
pub fn any_of(keyboards: &[&Keyboard]) -> String {
    let names: Vec<_> = keyboards.iter().map(|keyboard| keyboard.name).collect();
    match names.as_slice() {
        [] => String::new(),
        [name] => (*name).to_owned(),
        [first, second] => format!("{first} or {second}"),
        [names @ .., last] => format!("{}, or {last}", names.join(", ")),
    }
}

/// Returns the stock and QMK firmware USB IDs for all keyboards with this MCU.
pub fn firmware_ids(mcu: Mcu) -> Vec<UsbId> {
    let mut ids: Vec<_> = KEYBOARDS
        .iter()
        .filter(|keyboard| keyboard.mcu == mcu)
        .flat_map(|keyboard| [keyboard.stock_id, keyboard.qmk_id])
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qmk_ids_and_targets_are_unique() {
        for (i, a) in KEYBOARDS.iter().enumerate() {
            for b in &KEYBOARDS[i + 1..] {
                assert_ne!(a.qmk_id, b.qmk_id);
                assert_ne!(a.target, b.target);
            }
        }
    }
}
