/// Decode all complete UTF-8 sequences (and any definitively invalid bytes)
/// from the front of `pending`, leaving any incomplete trailing multi-byte
/// UTF-8 sequence in `pending` for the next read chunk.
pub(crate) fn decode_available_utf8(pending: &mut Vec<u8>) -> String {
    let mut output = String::new();
    let mut consumed = 0usize;
    let mut remaining = pending.as_slice();

    while !remaining.is_empty() {
        match std::str::from_utf8(remaining) {
            Ok(text) => {
                output.push_str(text);
                consumed = consumed.saturating_add(remaining.len());
                break;
            }
            Err(err) => {
                let valid_up_to = err.valid_up_to();
                if valid_up_to > 0 {
                    if let Ok(text) = std::str::from_utf8(&remaining[..valid_up_to]) {
                        output.push_str(text);
                    }
                    consumed = consumed.saturating_add(valid_up_to);
                    remaining = &remaining[valid_up_to..];
                }

                match err.error_len() {
                    Some(invalid_len) => {
                        output.push_str(&String::from_utf8_lossy(&remaining[..invalid_len]));
                        consumed = consumed.saturating_add(invalid_len);
                        remaining = &remaining[invalid_len..];
                    }
                    None => break, // keep partial UTF-8 sequence for next chunk
                }
            }
        }
    }

    if consumed > 0 {
        pending.drain(..consumed);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::decode_available_utf8;

    #[test]
    fn decodes_complete_ascii_and_multibyte_text() {
        let mut pending = "┌───┴───┐ 中文 🚀".as_bytes().to_vec();
        assert_eq!(decode_available_utf8(&mut pending), "┌───┴───┐ 中文 🚀");
        assert!(pending.is_empty());
    }

    #[test]
    fn reassembles_three_byte_box_drawing_split_across_chunks() {
        // '─' is E2 94 80, '┴' is E2 94 B4.
        let full = "└───┴───┘";
        let bytes = full.as_bytes();

        // Test every 2-way split point across the entire string.
        for split in 1..bytes.len() {
            let mut pending = Vec::new();
            let mut out = String::new();

            pending.extend_from_slice(&bytes[..split]);
            out.push_str(&decode_available_utf8(&mut pending));

            pending.extend_from_slice(&bytes[split..]);
            out.push_str(&decode_available_utf8(&mut pending));

            assert_eq!(out, full, "failed at split {split}");
            assert!(pending.is_empty(), "leftover bytes at split {split}");
        }
    }

    #[test]
    fn reassembles_four_byte_char_fed_one_byte_at_a_time() {
        let mut pending = Vec::new();
        let bytes = "🚀".as_bytes();
        assert_eq!(bytes.len(), 4);

        for &byte in &bytes[..3] {
            pending.push(byte);
            assert_eq!(decode_available_utf8(&mut pending), "");
        }
        assert_eq!(pending.len(), 3);

        pending.push(bytes[3]);
        assert_eq!(decode_available_utf8(&mut pending), "🚀");
        assert!(pending.is_empty());
    }

    #[test]
    fn replaces_invalid_bytes_while_keeping_trailing_partial_sequence() {
        let mut pending = Vec::new();
        // "ok" + invalid 0xFF + "!" + first byte of '─' (0xE2)
        pending.extend_from_slice(b"ok\xff!\xe2");
        assert_eq!(decode_available_utf8(&mut pending), "ok\u{FFFD}!");
        assert_eq!(pending, vec![0xE2]);

        // Remaining bytes of '─' (0x94 0x80)
        pending.extend_from_slice(&[0x94, 0x80]);
        assert_eq!(decode_available_utf8(&mut pending), "─");
        assert!(pending.is_empty());
    }
}
