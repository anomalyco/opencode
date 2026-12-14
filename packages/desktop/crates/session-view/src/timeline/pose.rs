//! Retained `PoseOnly` layer identity, threshold constants, and session-scoped sticky-disclosure
//! detection for the session timeline (`rune#6503`).

use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use rune::present::RetainedLayerId;

use opencode_kit::model::{Message, Part, Transcript};

use super::lru::{OwnedSessionKey, SessionKey, SessionLru};
use crate::TimelineHost;
use crate::detail::Category;
use crate::disclosure::{Disclosure, Disclosures};
use crate::palette::Pal;
use crate::timeline::{RowContent, TurnRowKind};
use crate::turns;

/// Distance from the timeline's top edge (points) at which older history pages begin loading
/// (`El::on_near_top_if`), matching `apps/desktop/src/session/pages/mod.rs`.
pub const NEAR_TOP_PT: f32 = 200.0;

#[derive(Clone, Copy, PartialEq, Eq)]
struct StickyStamp {
    transcript_ver: u64,
    projection_gen: u64,
    expanded_stamp: (u64, u64),
    expanded_touched_hash: u64,
    defaults: u8,
}

thread_local! {
    static STICKY_CACHE: RefCell<SessionLru<OwnedSessionKey, (StickyStamp, bool), 16>> =
        RefCell::new(SessionLru::new());
}

/// Computes a non-zero [`RetainedLayerId`] (`(owner32 << 32) | gen32`) for the session timeline
/// using `owner_slot = 0` (`(window_id.max(1) & 0x1FFF_FFFF) << 3`, disjoint from `features/panels`
/// launcher slots `1..=3` and `features/files` preview slots `4..=7`).
///
/// The lower 32-bit generation rotates whenever session identity, palette/theme, forced-colors
/// mode, locale, text direction, or backing scale changes so stale GPU captures are never replayed.
pub fn pose_layer_id(window_id: u32, session: &str, p: &Pal, scale: f32) -> RetainedLayerId {
    let mut h = DefaultHasher::new();
    (
        "timeline",
        session,
        (p.theme, p.generation, p.dark, p.forced),
        opencode_i18n::locale().id(),
        opencode_i18n::direction() == opencode_i18n::Direction::Rtl,
        scale.to_bits(),
    )
        .hash(&mut h);
    let raw = h.finish();
    let gen32 = ((raw as u32) ^ ((raw >> 32) as u32)).max(1);
    let owner32 = (window_id.max(1) & 0x1FFF_FFFF) << 3;
    RetainedLayerId((u64::from(owner32) << 32) | u64::from(gen32))
}

#[inline]
fn disclosure_open_or_shutting(state: Option<Disclosure>, default_open: bool) -> bool {
    match state {
        Some(d) => d.open() || matches!(d, Disclosure::Shutting { .. }),
        None => default_open,
    }
}

#[inline]
fn is_sticky_open_or_shutting(expanded: &Disclosures, key: &str, default_open: bool) -> bool {
    if expanded.none_touched() {
        return default_open;
    }
    disclosure_open_or_shutting(expanded.get(key), default_open)
}

fn format_anchor_key(buf: &mut [u8; 16], mut anchor: u32) -> &str {
    let mut end = buf.len();
    loop {
        end -= 1;
        buf[end] = b'0' + (anchor % 10) as u8;
        anchor /= 10;
        if anchor == 0 {
            break;
        }
    }
    end -= 2;
    buf[end] = b'r';
    buf[end + 1] = b'-';
    std::str::from_utf8(&buf[end..]).unwrap_or("")
}

#[inline]
fn is_anchor_sticky_open_or_shutting(
    expanded: &Disclosures,
    anchor: u32,
    default_open: bool,
) -> bool {
    if expanded.none_touched() {
        return default_open;
    }
    let mut buf = [0u8; 16];
    disclosure_open_or_shutting(expanded.get(format_anchor_key(&mut buf, anchor)), default_open)
}

fn has_open_file_subkey(expanded: &Disclosures, row_key: &str) -> bool {
    expanded
        .iter()
        .any(|k| k.strip_prefix(row_key).is_some_and(|rest| rest.starts_with(":file:")))
}

fn tail_has_reasoning(t: &Transcript, anchor: u32) -> bool {
    t.messages.get(anchor as usize..).is_some_and(|tail| {
        tail.iter().any(|m| {
            matches!(
                m,
                Message::Assistant(a)
                    if a.parts.iter().any(|p| matches!(p, Part::Reasoning { text, .. } if !text.is_blank()))
            )
        })
    })
}

fn touched_hash(expanded: &Disclosures) -> u64 {
    if expanded.none_touched() {
        return 0;
    }
    expanded.touched().fold(0u64, |sum, (key, open)| {
        let mut h = DefaultHasher::new();
        (key, open).hash(&mut h);
        sum.wrapping_add(h.finish())
    })
}

/// Whether session `id`'s currently projected timeline contains any open or shutting sticky
/// disclosure (matching the exact rows that attach `.sticky_top(...)` in `turns::view`,
/// `style::reasoning_at`, `timeline::tail`, `compaction`, and `tools::files`), including
/// default-open Thinking/Edit disclosures and excluding unrelated sessions or non-sticky keys.
pub(crate) fn has_sticky_disclosure<S: TimelineHost>(s: &S, id: &str) -> bool {
    let detail = s.timeline_detail();
    let thinking_open = detail.expanded(Category::Thinking);
    let edit_open = detail.expanded(Category::Edit);
    let expanded = s.expanded();
    let any_shutting = expanded.any_shutting_matching(|_| true);
    if !thinking_open
        && !edit_open
        && (expanded.none_touched() || (!any_shutting && expanded.iter().next().is_none()))
    {
        return false;
    }
    let defaults = u8::from(thinking_open) | (u8::from(edit_open) << 1);
    s.with_transcript(id, |t| {
        let specs = super::rows(s, t);
        let cache_stamp = (!any_shutting)
            .then(|| s.transcript_version(id))
            .flatten()
            .map(|transcript_ver| StickyStamp {
                transcript_ver,
                projection_gen: specs.generation,
                expanded_stamp: expanded.session_stamp(id),
                expanded_touched_hash: touched_hash(expanded),
                defaults,
            });
        let source_id = s.transcript_source_id();
        if let Some(stamp) = cache_stamp {
            let lookup = (source_id, id);
            if let Some((cached, result)) =
                STICKY_CACHE.with_borrow(|m| m.get(&lookup as &dyn SessionKey).copied())
                && cached == stamp
            {
                return result;
            }
        }
        let has_any_file_subkey =
            !expanded.none_touched() && expanded.iter().any(|k| k.contains(":file:"));
        let result = specs.iter().any(|r| match &r.content {
            RowContent::Turn { detail: tr, .. } => match &tr.kind {
                TurnRowKind::Group { fold, .. } | TurnRowKind::Fallback { fold } => {
                    let key = fold.as_deref().unwrap_or(&r.key);
                    is_sticky_open_or_shutting(expanded, key, key.starts_with("r-") && thinking_open)
                }
                TurnRowKind::Thought { .. } => {
                    is_sticky_open_or_shutting(expanded, &r.key, thinking_open)
                }
                TurnRowKind::Calls { kind: turns::Calls::Files, .. } => {
                    edit_open || (has_any_file_subkey && has_open_file_subkey(expanded, &r.key))
                }
                _ => false,
            },
            RowContent::TurnDiff { .. } => {
                has_any_file_subkey && has_open_file_subkey(expanded, &r.key)
            }
            RowContent::TurnTail { anchor, .. } => {
                is_anchor_sticky_open_or_shutting(expanded, *anchor, thinking_open)
                    && tail_has_reasoning(t, *anchor)
            }
            RowContent::Compaction { .. } => {
                !expanded.none_touched()
                    && (is_sticky_open_or_shutting(expanded, &r.key, false)
                        || disclosure_open_or_shutting(expanded.get_prefixed(&r.key, "-quiet"), false))
            }
            _ => false,
        });
        if let Some(stamp) = cache_stamp {
            STICKY_CACHE.with_borrow_mut(|m| {
                m.insert_or_evict(OwnedSessionKey(source_id, id.to_owned()), (stamp, result));
            });
        }
        result
    })
    .unwrap_or(false)
}
