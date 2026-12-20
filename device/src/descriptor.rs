// SPDX-License-Identifier: GPL-3.0-or-later

//! Matches HID interfaces to channels using their report descriptors.

use flash_core::HidChannel;

#[derive(Debug, Default)]
pub struct ReportDescriptor {
    usage_page: u16,
    has_report_ids: bool,
    /// Report IDs and lengths, including the report ID byte.
    features: Vec<(u8, usize)>,
}

/// Global item state saved by a `Push` item.
#[derive(Clone, Copy, Default)]
struct Globals {
    size: usize,
    count: usize,
    report_id: u8,
}

impl ReportDescriptor {
    pub fn parse(descriptor: &[u8]) -> Self {
        let mut parsed = Self::default();
        let mut bits: Vec<(u8, usize)> = Vec::new();
        let mut globals = Globals::default();
        let mut stack = Vec::new();
        let mut rest = descriptor;
        while let [prefix, tail @ ..] = rest {
            let len = match prefix & 3 {
                3 => 4,
                len => usize::from(len),
            };
            let Some((data, tail)) = tail.split_at_checked(len) else {
                break;
            };
            rest = tail;
            let value = data
                .iter()
                .rev()
                .fold(0, |value, &byte| value << 8 | usize::from(byte));
            match prefix & 0xFC {
                0x04 if parsed.usage_page == 0 => parsed.usage_page = value as u16,
                0x74 => globals.size = value,
                0x84 => {
                    globals.report_id = value as u8;
                    parsed.has_report_ids = true;
                }
                0x94 => globals.count = value,
                0xA4 => stack.push(globals),
                0xB4 => globals = stack.pop().unwrap_or_default(),
                0xB0 => {
                    let added = globals.size * globals.count;
                    match bits.iter_mut().find(|(id, _)| *id == globals.report_id) {
                        Some((_, bits)) => *bits += added,
                        None => bits.push((globals.report_id, added)),
                    }
                }
                _ => {}
            }
        }
        parsed.features = bits
            .into_iter()
            .map(|(id, bits)| (id, bits.div_ceil(8) + usize::from(id != 0)))
            .collect();
        parsed
    }

    pub fn has_report_ids(&self) -> bool {
        self.has_report_ids
    }

    pub fn has_feature_report(&self, id: u8, len: usize) -> bool {
        self.features.contains(&(id, len))
    }
}

/// Returns whether `channel` uses `interface`.
pub fn has_channel(channel: HidChannel, interface: u8, descriptor: &ReportDescriptor) -> bool {
    const RAW_HID_PAGE: u16 = 0xFF60;
    match channel {
        HidChannel::Evision => interface == 1,
        HidChannel::Sinowealth => descriptor.has_feature_report(5, 6),
        HidChannel::Raw => interface == 1 && descriptor.usage_page == RAW_HID_PAGE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_raw_hid() {
        let descriptor = ReportDescriptor::parse(&[
            0x06, 0x60, 0xFF, 0x09, 0x61, 0xA1, 0x01, 0x09, 0x62, 0x15, 0x00, 0x26, 0xFF, 0x00,
            0x95, 0x20, 0x75, 0x08, 0x81, 0x02, 0x09, 0x63, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x95,
            0x20, 0x75, 0x08, 0x91, 0x02, 0xC0,
        ]);
        assert!(has_channel(HidChannel::Raw, 1, &descriptor));
        assert!(!has_channel(HidChannel::Raw, 0, &descriptor));
        assert!(!has_channel(HidChannel::Sinowealth, 1, &descriptor));
        assert!(!descriptor.has_report_ids());
    }

    #[test]
    fn measures_feature_reports() {
        let descriptor = ReportDescriptor::parse(&[
            0x06, 0x00, 0xFF, 0x09, 0x01, 0xA1, 0x01, 0x85, 0x05, 0x75, 0x08, 0x95, 0x05, 0xB1,
            0x02, 0xC0, 0x06, 0x00, 0xFF, 0x09, 0x01, 0xA1, 0x01, 0x85, 0x06, 0xA4, 0x75, 0x08,
            0x96, 0x01, 0x08, 0xB1, 0x02, 0xB4, 0xC0,
        ]);
        assert!(has_channel(HidChannel::Sinowealth, 0, &descriptor));
        assert!(descriptor.has_feature_report(6, 2050));
        assert!(descriptor.has_report_ids());
    }

    #[test]
    fn ignores_a_truncated_descriptor() {
        let descriptor = ReportDescriptor::parse(&[0x06, 0x60]);
        assert!(!has_channel(HidChannel::Raw, 1, &descriptor));
    }
}
