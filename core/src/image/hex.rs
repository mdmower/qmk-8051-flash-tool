// SPDX-License-Identifier: GPL-3.0-or-later

use super::ImageError;

/// Reads an Intel HEX file. Unspecified addresses are zero-filled, and data at or above `limit`
/// is an error.
pub fn parse(text: &[u8], limit: usize) -> Result<Vec<u8>, ImageError> {
    let mut data = Vec::new();
    let mut base = 0;
    for (index, line) in lines(text).enumerate() {
        let line = line.trim_ascii();
        if line.is_empty() {
            continue;
        }
        let error = ImageError::HexRecord { line: index + 1 };
        let Some(record) = record(line) else {
            return Err(error);
        };
        let address = usize::from(record[1]) << 8 | usize::from(record[2]);
        let payload = &record[4..record.len() - 1];
        let number = || {
            payload
                .iter()
                .fold(0, |n, &byte| n << 8 | usize::from(byte))
        };
        match (record[3], payload.len()) {
            (0, 0) => {}
            (0, len) => {
                let start = base + address;
                if start + len > limit {
                    return Err(ImageError::OutsideFlash);
                }
                if data.len() < start + len {
                    data.resize(start + len, 0);
                }
                data[start..start + len].copy_from_slice(payload);
            }
            (1, _) => break,
            (2, 2) => base = number() << 4,
            (4, 2) => base = number() << 16,
            (3 | 5, _) => {}
            _ => return Err(error),
        }
    }
    if data.is_empty() {
        return Err(ImageError::NoData);
    }
    Ok(data)
}

/// Iterates over lines in `text`, accepting LF, CRLF, or CR endings.
fn lines(mut text: &[u8]) -> impl Iterator<Item = &[u8]> {
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        let end = text
            .iter()
            .position(|&byte| byte == b'\n' || byte == b'\r')
            .unwrap_or(text.len());
        let line = &text[..end];
        let ending = match text[end..] {
            [b'\r', b'\n', ..] => 2,
            [] => 0,
            _ => 1,
        };
        text = &text[end + ending..];
        Some(line)
    })
}

fn record(line: &[u8]) -> Option<Vec<u8>> {
    let (pairs, []) = line.strip_prefix(b":")?.as_chunks::<2>() else {
        return None;
    };
    let digit = |byte: u8| char::from(byte).to_digit(16).map(|digit| digit as u8);
    let bytes: Vec<u8> = pairs
        .iter()
        .map(|&[high, low]| Some(digit(high)? << 4 | digit(low)?))
        .collect::<Option<_>>()?;
    let sum = bytes.iter().fold(0u8, |sum, &byte| sum.wrapping_add(byte));
    let valid = bytes.len() >= 5 && bytes.len() == usize::from(bytes[0]) + 5 && sum == 0;
    valid.then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_records_in_any_order() {
        let text = b":0200020003FEFD\r\n:0200000001020B\n:00000001FF\n";
        let text = fix_checksums(text);
        assert_eq!(parse(&text, 16), Ok(vec![0x01, 0x02, 0x03, 0xFE]));
    }

    #[test]
    fn reads_every_line_ending() {
        let text = fix_checksums(b":0200000001020B\n:00000001FF\n");
        for ending in ["\n", "\r\n", "\r"] {
            let text = String::from_utf8(text.clone())
                .unwrap()
                .replace("\r\n", ending);
            assert_eq!(
                parse(text.as_bytes(), 16),
                Ok(vec![0x01, 0x02]),
                "{ending:?}"
            );
        }
        let mut text = fix_checksums(b":0200000001020B\n");
        text.extend(b"\r\nhello\r\n");
        assert_eq!(parse(&text, 16), Err(ImageError::HexRecord { line: 3 }));
    }

    #[test]
    fn applies_segment_and_linear_bases() {
        let segment = fix_checksums(b":020000020001FB\n:01000000AA00\n:00000001FF\n");
        assert_eq!(parse(&segment, 32).unwrap()[16], 0xAA);
        let linear = fix_checksums(b":020000040001FB\n:01000000AA00\n:00000001FF\n");
        assert_eq!(parse(&linear, 0x10000), Err(ImageError::OutsideFlash));
    }

    #[test]
    fn rejects_malformed_records() {
        let error = |line| Err(ImageError::HexRecord { line });
        assert_eq!(parse(b"hello", 16), error(1));
        assert_eq!(parse(b"\n:0100000000FE\n", 16), error(2));
        assert_eq!(parse(b":0100000000F", 16), error(1));
        assert_eq!(parse(b":0200000000FE", 16), error(1));
        assert_eq!(parse(b":00000006FA", 16), error(1));
        assert_eq!(parse(b":00000001FF", 16), Err(ImageError::NoData));
    }

    fn fix_checksums(text: &[u8]) -> Vec<u8> {
        let mut out = String::new();
        for line in std::str::from_utf8(text).unwrap().lines() {
            let body = &line[1..line.len() - 2];
            let sum = (0..body.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&body[i..i + 2], 16).unwrap())
                .fold(0u8, u8::wrapping_add);
            out += &format!(":{body}{:02X}\r\n", sum.wrapping_neg());
        }
        out.into_bytes()
    }
}
