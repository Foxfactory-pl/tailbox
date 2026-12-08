//! Modified UTF-7 (RFC 3501 section 5.1.3) for mailbox names and Gmail labels.
//!
//! Servers without `UTF8=ACCEPT` send and expect non-ASCII folder names such as `Wysłane`
//! as `Wys&AUI-ane`. The port API uses plain UTF-8, so names are decoded on the way in and
//! encoded on the way out.

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+,";

fn b64_value(c: u8) -> Option<u32> {
    ALPHABET
        .iter()
        .position(|&a| a == c)
        .and_then(|p| u32::try_from(p).ok())
}

fn flush_run(run: &mut Vec<u16>, out: &mut String) {
    if run.is_empty() {
        return;
    }
    let bytes: Vec<u8> = run.iter().flat_map(|u| u.to_be_bytes()).collect();
    out.push('&');
    for chunk in bytes.chunks(3) {
        let mut acc = 0u32;
        for (i, b) in chunk.iter().enumerate() {
            acc |= u32::from(*b) << (16 - 8 * i);
        }
        // 1 byte -> 2 chars, 2 bytes -> 3 chars, 3 bytes -> 4 chars (no padding).
        for i in 0..=chunk.len() {
            out.push(char::from(
                ALPHABET[((acc >> (18 - 6 * i)) & 0x3f) as usize],
            ));
        }
    }
    out.push('-');
    run.clear();
}

/// Encode a UTF-8 name as modified UTF-7.
pub(super) fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut run: Vec<u16> = Vec::new();
    for c in s.chars() {
        if ('\u{20}'..='\u{7e}').contains(&c) {
            flush_run(&mut run, &mut out);
            if c == '&' {
                out.push_str("&-");
            } else {
                out.push(c);
            }
        } else {
            let mut buf = [0u16; 2];
            run.extend_from_slice(c.encode_utf16(&mut buf));
        }
    }
    flush_run(&mut run, &mut out);
    out
}

fn decode_run(b64: &str) -> Option<String> {
    let mut bits = 0u32;
    let mut nbits = 0u32;
    let mut bytes = Vec::new();
    for c in b64.bytes() {
        bits = ((bits << 6) | b64_value(c)?) & 0xffff;
        nbits += 6;
        if nbits >= 8 {
            nbits -= 8;
            bytes.push(u8::try_from((bits >> nbits) & 0xff).ok()?);
        }
    }
    if bytes.len() % 2 != 0 {
        return None;
    }
    let units: Vec<u16> = bytes
        .chunks(2)
        .map(|p| u16::from_be_bytes([p[0], p[1]]))
        .collect();
    String::from_utf16(&units).ok()
}

/// Decode modified UTF-7; malformed input is returned unchanged.
pub(super) fn decode(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let Some(end) = after.find('-') else {
            return s.to_owned();
        };
        if end == 0 {
            out.push('&');
        } else {
            match decode_run(&after[..end]) {
                Some(d) => out.push_str(&d),
                None => return s.to_owned(),
            }
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_vectors() {
        // From RFC 3501 section 5.1.3.
        assert_eq!(
            encode("~peter/mail/台北/日本語"),
            "~peter/mail/&U,BTFw-/&ZeVnLIqe-"
        );
        assert_eq!(
            decode("~peter/mail/&U,BTFw-/&ZeVnLIqe-"),
            "~peter/mail/台北/日本語"
        );
        assert_eq!(encode("Wysłane"), "Wys&AUI-ane");
        assert_eq!(decode("Wys&AUI-ane"), "Wysłane");
        assert_eq!(encode("A&B"), "A&-B");
        assert_eq!(decode("A&-B"), "A&B");
        assert_eq!(encode("plain"), "plain");
        assert_eq!(decode("plain"), "plain");
    }

    #[test]
    fn emoji_and_roundtrip() {
        for s in ["📬 inbox", "Entwürfe", "a&b&c", "ł", "日本語x"] {
            assert_eq!(decode(&encode(s)), s);
        }
    }

    #[test]
    fn malformed_is_unchanged() {
        assert_eq!(decode("a&AUI"), "a&AUI"); // no terminator
        assert_eq!(decode("a&!!!-b"), "a&!!!-b"); // bad alphabet
        assert_eq!(decode("a&AU-b"), "a&AU-b"); // odd byte count
    }
}
