//! Stable non-cryptographic identities: byte-wise FNV-1a for saved scans and builder routing,
//! and the existing word-wise variant for APFS clone tokens. Never use these as authentication.

pub(crate) struct Fnv(u64);

impl Fnv {
    pub fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    #[inline]
    pub fn word(&mut self, value: u64) {
        self.0 = (self.0 ^ value).wrapping_mul(0x0100_0000_01b3);
    }

    pub fn update(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.word(u64::from(byte));
        }
    }

    pub fn finish(&self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::Fnv;

    /// Published FNV-1a vectors keep the saved format and routing byte-for-byte stable.
    #[test]
    fn byte_hashes_keep_their_known_values_across_updates() {
        for (bytes, expected) in [
            (b"".as_slice(), 0xcbf2_9ce4_8422_2325),
            (b"a", 0xaf63_dc4c_8601_ec8c),
            (b"foobar", 0x8594_4171_f739_67e8),
            (b"hello", 0xa430_d846_80aa_bd0b),
        ] {
            for chunk_size in 1..=bytes.len().max(1) {
                let mut hash = Fnv::new();
                for chunk in bytes.chunks(chunk_size) {
                    hash.update(chunk);
                }
                assert_eq!(hash.finish(), expected);
            }
        }
    }
}
