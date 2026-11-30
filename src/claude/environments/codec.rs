//! How Chromium lays out one origin's localStorage in LevelDB: row keys, the string encoding
//! of script keys and values, and the origin's `META` row.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

/// Every key and value of the database, in key order.
pub(super) type Rows = BTreeMap<Vec<u8>, Vec<u8>>;

/// What every data row of the claude.ai origin starts with; the encoded script key follows.
pub(super) const DATA_PREFIX: &[u8] = b"_https://claude.ai\0";
pub(super) const META_KEY: &[u8] = b"META:https://claude.ai";
/// The schema row of the whole database.
pub(super) const VERSION_KEY: &[u8] = b"VERSION";
pub(super) const KNOWN_VERSION: &[u8] = b"1";

/// Seconds between 1601-01-01, where Chromium counts from, and 1970-01-01.
const WINDOWS_EPOCH_OFFSET_SECS: u64 = 11_644_473_600;

/// A script key or value as text. The first byte names the encoding: 1 for one byte per
/// character, 0 for UTF-16 little endian. Chromium writes both, so both are read.
pub(super) fn decode_text(bytes: &[u8]) -> Option<String> {
    let (format, body) = bytes.split_first()?;
    match format {
        1 => Some(body.iter().map(|&byte| char::from(byte)).collect()),
        0 => {
            if body.len() % 2 != 0 {
                return None;
            }
            let units: Vec<u16> = body
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_le_bytes(*pair))
                .collect();
            String::from_utf16(&units).ok()
        }
        _ => None,
    }
}

/// Plain ASCII takes one byte per character, anything else goes out as UTF-16: that way a
/// reader never has to guess which 8-bit code page a byte above 0x7f came from.
pub(super) fn encode_text(text: &str) -> Vec<u8> {
    if text.is_ascii() {
        let mut out = Vec::with_capacity(text.len() + 1);
        out.push(1);
        out.extend_from_slice(text.as_bytes());
        return out;
    }
    let mut out = vec![0];
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

/// The encoded script key of a claude.ai data row, or nothing for any other row.
pub(super) fn script_key(row_key: &[u8]) -> Option<&[u8]> {
    row_key.strip_prefix(DATA_PREFIX)
}

/// What Chromium keeps in `size_bytes`: over the origin's data rows, the encoded script key
/// plus the encoded value.
pub(super) fn origin_size(rows: &Rows) -> u64 {
    rows.iter()
        .filter_map(|(key, value)| script_key(key).map(|script| script.len() + value.len()))
        .map(|bytes| bytes as u64)
        .sum()
}

/// Microseconds since 1601-01-01, the unit of Chromium's `base::Time`.
pub(super) fn chromium_now() -> u64 {
    let unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_micros())
        .unwrap_or(0);
    u64::try_from(unix)
        .unwrap_or(u64::MAX)
        .saturating_add(WINDOWS_EPOCH_OFFSET_SECS * 1_000_000)
}

/// The origin's `META` row: a protobuf message of plain numbers. Field 1 is the time of the
/// last change, field 2 the size of the origin's data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Meta {
    fields: Vec<(u64, u64)>,
}

impl Meta {
    pub(super) const LAST_MODIFIED: u64 = 1;
    pub(super) const SIZE_BYTES: u64 = 2;

    /// Nothing when the row holds anything but varint fields: then Chromium changed the
    /// message and chatkeep must not rewrite it.
    pub(super) fn parse(bytes: &[u8]) -> Option<Self> {
        let mut at = 0;
        let mut fields = Vec::new();
        while at < bytes.len() {
            let tag = read_varint(bytes, &mut at)?;
            if tag & 7 != 0 || tag >> 3 == 0 {
                return None;
            }
            fields.push((tag >> 3, read_varint(bytes, &mut at)?));
        }
        Some(Self { fields })
    }

    /// Set one field and leave every other one, known or not, where it was.
    pub(super) fn set(&mut self, field: u64, value: u64) {
        match self.fields.iter_mut().find(|(number, _)| *number == field) {
            Some(slot) => slot.1 = value,
            None => {
                self.fields.push((field, value));
                self.fields.sort_by_key(|(number, _)| *number);
            }
        }
    }

    pub(super) fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for (field, value) in &self.fields {
            write_varint(field << 3, &mut out);
            write_varint(*value, &mut out);
        }
        out
    }
}

fn read_varint(bytes: &[u8], at: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    let mut shift = 0;
    loop {
        let byte = *bytes.get(*at)?;
        *at += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
}

fn write_varint(mut value: u64, out: &mut Vec<u8>) {
    while value >= 0x80 {
        out.push((value & 0x7f) as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_round_trips_in_both_encodings() {
        assert_eq!(encode_text("abc"), [1, b'a', b'b', b'c']);
        assert_eq!(encode_text("é"), [0, 0xe9, 0]);
        for text in [
            "",
            "plain",
            "caf\u{e9}",
            "\u{1f600} smile",
            "\u{4e2d}\u{6587}",
        ] {
            assert_eq!(decode_text(&encode_text(text)).as_deref(), Some(text));
        }
        // A byte above 0x7f in the one-byte form is that code point.
        assert_eq!(decode_text(&[1, 0xe9]).as_deref(), Some("\u{e9}"));
        assert_eq!(decode_text(&[0, 0x41]), None);
        assert_eq!(decode_text(&[0, 0x00, 0xd8]), None);
        assert_eq!(decode_text(&[2, 0x41]), None);
        assert_eq!(decode_text(&[]), None);
    }

    #[test]
    fn meta_keeps_fields_it_does_not_know() {
        let mut meta = Meta::parse(&[0x08, 0x96, 0x01, 0x10, 0x05, 0x18, 0x07]).unwrap();
        assert_eq!(meta.fields, [(1, 150), (2, 5), (3, 7)]);
        meta.set(Meta::SIZE_BYTES, 300);
        assert_eq!(
            meta.encode(),
            [0x08, 0x96, 0x01, 0x10, 0xac, 0x02, 0x18, 0x07]
        );
        let mut empty = Meta::parse(&[]).unwrap();
        empty.set(Meta::SIZE_BYTES, 1);
        empty.set(Meta::LAST_MODIFIED, 2);
        assert_eq!(empty.encode(), [0x08, 0x02, 0x10, 0x01]);
        // A length-delimited field is not a number.
        assert_eq!(Meta::parse(&[0x0a, 0x01, 0x41]), None);
        assert_eq!(Meta::parse(&[0x08]), None);
    }

    #[test]
    fn size_counts_only_the_origin() {
        let mut rows = Rows::new();
        rows.insert([DATA_PREFIX, &[1, b'k']].concat(), vec![1, b'v', b'v']);
        rows.insert(b"_https://other.example\0\x01k".to_vec(), vec![1; 50]);
        rows.insert(META_KEY.to_vec(), vec![8, 1]);
        assert_eq!(origin_size(&rows), 5);
    }
}
