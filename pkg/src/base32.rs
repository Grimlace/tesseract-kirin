//! The store's base-32 (Nix's alphabet: no `e`, `o`, `u`, `t`, so names
//! don't spell words), for short, path-safe hashes.

const ALPHABET: &[u8; 32] = b"0123456789abcdfghijklmnpqrsvwxyz";

/// `bytes` in base 32, 5 bits per character.
pub fn encode(bytes: &[u8]) -> String {
    let bits = bytes.len() * 8;
    let mut out = String::with_capacity(bits.div_ceil(5));
    for i in 0..bits.div_ceil(5) {
        let mut v = 0u8;
        for b in 0..5 {
            let bit = i * 5 + b;
            if bit < bits && bytes[bit / 8] & (0x80 >> (bit % 8)) != 0 {
                v |= 0x10 >> b;
            }
        }
        out.push(ALPHABET[v as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn twenty_bytes_are_thirty_two_characters() {
        assert_eq!(encode(&[0; 20]), "0".repeat(32));
        assert_eq!(encode(&[0xff; 20]), "z".repeat(32));
        assert_eq!(encode(&[0x80]), "h0"); // 10000 is 16
    }
}
