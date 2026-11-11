const MARKER: &[u8] = b"NSString";

pub fn decode_attributed_body(bytes: &[u8]) -> Option<String> {
    let start = bytes.windows(MARKER.len()).position(|w| w == MARKER)?;
    let mut i = start + MARKER.len();
    while bytes.get(i).is_some_and(|b| *b != 0x2B) {
        i += 1;
    }
    i += 1;
    let mut length = usize::from(*bytes.get(i)?);
    i += 1;
    if length == 0x81 {
        let b = bytes.get(i..i + 2)?;
        length = usize::from(b.first().copied()?) | usize::from(b.get(1).copied()?) << 8;
        i += 2;
    } else if length == 0x82 {
        let b = bytes.get(i..i + 4)?;
        length = b.iter().enumerate().fold(0usize, |acc, (n, v)| acc | usize::from(*v) << (8 * n));
        i += 4;
    }
    if length == 0 {
        return None;
    }
    let body = bytes.get(i..i.checked_add(length)?)?;
    Some(String::from_utf8_lossy(body).into_owned())
}

#[cfg(test)]
pub fn encode_for_test(text: &str) -> Vec<u8> {
    let mut out = b"\x04\x0bstreamtyped\x81\xe8\x03\x84\x01@\x84\x84\x84\x12NSAttributedString\x00\x84\x84\x08NSObject\x00\x85\x92\x84\x84\x84\x08NSString\x01\x94\x84\x01+".to_vec();
    let bytes = text.as_bytes();
    let n = bytes.len();
    if n < 0x80 {
        out.push(n as u8);
    } else if n <= 0xFFFF {
        out.push(0x81);
        out.extend_from_slice(&(n as u16).to_le_bytes());
    } else {
        out.push(0x82);
        out.extend_from_slice(&(n as u32).to_le_bytes());
    }
    out.extend_from_slice(bytes);
    out.extend_from_slice(b"\x86\x84\x02iI\x01\x05\x92\x84\x84\x84\x0cNSDictionary\x00\x94\x84\x01i\x01\x92\x86");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_body() {
        assert_eq!(decode_attributed_body(&encode_for_test("hello there")).as_deref(), Some("hello there"));
    }

    #[test]
    fn two_byte_length() {
        let long = "x".repeat(300);
        assert_eq!(decode_attributed_body(&encode_for_test(&long)), Some(long));
    }

    #[test]
    fn four_byte_length() {
        let long = "y".repeat(70_000);
        assert_eq!(decode_attributed_body(&encode_for_test(&long)), Some(long));
    }

    #[test]
    fn unicode_body() {
        assert_eq!(decode_attributed_body(&encode_for_test("café 🎉")).as_deref(), Some("café 🎉"));
    }

    #[test]
    fn corrupt_inputs_never_panic() {
        let good = encode_for_test(&"z".repeat(300));
        for cut in 0..good.len() {
            let _ = decode_attributed_body(good.get(..cut).unwrap_or_default());
        }
        assert_eq!(decode_attributed_body(b""), None);
        assert_eq!(decode_attributed_body(b"NSString"), None);
        assert_eq!(decode_attributed_body(b"NSString+"), None);
        assert_eq!(decode_attributed_body(b"NSString+\x00"), None);
        assert_eq!(decode_attributed_body(b"NSString+\x05abc"), None);
        assert_eq!(decode_attributed_body(b"NSString+\x81\x01"), None);
        assert_eq!(decode_attributed_body(b"NSString+\x82\xff\xff\xff\xff"), None);
        assert_eq!(decode_attributed_body(b"no marker at all"), None);
        assert_eq!(decode_attributed_body(b"NSString+\x02\xff\xfe").as_deref(), Some("\u{FFFD}\u{FFFD}"));
    }
}
