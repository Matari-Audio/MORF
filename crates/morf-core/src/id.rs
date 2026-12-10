//! Zero-allocation compile-time widget identity hashing.

/// Compile-time FNV-1a 64-bit hash for zero-alloc widget IDs.
#[inline]
pub const fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        i += 1;
    }
    hash
}

/// Stable, zero-allocation 64-bit widget identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct WidgetId(pub u64);

impl WidgetId {
    /// Hash a static string at compile time.
    #[inline]
    pub const fn of(name: &str) -> Self {
        Self(fnv1a_64(name.as_bytes()))
    }

    /// Derive a child slot ID with zero heap allocation.
    #[inline]
    pub const fn slot(self, index: u64) -> Self {
        let mixed = self.0 ^ index.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        Self(mixed.wrapping_mul(0xbf58_476d_1ce4_e5b9))
    }

    /// Derive a named sub-field ID with zero heap allocation.
    #[inline]
    pub const fn field(self, name: &str) -> Self {
        Self(self.0 ^ fnv1a_64(name.as_bytes()).wrapping_mul(0x94d0_49bb_1331_11eb))
    }
}
