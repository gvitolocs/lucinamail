//! base64url, the alphabet Gmail uses for every body and every attachment byte.
//!
//! Gmail emits this encoding *without* trailing `=` padding, and Zero's reader never added
//! any, so a decoder that insists on a multiple of four rejects real mail. Padding is
//! therefore optional in [`decode_base64url`], and the standard alphabet is accepted too
//! because Gmail has been observed to return `+` and `/` inside `raw` message bodies.

/// Decodes base64url, tolerating `+`/`/` and any padding state.
pub fn decode_base64url(text: &str) -> Result<Vec<u8>, String> {
    let mut accumulator: u32 = 0;
    let mut bits: u32 = 0;
    let mut out: Vec<u8> = Vec::with_capacity(text.len() / 4 * 3 + 3);
    for ch in text.chars() {
        if ch == '=' {
            // Padding ends the data; anything after it is not part of the encoding.
            break;
        }
        if ch.is_whitespace() {
            continue;
        }
        let value = match sextet_of(ch) {
            Some(value) => value,
            None => return Err(format!("{} is not a base64url character", ch)),
        };
        accumulator = (accumulator << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((accumulator >> bits) & 0xff) as u8);
        }
    }
    Ok(out)
}

fn sextet_of(ch: char) -> Option<u8> {
    let value: u16 = match ch {
        'A'..='Z' => u16::from(ch as u32 - u32::from('A')),
        'a'..='z' => 26 + u16::from(ch as u32 - u32::from('a')),
        '0'..='9' => 52 + u16::from(ch as u32 - u32::from('0')),
        '-' | '+' => 62,
        '_' | '/' => 63,
        _ => return None,
    };
    u8::try_from(value).ok()
}

/// Encodes as base64url without padding, which is what Gmail's `raw` upload wants.
pub fn encode_base64url(bytes: &[u8]) -> String {
    encode(bytes, b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_", false)
}

/// Encodes as standard base64 with padding, which is what an RFC 2047 encoded word and a
/// `Content-Transfer-Encoding: base64` body require.
pub fn encode_base64_std(bytes: &[u8]) -> String {
    encode(bytes, b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/", true)
}

/// Standard base64, padded, broken into lines of at most `line_len` characters.
pub fn encode_base64_std_lines(bytes: &[u8], line_len: usize) -> String {
    let joined = encode_base64_std(bytes);
    if line_len == 0 || joined.len() <= line_len {
        return joined;
    }
    let mut out = String::with_capacity(joined.len() + joined.len() / line_len);
    for chunk in joined.as_bytes().chunks(line_len) {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(std::str::from_utf8(chunk).unwrap_or_default());
    }
    out
}

fn encode(bytes: &[u8], alphabet: &[u8; 64], pad: bool) -> String {
    let pick = |index: usize| -> u8 { bytes.get(index).copied().unwrap_or(0) };
    let mut out = String::with_capacity(bytes.len() / 3 * 4 + 4);
    for start in (0..bytes.len()).step_by(3) {
        let b0 = pick(start);
        let b1 = pick(start + 1);
        let b2 = pick(start + 2);
        out.push(alphabet[usize::from(b0 >> 2)] as char);
        out.push(alphabet[usize::from(((b0 & 0b11) << 4) | (b1 >> 4))] as char);
        if start + 1 < bytes.len() {
            out.push(alphabet[usize::from(((b1 & 0b1111) << 2) | (b2 >> 6))] as char);
        } else if pad {
            out.push('=');
        }
        if start + 2 < bytes.len() {
            out.push(alphabet[usize::from(b2 & 0b11_1111)] as char);
        } else if pad {
            out.push('=');
        }
    }
    out
}

/// Decodes a Gmail body field as UTF-8 text. A field that is not valid base64url yields no
/// text instead of failing the whole page, which mirrors how a missing snippet reads.
pub fn decode_base64url_text(text: &str) -> String {
    match decode_base64url(text) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(_) => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        decode_base64url, decode_base64url_text, encode_base64_std, encode_base64_std_lines,
        encode_base64url,
    };

    #[test]
    fn decodes_a_gmail_body_without_padding() {
        let unpadded = "TWFpbCByZXBseQ";
        assert_eq!(
            String::from_utf8(decode_base64url(unpadded).unwrap()).unwrap(),
            "Mail reply"
        );
        assert_eq!(
            String::from_utf8(decode_base64url("TWFpbCByZXBseQ==").unwrap()).unwrap(),
            "Mail reply"
        );
    }

    #[test]
    fn decodes_the_url_alphabet_that_standard_base64_cannot() {
        // 0xfb 0xff 0xfe is "+//+" in the standard alphabet and "-__-" as base64url.
        assert_eq!(decode_base64url("-__-").unwrap(), vec![0xfb, 0xff, 0xfe]);
        assert_eq!(decode_base64url("+//+").unwrap(), vec![0xfb, 0xff, 0xfe]);
    }

    #[test]
    fn round_trips_every_chunk_length_unpadded() {
        for len in 0..40usize {
            let bytes: Vec<u8> = (0..len).map(|i| (i * 37 + 251) as u8).collect();
            let encoded = encode_base64url(&bytes);
            assert!(!encoded.contains('='), "output must stay unpadded");
            assert_eq!(decode_base64url(&encoded).unwrap(), bytes, "len {len}");
        }
    }

    #[test]
    fn body_text_survives_a_multibyte_character() {
        let encoded = encode_base64url("Grüße\n".as_bytes());
        assert_eq!(decode_base64url_text(&encoded), "Grüße\n");
    }

    #[test]
    fn standard_base64_pads_and_wraps_the_way_mime_bodies_need() {
        assert_eq!(encode_base64_std(b"Man"), "TWFu");
        assert_eq!(encode_base64_std(b"Ma"), "TWE=");
        assert_eq!(encode_base64_std(b"M"), "TQ==");
        let bytes = vec![b'a'; 120];
        let wrapped = encode_base64_std_lines(&bytes, 76);
        assert!(wrapped.lines().all(|line| line.len() <= 76));
        assert_eq!(wrapped.replace('\n', ""), encode_base64_std(&bytes));
    }

    #[test]
    fn a_garbage_body_field_reads_as_empty_instead_of_failing_the_page() {
        assert!(decode_base64url("!!!!").is_err());
        assert_eq!(decode_base64url_text("!!!!"), "");
        assert!(decode_base64url("").unwrap().is_empty());
    }
}
