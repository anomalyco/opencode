//! Pure structural stamp DTOs and FNV-1a string hashing used by `tick_cadence`.

#![forbid(unsafe_code)]

/// O(1) untracked structural stamp that escalates `PollMode::Quiet` immediately to `Full` on any
/// navigation, input-mutated surface, popup, focus, or session lifecycle change (excluding pure
/// streaming text deltas and spinner/cursor frames).
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct QuietStamp {
    pub cells: [u64; 12],
    pub slots: [u64; 11],
    pub epochs: [u64; 5],
    pub flags: u8,
}

/// FNV-1a hash of an optional identifier string, mapping `None` to `0` and any `Some` to an odd
/// non-zero value.
#[inline]
pub fn str_hash(s: Option<&str>) -> u64 {
    let Some(s) = s else { return 0 };
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
    }
    h | 1
}

/// Untracked O(1) stamp for `composer_input.commands` (`Slash::poll_commands`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SlashPollStamp {
    pub route: u64,
    pub tabs: u64,
    pub default_dir: u64,
    pub source: (u64, u64),
    pub checkout: u64,
    pub sessions: (u64, u64),
    pub add_menu: u64,
    pub slash_open: bool,
}
