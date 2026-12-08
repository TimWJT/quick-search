//! Compact metadata columns for [`Index`](crate::index::Index).
//!
//! - [`DateCol`]: one `u32` per entry, seconds since 1970-01-01 UTC (1970–2106). `0` means
//!   unknown; a known date before 1970 (or in its first second) is stored as `1`. Reads give
//!   back a Windows FILETIME, so nothing outside the index sees the change.
//! - [`SizeCol`]: 5 bytes per entry (`u32` low + `u8` high), exact up to 1 TiB − 1; larger
//!   sizes clamp there.

/// FILETIME of 1970-01-01 00:00:00 UTC.
pub const UNIX_EPOCH_FT: u64 = 116_444_736_000_000_000;
/// FILETIME ticks per second.
pub const TICKS: u64 = 10_000_000;
/// Largest size a [`SizeCol`] holds exactly.
pub const SIZE_MAX: u64 = (1 << 40) - 1;

/// FILETIME → stored seconds (see the module docs).
#[inline]
pub fn ft_to_secs(ft: u64) -> u32 {
    if ft == 0 {
        0
    } else if ft < UNIX_EPOCH_FT + TICKS {
        1
    } else {
        ((ft - UNIX_EPOCH_FT) / TICKS).min(u32::MAX as u64) as u32
    }
}

/// Stored seconds → FILETIME (`0` stays `0`, unknown).
#[inline]
pub fn secs_to_ft(s: u32) -> u64 {
    if s == 0 { 0 } else { UNIX_EPOCH_FT + s as u64 * TICKS }
}

/// The smallest stored value whose FILETIME is `>= lo`. Not clamped to `u32`: a bound past 2106
/// stays past every stored value.
pub fn secs_lo(lo: u64) -> u64 {
    if lo == 0 {
        0
    } else if lo <= UNIX_EPOCH_FT + TICKS {
        1
    } else {
        (lo - UNIX_EPOCH_FT).div_ceil(TICKS)
    }
}

/// The largest stored value whose FILETIME is `<= hi`.
pub fn secs_hi(hi: u64) -> u64 {
    if hi < UNIX_EPOCH_FT + TICKS { 0 } else { (hi - UNIX_EPOCH_FT) / TICKS }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DateCol(pub(crate) Vec<u32>);

impl DateCol {
    pub fn zeros(n: usize) -> Self {
        DateCol(vec![0; n])
    }
    /// The FILETIME of entry `i`.
    #[inline]
    pub fn get(&self, i: usize) -> u64 {
        secs_to_ft(self.0[i])
    }
    /// The stored seconds of entry `i` (for filters and sorts).
    #[inline]
    pub fn raw(&self, i: usize) -> u32 {
        self.0[i]
    }
    /// Sets entry `i` from a FILETIME; true if the stored value changed.
    #[inline]
    pub fn set(&mut self, i: usize, ft: u64) -> bool {
        let s = ft_to_secs(ft);
        let changed = self.0[i] != s;
        self.0[i] = s;
        changed
    }
    #[inline]
    pub fn push(&mut self, ft: u64) {
        self.0.push(ft_to_secs(ft));
    }
    pub fn reserve(&mut self, n: usize) {
        self.0.reserve(n);
    }
    pub fn reserve_exact(&mut self, n: usize) {
        self.0.reserve_exact(n);
    }
    pub fn truncate(&mut self, n: usize) {
        self.0.truncate(n);
    }
    /// A new column holding the entries `order` lists, in that order.
    pub fn permuted<'a>(&self, order: impl Iterator<Item = &'a u32>) -> Self {
        DateCol(order.map(|&o| self.0[o as usize]).collect())
    }
    pub fn bytes(&self) -> usize {
        self.0.capacity() * 4
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SizeCol {
    pub(crate) lo: Vec<u32>,
    pub(crate) hi: Vec<u8>,
}

impl SizeCol {
    pub fn zeros(n: usize) -> Self {
        SizeCol { lo: vec![0; n], hi: vec![0; n] }
    }
    #[inline]
    pub fn get(&self, i: usize) -> u64 {
        (self.hi[i] as u64) << 32 | self.lo[i] as u64
    }
    #[inline]
    fn split(v: u64) -> (u32, u8) {
        let v = v.min(SIZE_MAX);
        (v as u32, (v >> 32) as u8)
    }
    /// True if the stored value changed.
    #[inline]
    pub fn set(&mut self, i: usize, v: u64) -> bool {
        let (lo, hi) = Self::split(v);
        let changed = self.lo[i] != lo || self.hi[i] != hi;
        self.lo[i] = lo;
        self.hi[i] = hi;
        changed
    }
    #[inline]
    pub fn push(&mut self, v: u64) {
        let (lo, hi) = Self::split(v);
        self.lo.push(lo);
        self.hi.push(hi);
    }
    pub fn reserve(&mut self, n: usize) {
        self.lo.reserve(n);
        self.hi.reserve(n);
    }
    pub fn reserve_exact(&mut self, n: usize) {
        self.lo.reserve_exact(n);
        self.hi.reserve_exact(n);
    }
    pub fn truncate(&mut self, n: usize) {
        self.lo.truncate(n);
        self.hi.truncate(n);
    }
    pub fn permuted<'a>(&self, order: impl Iterator<Item = &'a u32> + Clone) -> Self {
        SizeCol { lo: order.clone().map(|&o| self.lo[o as usize]).collect(), hi: order.map(|&o| self.hi[o as usize]).collect() }
    }
    pub fn bytes(&self) -> usize {
        self.lo.capacity() * 4 + self.hi.capacity()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const Y2026: u64 = UNIX_EPOCH_FT + 1_780_000_000 * TICKS;

    #[test]
    fn dates_round_trip() {
        assert_eq!(ft_to_secs(0), 0);
        assert_eq!(secs_to_ft(0), 0, "unknown stays unknown, not 1970");
        assert_eq!(ft_to_secs(1), 1, "a known pre-1970 date clamps to 1");
        assert_eq!(ft_to_secs(UNIX_EPOCH_FT), 1);
        assert_eq!(ft_to_secs(UNIX_EPOCH_FT + TICKS), 1);
        assert_eq!(secs_to_ft(ft_to_secs(Y2026)), Y2026);
        assert_eq!(secs_to_ft(ft_to_secs(Y2026 + 9_999_999)), Y2026, "sub-second part dropped");
        assert_eq!(ft_to_secs(u64::MAX), u32::MAX, "after 2106 clamps");
    }

    #[test]
    fn date_bounds() {
        // A day's range [start, end - 1 tick] keeps a file at 23:59:59.9 and drops the next second.
        let start = Y2026;
        let end = start + 86_400 * TICKS - 1;
        let (lo, hi) = (secs_lo(start), secs_hi(end));
        let late = ft_to_secs(end - 1_000_000) as u64;
        let next = ft_to_secs(end + 1) as u64;
        assert!(late >= lo && late <= hi);
        assert!(next > hi);
        // Past 2106: nothing matches, not even a value clamped to u32::MAX.
        assert!(secs_lo(u64::MAX - 1) > u32::MAX as u64);
        // An open lower bound still includes unknown (0), as before.
        assert_eq!(secs_lo(0), 0);
        assert_eq!(secs_hi(0), 0);
    }

    #[test]
    fn sizes() {
        let mut c = SizeCol::default();
        for v in [0, (1 << 32) - 1, 1 << 32, 300 << 30, SIZE_MAX, SIZE_MAX + 1, u64::MAX] {
            c.push(v);
        }
        let got: Vec<u64> = (0..c.lo.len()).map(|i| c.get(i)).collect();
        assert_eq!(got, [0, (1 << 32) - 1, 1 << 32, 300 << 30, SIZE_MAX, SIZE_MAX, SIZE_MAX]);
        assert!(!c.set(2, 1 << 32));
        assert!(c.set(2, 5));
        assert_eq!(c.get(2), 5);
    }
}
