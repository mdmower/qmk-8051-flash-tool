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
            const LONG_ITEM: u8 = 0xFE;
            if *prefix == LONG_ITEM {
                // A long item has a data-size byte and tag byte before its payload. No long item
                // tags are defined by the HID spec, so skip it.
                let Some(&[size, _tag]) = tail.first_chunk() else {
                    break;
                };
                let Some(tail) = tail.get(2 + usize::from(size)..) else {
                    break;
                };
                rest = tail;
                continue;
            }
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
                // An unmatched Pop is invalid; leave the global items unchanged.
                0xB4 => globals = stack.pop().unwrap_or(globals),
                0xB0 => {
                    let added = globals.size.saturating_mul(globals.count);
                    match bits.iter_mut().find(|(id, _)| *id == globals.report_id) {
                        Some((_, bits)) => *bits = bits.saturating_add(added),
                        None => bits.push((globals.report_id, added)),
                    }
                }
                _ => {}
            }
        }
        parsed.features = bits
            .into_iter()
            .map(|(id, bits)| (id, bits.div_ceil(8).saturating_add(usize::from(id != 0))))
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
    fn skips_long_items() {
        // Contains a long item whose payload would parse as Report ID 7 and Report Count 9 if
        // treated as short items.
        let descriptor = ReportDescriptor::parse(&[
            0x06, 0x00, 0xFF, 0x09, 0x01, 0xA1, 0x01, 0x85, 0x05, 0x75, 0x08, 0x95, 0x05, 0xFE,
            0x04, 0xF0, 0x85, 0x07, 0x95, 0x09, 0xB1, 0x02, 0xC0,
        ]);
        assert!(descriptor.has_feature_report(5, 6));
    }

    #[test]
    fn keeps_global_items_after_an_unmatched_pop() {
        let descriptor = ReportDescriptor::parse(&[
            0x06, 0x00, 0xFF, 0x09, 0x01, 0xA1, 0x01, 0x85, 0x05, 0x75, 0x08, 0x95, 0x05, 0xB4,
            0xB1, 0x02, 0xC0,
        ]);
        assert!(descriptor.has_feature_report(5, 6));
    }

    #[test]
    fn saturates_huge_reports() {
        let huge = [0x77, 0xFF, 0xFF, 0xFF, 0xFF, 0x97, 0xFF, 0xFF, 0xFF, 0xFF];
        let mut items = vec![0x85, 0x05];
        for _ in 0..3 {
            items.extend(huge);
            items.extend([0xB1, 0x02]);
        }
        let descriptor = ReportDescriptor::parse(&items);
        assert!(descriptor.has_feature_report(5, usize::MAX.div_ceil(8) + 1));
    }

    #[test]
    fn ignores_a_truncated_descriptor() {
        let descriptor = ReportDescriptor::parse(&[0x06, 0x60]);
        assert!(!has_channel(HidChannel::Raw, 1, &descriptor));
    }
}
