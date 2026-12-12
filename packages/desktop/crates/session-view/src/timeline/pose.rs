//! Retained `PoseOnly` layer identity, threshold constants, and session-scoped sticky-disclosure
//! detection for the session timeline (`rune#6503`).

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use rune::present::RetainedLayerId;

use opencode_kit::model::{Message, Part};

use crate::TimelineHost;
use crate::detail::Category;
use crate::disclosure::Disclosure;
use crate::palette::Pal;
use crate::timeline::{RowContent, TurnRowKind};
use crate::turns;

/// Distance from the timeline's top edge (points) at which older history pages begin loading
/// (`El::on_near_top_if`), matching `apps/desktop/src/session/pages/mod.rs`.
pub const NEAR_TOP_PT: f32 = 200.0;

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

fn is_sticky_open_or_shutting<S: TimelineHost>(s: &S, key: &str, default_open: bool) -> bool {
    crate::disclosure::is_open(s, key, default_open) || crate::disclosure::is_shutting(s, key)
}

fn has_open_file_subkey<S: TimelineHost>(s: &S, row_key: &str) -> bool {
    s.expanded()
        .iter()
        .any(|k| k.strip_prefix(row_key).is_some_and(|rest| rest.starts_with(":file:")))
}

/// Whether session `id`'s currently projected timeline contains any open or shutting sticky
/// disclosure (matching the exact rows that attach `.sticky_top(...)` in `turns::view`,
/// `style::reasoning_at`, `timeline::tail`, `compaction`, and `tools::files`), including
/// default-open Thinking/Edit disclosures and excluding unrelated sessions or non-sticky keys.
pub(crate) fn has_sticky_disclosure<S: TimelineHost>(s: &S, id: &str) -> bool {
    let detail = s.timeline_detail();
    let thinking_open = detail.expanded(Category::Thinking);
    let edit_open = detail.expanded(Category::Edit);
    s.with_transcript(id, |t| {
        let specs = super::rows(s, t);
        specs.iter().any(|r| match &r.content {
            RowContent::Turn { detail: tr, .. } => match &tr.kind {
                TurnRowKind::Group { fold, .. } | TurnRowKind::Fallback { fold } => {
                    let key = fold.as_deref().unwrap_or(&r.key);
                    is_sticky_open_or_shutting(s, key, key.starts_with("r-") && thinking_open)
                }
                TurnRowKind::Thought { .. } => {
                    is_sticky_open_or_shutting(s, &r.key, thinking_open)
                }
                TurnRowKind::Calls { kind: turns::Calls::Files, .. } => {
                    edit_open || has_open_file_subkey(s, &r.key)
                }
                _ => false,
            },
            RowContent::TurnDiff { .. } => has_open_file_subkey(s, &r.key),
            RowContent::TurnTail { anchor, .. } => {
                let key = format!("r-{anchor}");
                let has_reasoning = t.messages.get(*anchor as usize..).is_some_and(|tail| {
                    tail.iter().any(|m| matches!(
                        m,
                        Message::Assistant(a)
                            if a.parts.iter().any(|p| matches!(p, Part::Reasoning { text, .. } if !text.is_blank()))
                    ))
                });
                has_reasoning && is_sticky_open_or_shutting(s, &key, thinking_open)
            }
            RowContent::Compaction { .. } => {
                s.expanded().contains(&r.key)
                    || crate::disclosure::is_shutting(s, &r.key)
                    || matches!(
                        s.expanded().get_prefixed(&r.key, "-quiet"),
                        Some(d) if d.is_open() || matches!(d, Disclosure::Shutting { .. })
                    )
            }
            _ => false,
        })
    })
    .unwrap_or(false)
}