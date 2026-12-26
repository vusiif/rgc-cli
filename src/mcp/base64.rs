const BASE64_CHARS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Fast, dependency-free standard base64 encoding (RFC 4648) with branchless chunked processing.
pub fn base64_encode(input: &[u8]) -> String {
    let mut out = Vec::with_capacity(input.len().div_ceil(3) * 4);
    let chunks = input.chunks_exact(3);
    let remainder = chunks.remainder();

    for chunk in chunks {
        let (b0, b1, b2) = (chunk[0], chunk[1], chunk[2]);
        out.push(BASE64_CHARS[(b0 >> 2) as usize]);
        out.push(BASE64_CHARS[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize]);
        out.push(BASE64_CHARS[(((b1 & 0x0F) << 2) | (b2 >> 6)) as usize]);
        out.push(BASE64_CHARS[(b2 & 0x3F) as usize]);
    }

    match remainder.len() {
        1 => {
            let b0 = remainder[0];
            out.push(BASE64_CHARS[(b0 >> 2) as usize]);
            out.push(BASE64_CHARS[((b0 & 0x03) << 4) as usize]);
            out.push(b'=');
            out.push(b'=');
        }
        2 => {
            let b0 = remainder[0];
            let b1 = remainder[1];
            out.push(BASE64_CHARS[(b0 >> 2) as usize]);
            out.push(BASE64_CHARS[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize]);
            out.push(BASE64_CHARS[((b1 & 0x0F) << 2) as usize]);
            out.push(b'=');
        }
        _ => {}
    }

    // BASE64_CHARS and '=' are guaranteed ASCII, so `out` is valid UTF-8.
    String::from_utf8(out).unwrap_or_default()
}

/// Fast, dependency-free strict standard base64 decoding (RFC 4648).
///
/// Ignores ASCII whitespace, enforces valid length/padding rules (rejecting trailing garbage after
/// `'='`, `non_ws_len % 4 == 1`, excessive padding, and non-zero unused padding bits), and avoids
/// pre-allocating on whitespace-only inputs.
pub fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    let non_ws_len = input
        .as_bytes()
        .iter()
        .filter(|b| !b.is_ascii_whitespace())
        .count();
    if non_ws_len == 0 {
        return Ok(Vec::new());
    }
    if non_ws_len % 4 == 1 {
        return Err("Invalid base64 length (len % 4 == 1)".to_string());
    }

    let mut out = Vec::with_capacity((non_ws_len / 4) * 3 + 2);
    let mut buf = 0u32;
    let mut bits = 0u32;
    let mut pad_count = 0usize;
    let mut data_chars = 0usize;

    for &b in input.as_bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            pad_count += 1;
            if pad_count > 2 {
                return Err("Invalid base64 padding: more than two '=' characters".to_string());
            }
            continue;
        }
        if pad_count > 0 {
            return Err(format!(
                "Invalid base64: unexpected character '{}' after padding",
                b as char
            ));
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return Err(format!("Invalid base64 character: {}", b as char)),
        };
        data_chars += 1;
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1u32 << bits) - 1;
        }
    }

    if pad_count > 0 {
        if ((data_chars + pad_count) & 3) != 0 {
            return Err("Invalid base64 padding alignment".to_string());
        }
        let expected_pad = match data_chars % 4 {
            2 => 2,
            3 => 1,
            _ => return Err("Invalid base64 padding position".to_string()),
        };
        if pad_count != expected_pad {
            return Err("Invalid base64 padding count".to_string());
        }
    }

    // RFC 4648 canonical check: remaining low bits must be zero
    if bits > 0 && (buf & ((1u32 << bits) - 1)) != 0 {
        return Err("Invalid base64: non-zero trailing padding bits".to_string());
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_base64_encode_rfc_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn test_base64_decode_rfc_vectors() {
        assert_eq!(base64_decode("").unwrap(), b"");
        assert_eq!(base64_decode("Zg==").unwrap(), b"f");
        assert_eq!(base64_decode("Zm8=").unwrap(), b"fo");
        assert_eq!(base64_decode("Zm9v").unwrap(), b"foo");
        assert_eq!(base64_decode("Zm9vYg==").unwrap(), b"foob");
        assert_eq!(base64_decode("Zm9vYmE=").unwrap(), b"fooba");
        assert_eq!(base64_decode("Zm9vYmFy").unwrap(), b"foobar");
        assert!(base64_decode("!@#$%").is_err());
        // Strict RFC 4648 rejection of malformed padding and trailing garbage
        assert!(base64_decode("Zg=INVALID!").is_err());
        assert!(base64_decode("===junk").is_err());
        assert!(base64_decode("A").is_err());
        assert!(base64_decode("Zg=").is_err());
    }
}
