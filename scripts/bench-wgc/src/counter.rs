pub fn counter(row: &[u8]) -> Option<u16> {
    let a = row.iter().position(|&v| v >= 128)?;
    let b = row.iter().rposition(|&v| v >= 128)? + 1;
    if b - a < row.len() / 2 {
        return None;
    }
    let mut gray = 0u16;
    for cell in 0..16 {
        let sample = row[a + (cell * 2 + 1) * (b - a) / 32];
        if (90..160).contains(&sample) {
            return None;
        }
        gray |= u16::from(sample >= 160) << cell;
    }
    if gray & 0xc003 != 0x8001 {
        return None;
    }
    let mut n = (gray >> 2) & 4095;
    for shift in [1, 2, 4, 8] {
        n ^= n >> shift;
    }
    Some(n)
}

#[test]
fn reads_scaled_padded_counter() {
    for n in 0..4096u16 {
        let bits = 0x8001 | ((n ^ (n >> 1)) << 2);
        let mut row = [30u8; 200];
        for x in 0..160 {
            if bits & (1 << (x / 10)) != 0 {
                row[x + 20] = 200;
            }
        }
        assert_eq!(counter(&row), Some(n));
    }
    assert_eq!(counter(&[0; 200]), None);
}
