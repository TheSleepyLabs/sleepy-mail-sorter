//! IMAP "modified UTF-7" mailbox names (RFC 3501 section 5.1.3). Proton folder names
//! can contain any character, and IMAP sends them in this encoding.
//!
//! Rules: printable ASCII except `&` stays as is; `&` becomes `&-`; any other run of
//! characters becomes `&` + base64(UTF-16BE) with `,` instead of `/`, no padding, + `-`.

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+,";

fn is_direct(c: char) -> bool {
    ('\u{20}'..='\u{7e}').contains(&c) && c != '&'
}

pub fn encode(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut pending: Vec<u16> = Vec::new();
    for c in name.chars() {
        if is_direct(c) {
            flush(&mut pending, &mut out);
            out.push(c);
        } else if c == '&' {
            flush(&mut pending, &mut out);
            out.push_str("&-");
        } else {
            let mut buf = [0u16; 2];
            pending.extend_from_slice(c.encode_utf16(&mut buf));
        }
    }
    flush(&mut pending, &mut out);
    out
}

fn flush(units: &mut Vec<u16>, out: &mut String) {
    if units.is_empty() {
        return;
    }
    let bytes: Vec<u8> = units.iter().flat_map(|u| u.to_be_bytes()).collect();
    out.push('&');
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        let chars = chunk.len() + 1; // 1 byte -> 2 chars, 2 -> 3, 3 -> 4
        for i in 0..chars {
            out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out.push('-');
    units.clear();
}

/// Decode a name from the server. Invalid input is returned unchanged (we would
/// rather show an odd name than refuse to work).
pub fn decode(name: &str) -> String {
    try_decode(name).unwrap_or_else(|| name.to_string())
}

fn try_decode(name: &str) -> Option<String> {
    let mut out = String::with_capacity(name.len());
    let mut rest = name;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 1..];
        let end = after.find('-')?;
        let b64 = &after[..end];
        if b64.is_empty() {
            out.push('&');
        } else {
            out.push_str(&decode_b64_utf16(b64)?);
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

fn decode_b64_utf16(s: &str) -> Option<String> {
    let mut bits: u32 = 0;
    let mut nbits = 0;
    let mut bytes = Vec::new();
    for c in s.bytes() {
        let v = ALPHABET.iter().position(|&a| a == c)? as u32;
        bits = (bits << 6) | v;
        nbits += 6;
        if nbits >= 8 {
            nbits -= 8;
            bytes.push(((bits >> nbits) & 0xff) as u8);
        }
    }
    // Leftover padding must be shorter than one base64 digit and all zero bits.
    if bytes.is_empty() || bytes.len() % 2 != 0 || nbits >= 6 || bits & ((1 << nbits) - 1) != 0 {
        return None;
    }
    let units: Vec<u16> = bytes
        .chunks(2)
        .map(|p| u16::from_be_bytes([p[0], p[1]]))
        .collect();
    String::from_utf16(&units).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3501_example() {
        let encoded = "~peter/mail/&U,BTFw-/&ZeVnLIqe-";
        let decoded = "~peter/mail/\u{53f0}\u{5317}/\u{65e5}\u{672c}\u{8a9e}";
        assert_eq!(decode(encoded), decoded);
        assert_eq!(encode(decoded), encoded);
    }

    #[test]
    fn ampersand_and_ascii() {
        assert_eq!(encode("Tom & Jerry"), "Tom &- Jerry");
        assert_eq!(decode("Tom &- Jerry"), "Tom & Jerry");
        assert_eq!(encode("Folders/Receipts"), "Folders/Receipts");
    }

    #[test]
    fn accents_emoji_and_round_trips() {
        for s in [
            "Folders/Caf\u{e9}",
            "Labels/\u{1f600} fun",
            "Folders/R\u{e9}sum\u{e9}s & CVs",
            "Folders/\u{65e5}\u{672c}/Sub",
            "",
            "&&&",
        ] {
            assert_eq!(decode(&encode(s)), s, "round trip of {s:?}");
        }
        assert_eq!(encode("Caf\u{e9}"), "Caf&AOk-");
    }

    #[test]
    fn bad_input_is_kept() {
        assert_eq!(decode("Broken &Zz"), "Broken &Zz");
        assert_eq!(decode("Odd &A-"), "Odd &A-");
    }
}
