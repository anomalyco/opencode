use std::cmp::Ordering;
use std::fmt;

use crate::model::{AssistantCold, Tokens};

/// Compact optional epoch-millisecond timestamp (`6 B`, align `1`, unsigned 48-bit epoch ms).
///
/// `[0xFF; 6]` is the `NONE` sentinel, giving exact 1 ms precision through year `10,889 AD`
/// (`0..=0xFFFF_FFFF_FFFE`). Negative inputs saturate to `0`; inputs above `MAX_MS` saturate to
/// `MAX_MS`. `NONE` orders strictly below every `Some(ms)`, matching `Option<i64>::cmp`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct OptTimestamp([u8; 6]);

impl OptTimestamp {
    pub const NONE: Self = Self([0xFF; 6]);
    const MAX_MS: u64 = (1u64 << 48) - 2;

    #[inline]
    pub const fn some(ms: i64) -> Self {
        let v = if ms <= 0 {
            0
        } else if (ms as u64) > Self::MAX_MS {
            Self::MAX_MS
        } else {
            ms as u64
        };
        let b = v.to_le_bytes();
        Self([b[0], b[1], b[2], b[3], b[4], b[5]])
    }

    #[inline]
    pub const fn from_option(v: Option<i64>) -> Self {
        match v {
            Some(ms) => Self::some(ms),
            None => Self::NONE,
        }
    }

    #[inline]
    pub const fn get(self) -> Option<i64> {
        if self.is_none() {
            None
        } else {
            let b = self.0;
            let v = u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], 0, 0]);
            Some(v as i64)
        }
    }

    #[inline]
    pub const fn is_none(self) -> bool {
        self.0[0] == 0xFF
            && self.0[1] == 0xFF
            && self.0[2] == 0xFF
            && self.0[3] == 0xFF
            && self.0[4] == 0xFF
            && self.0[5] == 0xFF
    }

    #[inline]
    pub const fn is_some(self) -> bool {
        !self.is_none()
    }

    #[inline]
    pub const fn unwrap_or(self, default: i64) -> i64 {
        match self.get() {
            Some(v) => v,
            None => default,
        }
    }

    #[inline]
    pub fn is_some_and(self, f: impl FnOnce(i64) -> bool) -> bool {
        self.get().is_some_and(f)
    }

    #[inline]
    pub fn is_none_or(self, f: impl FnOnce(i64) -> bool) -> bool {
        self.get().is_none_or(f)
    }

    #[inline]
    pub fn or(self, other: Option<i64>) -> Option<i64> {
        self.get().or(other)
    }

    #[inline]
    pub fn filter(self, f: impl FnOnce(&i64) -> bool) -> Option<i64> {
        self.get().filter(f)
    }
}

impl fmt::Debug for OptTimestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("OptTimestamp").field(&self.get()).finish()
    }
}

impl PartialOrd for OptTimestamp {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for OptTimestamp {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        self.get().cmp(&other.get())
    }
}

impl Default for OptTimestamp {
    #[inline]
    fn default() -> Self {
        Self::NONE
    }
}

impl From<Option<i64>> for OptTimestamp {
    #[inline]
    fn from(v: Option<i64>) -> Self {
        Self::from_option(v)
    }
}

impl From<OptTimestamp> for Option<i64> {
    #[inline]
    fn from(v: OptTimestamp) -> Self {
        v.get()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
enum TokensState {
    #[default]
    Empty = 0,
    Inline = 1,
    Overflow = 2,
}

/// Inline 32-bit step token counters (`24 B` vs `48 B` for `Option<Tokens>`).
///
/// Any counter exceeding `u32::MAX` spills losslessly to [`AssistantCold::tokens_overflow`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PackedTokens {
    input: u32,
    output: u32,
    cache_read: u32,
    cache_write: u32,
    reasoning: u32,
    state: TokensState,
}

impl PackedTokens {
    #[inline]
    pub const fn is_some(self) -> bool {
        !matches!(self.state, TokensState::Empty)
    }

    #[inline]
    pub(in crate::model) fn get(self, cold: Option<&AssistantCold>) -> Option<Tokens> {
        match self.state {
            TokensState::Empty => None,
            TokensState::Inline => Some(Tokens {
                input: u64::from(self.input),
                output: u64::from(self.output),
                cache_read: u64::from(self.cache_read),
                cache_write: u64::from(self.cache_write),
                reasoning: u64::from(self.reasoning),
            }),
            TokensState::Overflow => cold.and_then(|c| c.tokens_overflow),
        }
    }

    #[inline]
    pub(in crate::model) fn try_inline(t: Tokens) -> Option<Self> {
        Some(Self {
            input: u32::try_from(t.input).ok()?,
            output: u32::try_from(t.output).ok()?,
            cache_read: u32::try_from(t.cache_read).ok()?,
            cache_write: u32::try_from(t.cache_write).ok()?,
            reasoning: u32::try_from(t.reasoning).ok()?,
            state: TokensState::Inline,
        })
    }

    #[inline]
    pub(in crate::model) const fn overflow() -> Self {
        Self { input: 0, output: 0, cache_read: 0, cache_write: 0, reasoning: 0, state: TokensState::Overflow }
    }

    pub(in crate::model) fn pack_with_cold(tokens: Option<Tokens>, cold: &mut AssistantCold) -> Self {
        match tokens {
            None => {
                cold.tokens_overflow = None;
                Self::default()
            }
            Some(t) => match Self::try_inline(t) {
                Some(packed) => {
                    cold.tokens_overflow = None;
                    packed
                }
                None => {
                    cold.tokens_overflow = Some(t);
                    Self::overflow()
                }
            },
        }
    }
}

const _: () = {
    assert!(size_of::<OptTimestamp>() == 6);
    assert!(std::mem::align_of::<OptTimestamp>() == 1);
};

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<PackedTokens>() == 24);
};
