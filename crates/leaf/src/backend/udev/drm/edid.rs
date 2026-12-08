//! Zero-dependency EDID 1.3/1.4 base-block (128-byte) parser for DRM connector metadata.

/// Fixed 8-byte EDID 1.3/1.4 base-block header.
const EDID_HEADER: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];

/// Length of an EDID base block in bytes.
const EDID_BASE_BLOCK_LEN: usize = 128;

/// Byte offset of the first 18-byte descriptor block in an EDID base block.
const DESCRIPTOR_BLOCK_OFFSET: usize = 54;
const DESCRIPTOR_BLOCK_LEN: usize = 18;
const DESCRIPTOR_BLOCK_COUNT: usize = 4;

/// EDID display descriptor tag for Display Product Name.
const TAG_PRODUCT_NAME: u8 = 0xFC;
/// EDID display descriptor tag for Display Product Serial Number.
const TAG_SERIAL_NUMBER: u8 = 0xFF;

/// Parsed monitor identification metadata extracted from an EDID base block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct EdidInfo {
    /// 3-letter PNP manufacturer ID (e.g. `"DEL"`, `"GSM"`, `"SAM"`).
    pub make: Option<String>,
    /// Product name from descriptor tag `0xFC`, or hex product code fallback (`0xNNNN`).
    pub model: Option<String>,
    /// Serial string from descriptor tag `0xFF`, or non-zero 32-bit numeric serial fallback.
    pub serial_number: Option<String>,
}

/// Parse an EDID 1.3/1.4 base block (the first 128 bytes of `blob`).
///
/// Returns `None` if `blob` is shorter than 128 bytes, does not start with the fixed EDID header,
/// or fails the 8-bit wrapping base-block checksum.
#[must_use]
pub(super) fn parse_edid(blob: &[u8]) -> Option<EdidInfo> {
    if blob.len() < EDID_BASE_BLOCK_LEN {
        return None;
    }
    let base = &blob[..EDID_BASE_BLOCK_LEN];
    if base[..8] != EDID_HEADER {
        return None;
    }
    let checksum = base.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    if checksum != 0 {
        return None;
    }

    let make = decode_pnp_id(u16::from_be_bytes([base[8], base[9]]));
    let product_code = u16::from_le_bytes([base[10], base[11]]);
    let numeric_serial = u32::from_le_bytes([base[12], base[13], base[14], base[15]]);

    let mut product_name: Option<String> = None;
    let mut serial_string: Option<String> = None;

    for i in 0..DESCRIPTOR_BLOCK_COUNT {
        let start = DESCRIPTOR_BLOCK_OFFSET + i * DESCRIPTOR_BLOCK_LEN;
        let desc = &base[start..start + DESCRIPTOR_BLOCK_LEN];
        // Display descriptors have pixel clock == 0 (bytes 0..2) and reserved byte 2 == 0.
        if desc[0] != 0 || desc[1] != 0 || desc[2] != 0 {
            continue;
        }
        match desc[3] {
            TAG_PRODUCT_NAME if product_name.is_none() => {
                product_name = decode_descriptor_text(&desc[5..18]);
            }
            TAG_SERIAL_NUMBER if serial_string.is_none() => {
                serial_string = decode_descriptor_text(&desc[5..18]);
            }
            _ => {}
        }
    }

    let model =
        product_name.or_else(|| (product_code != 0).then(|| format!("0x{product_code:04X}")));
    let serial_number =
        serial_string.or_else(|| (numeric_serial != 0).then(|| numeric_serial.to_string()));

    Some(EdidInfo {
        make,
        model,
        serial_number,
    })
}

/// Decode a 16-bit big-endian PNP ID into a 3-letter uppercase ASCII manufacturer code.
fn decode_pnp_id(raw: u16) -> Option<String> {
    // Bit 15 is reserved (0); bits 14..10, 9..5, 4..0 encode 1..=26 ('A'..='Z').
    if raw & 0x8000 != 0 {
        return None;
    }
    let c1 = ((raw >> 10) & 0x1F) as u8;
    let c2 = ((raw >> 5) & 0x1F) as u8;
    let c3 = (raw & 0x1F) as u8;
    if !(1..=26).contains(&c1) || !(1..=26).contains(&c2) || !(1..=26).contains(&c3) {
        return None;
    }
    let bytes = [b'A' + (c1 - 1), b'A' + (c2 - 1), b'A' + (c3 - 1)];
    String::from_utf8(bytes.to_vec()).ok()
}

/// Decode an EDID 13-byte ASCII descriptor string (`0x0A`-terminated, space-padded).
fn decode_descriptor_text(raw: &[u8]) -> Option<String> {
    let end = raw
        .iter()
        .position(|&b| b == 0x0A || b == 0x00)
        .unwrap_or(raw.len());
    let cleaned: String = raw[..end]
        .iter()
        .copied()
        .filter(|b| (0x20..=0x7E).contains(b))
        .map(char::from)
        .collect();
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_pnp(a: u8, b: u8, c: u8) -> [u8; 2] {
        let v1 = u16::from(a - b'A' + 1);
        let v2 = u16::from(b - b'A' + 1);
        let v3 = u16::from(c - b'A' + 1);
        ((v1 << 10) | (v2 << 5) | v3).to_be_bytes()
    }

    fn write_descriptor(edid: &mut [u8; 128], slot: usize, tag: u8, text: &str) {
        let start = DESCRIPTOR_BLOCK_OFFSET + slot * DESCRIPTOR_BLOCK_LEN;
        let desc = &mut edid[start..start + DESCRIPTOR_BLOCK_LEN];
        desc.fill(0x20);
        desc[0] = 0x00;
        desc[1] = 0x00;
        desc[2] = 0x00;
        desc[3] = tag;
        desc[4] = 0x00;
        let bytes = text.as_bytes();
        let len = bytes.len().min(13);
        desc[5..5 + len].copy_from_slice(&bytes[..len]);
        if len < 13 {
            desc[5 + len] = 0x0A;
        }
    }

    fn finalize_checksum(edid: &mut [u8; 128]) {
        edid[127] = 0;
        let sum = edid[..127].iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
        edid[127] = 0u8.wrapping_sub(sum);
    }

    fn build_valid_edid(
        pnp: [u8; 2],
        product_code: u16,
        numeric_serial: u32,
        product_name: Option<&str>,
        serial_string: Option<&str>,
    ) -> [u8; 128] {
        let mut edid = [0u8; 128];
        edid[..8].copy_from_slice(&EDID_HEADER);
        edid[8..10].copy_from_slice(&pnp);
        edid[10..12].copy_from_slice(&product_code.to_le_bytes());
        edid[12..16].copy_from_slice(&numeric_serial.to_le_bytes());
        // EDID 1.4 version bytes.
        edid[18] = 1;
        edid[19] = 4;
        // Put a dummy detailed timing descriptor in slot 0 (non-zero pixel clock).
        edid[DESCRIPTOR_BLOCK_OFFSET] = 0x02;
        edid[DESCRIPTOR_BLOCK_OFFSET + 1] = 0x3A;
        if let Some(name) = product_name {
            write_descriptor(&mut edid, 1, TAG_PRODUCT_NAME, name);
        }
        if let Some(serial) = serial_string {
            write_descriptor(&mut edid, 2, TAG_SERIAL_NUMBER, serial);
        }
        finalize_checksum(&mut edid);
        edid
    }

    #[test]
    fn parse_edid_valid_base_block_with_descriptors() {
        let edid = build_valid_edid(
            encode_pnp(b'D', b'E', b'L'),
            0x4261,
            0x1234_5678,
            Some("DELL U2723QE"),
            Some("CN0ABC12345"),
        );

        let info = parse_edid(&edid).expect("valid 128-byte EDID must parse");
        assert_eq!(info.make.as_deref(), Some("DEL"));
        assert_eq!(info.model.as_deref(), Some("DELL U2723QE"));
        assert_eq!(info.serial_number.as_deref(), Some("CN0ABC12345"));
    }

    #[test]
    fn parse_edid_accepts_extended_256_byte_blob() {
        let base = build_valid_edid(
            encode_pnp(b'G', b'S', b'M'),
            0x5B00,
            0,
            Some("LG ULTRAGEAR"),
            Some("304NTGY12345"),
        );
        let mut extended = Vec::with_capacity(256);
        extended.extend_from_slice(&base);
        extended.extend_from_slice(&[0u8; 128]);

        let info = parse_edid(&extended).expect("256-byte EDID with valid base block must parse");
        assert_eq!(info.make.as_deref(), Some("GSM"));
        assert_eq!(info.model.as_deref(), Some("LG ULTRAGEAR"));
        assert_eq!(info.serial_number.as_deref(), Some("304NTGY12345"));
    }

    #[test]
    fn parse_edid_falls_back_to_product_code_and_numeric_serial() {
        let edid = build_valid_edid(
            encode_pnp(b'S', b'A', b'M'),
            0x0E9F,
            987_654_321,
            None,
            None,
        );

        let info = parse_edid(&edid).expect("valid EDID without text descriptors must parse");
        assert_eq!(info.make.as_deref(), Some("SAM"));
        assert_eq!(info.model.as_deref(), Some("0x0E9F"));
        assert_eq!(info.serial_number.as_deref(), Some("987654321"));
    }

    #[test]
    fn parse_edid_zero_product_code_and_zero_serial_yield_none() {
        let edid = build_valid_edid(encode_pnp(b'L', b'E', b'N'), 0, 0, None, None);
        let info = parse_edid(&edid).expect("valid EDID must parse");
        assert_eq!(info.make.as_deref(), Some("LEN"));
        assert_eq!(info.model, None);
        assert_eq!(info.serial_number, None);
    }

    #[test]
    fn parse_edid_rejects_truncated_bad_header_and_bad_checksum() {
        let valid = build_valid_edid(
            encode_pnp(b'D', b'E', b'L'),
            0x1234,
            1,
            Some("TEST"),
            Some("SN1"),
        );

        // Truncated blob.
        assert_eq!(parse_edid(&valid[..127]), None);
        assert_eq!(parse_edid(&[]), None);

        // Bad header.
        let mut bad_header = valid;
        bad_header[0] = 0xAA;
        finalize_checksum(&mut bad_header);
        assert_eq!(parse_edid(&bad_header), None);

        // Bad checksum.
        let mut bad_checksum = valid;
        bad_checksum[127] = bad_checksum[127].wrapping_add(1);
        assert_eq!(parse_edid(&bad_checksum), None);
    }

    #[test]
    fn parse_edid_handles_invalid_pnp_gracefully() {
        // Reserved bit 15 set -> invalid PNP ID, should yield make=None rather than panicking.
        let edid = build_valid_edid([0x80, 0x00], 0x0042, 0, Some("Generic"), None);
        let info = parse_edid(&edid).expect("valid EDID with invalid PNP still parses");
        assert_eq!(info.make, None);
        assert_eq!(info.model.as_deref(), Some("Generic"));
        assert_eq!(info.serial_number, None);
    }
}
