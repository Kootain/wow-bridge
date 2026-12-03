//! Checksums matching `docs/PROTOCOL.md` Section 1 and `addon/WowBridge/CRC.lua`.

/// CRC8-SMBUS (poly 0x07, init 0x00, no reflect, xorout 0x00).
pub fn crc8_smbus(data: &[u8]) -> u8 {
    let mut crc: u8 = 0;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            if (crc & 0x80) != 0 {
                crc = (crc << 1) ^ 0x07;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

/// CRC16-CCITT-FALSE (poly 0x1021, init 0xFFFF, no reflect, xorout 0x0000).
pub fn crc16_ccitt(data: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &b in data {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

/// Format CRC16 as 4 lowercase hex digits (`#%04x` without `#`).
pub fn crc16_hex(data: &[u8]) -> String {
    format!("{:04x}", crc16_ccitt(data))
}

/// Standard IEEE CRC32 (reflected poly 0xEDB88320, init 0xFFFFFFFF, xorout 0xFFFFFFFF).
pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    crc ^ 0xFFFF_FFFF
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_check_values() {
        assert_eq!(crc8_smbus(b"123456789"), 0xF4);
        assert_eq!(crc16_ccitt(b"123456789"), 0x29B1);
        assert_eq!(crc16_hex(b"123456789"), "29b1");
        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
    }
}
