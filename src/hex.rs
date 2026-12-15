//! Intel HEX writer and reader.
//!
//! PIC program memory is word-addressed (14-bit words) but Intel HEX
//! is byte-addressed, so word address N lives at byte address 2*N and
//! each word is stored little-endian. The configuration word sits at
//! word address 0x2007, i.e. byte address 0x400E.

/// Two's-complement checksum of a record's bytes (count, address,
/// type and data). The full record, checksum included, sums to 0.
pub fn checksum(bytes: &[u8]) -> u8 {
    let sum: u8 = bytes.iter().fold(0u8, |acc, b| acc.wrapping_add(*b));
    (!sum).wrapping_add(1)
}

fn record(address: u16, record_type: u8, data: &[u8]) -> String {
    let mut bytes = Vec::with_capacity(data.len() + 4);
    bytes.push(data.len() as u8);
    bytes.push((address >> 8) as u8);
    bytes.push((address & 0xFF) as u8);
    bytes.push(record_type);
    bytes.extend_from_slice(data);
    let check = checksum(&bytes);
    let mut line = String::from(":");
    for byte in &bytes {
        line.push_str(&format!("{byte:02X}"));
    }
    line.push_str(&format!("{check:02X}"));
    line
}

/// Build a complete Intel HEX file: program words from address 0,
/// then the configuration word, then the end-of-file record.
pub fn to_intel_hex(words: &[u16], config_word: u16) -> String {
    let mut out = String::new();
    // 8 words (16 bytes) per data record, the usual convention.
    for (chunk_index, chunk) in words.chunks(8).enumerate() {
        let byte_address = (chunk_index * 16) as u16;
        let mut data = Vec::with_capacity(chunk.len() * 2);
        for word in chunk {
            data.push((word & 0xFF) as u8);
            data.push((word >> 8) as u8);
        }
        out.push_str(&record(byte_address, 0x00, &data));
        out.push('\n');
    }
    // Configuration word at word address 0x2007 -> byte address 0x400E.
    let config_data = [(config_word & 0xFF) as u8, (config_word >> 8) as u8];
    out.push_str(&record(0x400E, 0x00, &config_data));
    out.push('\n');
    // End of file.
    out.push_str(":00000001FF\n");
    out
}

/// Parse an Intel HEX file back into (byte_address, data) records,
/// verifying every checksum. Used by the tests (and handy for tools).
pub fn parse_intel_hex(text: &str) -> Result<Vec<(u16, Vec<u8>)>, String> {
    let mut records = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let hex = line
            .strip_prefix(':')
            .ok_or_else(|| format!("hex line {}: missing ':'", index + 1))?;
        if hex.len() % 2 != 0 {
            return Err(format!("hex line {}: odd number of hex digits", index + 1));
        }
        let mut bytes = Vec::with_capacity(hex.len() / 2);
        let mut chars = hex.chars();
        while let (Some(hi), Some(lo)) = (chars.next(), chars.next()) {
            let value = u8::from_str_radix(&format!("{hi}{lo}"), 16)
                .map_err(|_| format!("hex line {}: invalid hex digit", index + 1))?;
            bytes.push(value);
        }
        if bytes.len() < 5 {
            return Err(format!("hex line {}: record too short", index + 1));
        }
        let total: u8 = bytes.iter().fold(0u8, |acc, b| acc.wrapping_add(*b));
        if total != 0 {
            return Err(format!("hex line {}: checksum mismatch", index + 1));
        }
        let count = bytes[0] as usize;
        if bytes.len() != count + 5 {
            return Err(format!("hex line {}: byte count mismatch", index + 1));
        }
        let address = ((bytes[1] as u16) << 8) | bytes[2] as u16;
        let record_type = bytes[3];
        if record_type == 0x00 {
            records.push((address, bytes[4..4 + count].to_vec()));
        }
    }
    Ok(records)
}
