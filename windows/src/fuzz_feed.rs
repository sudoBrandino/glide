//! Reads a fuzz input as a list of steps, for the targets that are state machines (`udp::fuzz`,
//! `away::fuzz`). The bytes decide everything, so an input that fails reproduces by itself, and a
//! coverage-guided fuzzer can drive the same targets.

/// Two keys for this run. No step depends on which they are, so an input still reproduces without them.
pub(crate) fn keys() -> &'static [[u8; 32]; 2] {
    static KEYS: std::sync::OnceLock<[[u8; 32]; 2]> = std::sync::OnceLock::new();
    KEYS.get_or_init(|| [crate::handshake::random32(), crate::handshake::random32()])
}

/// Gives zeros once the input is used up; `more` says when.
pub(crate) struct Feed<'a>(pub &'a [u8]);

impl<'a> Feed<'a> {
    pub fn more(&self) -> bool {
        !self.0.is_empty()
    }
    pub fn take(&mut self, n: usize) -> &'a [u8] {
        let (a, b) = self.0.split_at(n.min(self.0.len()));
        self.0 = b;
        a
    }
    fn array<const N: usize>(&mut self) -> [u8; N] {
        let mut b = [0; N];
        let got = self.take(N);
        b[..got.len()].copy_from_slice(got);
        b
    }
    pub fn u8(&mut self) -> u8 {
        self.array::<1>()[0]
    }
    pub fn u16(&mut self) -> u16 {
        u16::from_le_bytes(self.array())
    }
    pub fn u32(&mut self) -> u32 {
        u32::from_le_bytes(self.array())
    }
    pub fn u64(&mut self) -> u64 {
        u64::from_le_bytes(self.array())
    }
    /// Mostly small, sometimes at the edges of 32 and 64 bits.
    pub fn number(&mut self) -> u64 {
        match self.u8() {
            n @ 0..=199 => n.into(),
            200..=229 => self.u16().into(),
            230..=244 => self.u32().into(),
            245..=249 => u64::from(u32::MAX) - u64::from(self.u8()),
            _ => self.u64(),
        }
    }
    /// How far a clock or a counter goes on: an hour of microseconds at most, so that none overflows here.
    pub fn span(&mut self) -> u64 {
        self.number().saturating_mul(100) % 3_600_000_000
    }
    /// A length byte and so many bytes.
    pub fn piece(&mut self) -> &'a [u8] {
        let n = self.u8().into();
        self.take(n)
    }
}
