//! Capacity accounting: the hoster's promise to *know when it is full*.

use argus_core::{ArgusError, Result};

/// Tracks used/free space and gates writes.
#[derive(Clone, Debug)]
pub struct CapacityGuard {
    capacity: u64,
    reserve: u64,
    used: u64,
}

impl CapacityGuard {
    /// Create a guard with a hard capacity and a safety reserve.
    ///
    /// `capacity == 0` means unlimited (the reserve is then ignored).
    #[must_use]
    pub const fn new(capacity: u64, reserve: u64) -> Self {
        Self {
            capacity,
            reserve,
            used: 0,
        }
    }

    /// Bytes currently used.
    #[must_use]
    pub const fn used(&self) -> u64 {
        self.used
    }

    /// Free bytes available for new data (`u64::MAX` when unlimited).
    #[must_use]
    pub fn available(&self) -> u64 {
        if self.capacity == 0 {
            return u64::MAX;
        }
        self.capacity
            .saturating_sub(self.reserve)
            .saturating_sub(self.used)
    }

    /// Whether the node is effectively full (out of useful space).
    #[must_use]
    pub fn is_full(&self) -> bool {
        self.available() == 0
    }

    /// Admit `bytes` of new data or fail with [`ArgusError::CapacityExceeded`].
    ///
    /// This is the exact failure the whitepaper calls "a hoster shall throw an
    /// error if there's not enough space" — a full hoster stops accepting and
    /// its routing weight decays until it is no longer selected.
    pub fn admit(&mut self, bytes: u64) -> Result<()> {
        let available = self.available();
        if bytes > available {
            return Err(ArgusError::CapacityExceeded {
                needed: bytes,
                available,
            });
        }
        self.used = self.used.saturating_add(bytes);
        Ok(())
    }

    /// Release `bytes` when data is evicted or deleted.
    pub fn release(&mut self, bytes: u64) {
        self.used = self.used.saturating_sub(bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_when_full() {
        let mut guard = CapacityGuard::new(100, 10);
        guard.admit(90).unwrap(); // capacity - reserve = 90
        assert!(guard.is_full());
        assert!(matches!(
            guard.admit(1),
            Err(ArgusError::CapacityExceeded { .. })
        ));
    }

    #[test]
    fn unlimited_never_refuses() {
        let mut guard = CapacityGuard::new(0, 0);
        guard.admit(u64::MAX / 2).unwrap();
    }
}
