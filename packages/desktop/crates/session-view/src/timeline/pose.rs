//! Retained `PoseOnly` layer identity, threshold constants, and session-scoped sticky-disclosure
//! detection for the session timeline (`rune#6503`).

use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use rune::present::RetainedLayerId;

use opencode_kit::model::{Message, Part, Transcript};
use opencode_ui::virtual_key::format_u64;

use super::lru::{OwnedSessionKey, SessionKey, SessionLru};
use crate::TimelineHost;
use crate::detail::{Category, Detail};
use crate::disclosure::{DIFF_GAP_PREFIX, Disclosure, Disclosures};
use crate::palette::Pal;
use crate::timeline::{Projection, RowContent, TurnRowKind};
use crate::turns;

/// Distance from the timeline's top edge (points) at which older history pages begin loading
/// (`El::on_near_top_if`), matching `apps/desktop/src/session/pages/mod.rs`.
pub const NEAR_TOP_PT: f32 = 200.0;

#[derive(Clone, Copy, PartialEq, Eq)]
struct StickyStamp {
    transcript_ver: u64,
    projection_gen: u64,
    expanded_rev: u64,
    defaults: u8,
}

thread_local! {
    static STICKY_CACHE: RefCell<SessionLru<OwnedSessionKey, (StickyStamp, bool), 16>> =
        RefCell::new(SessionLru::new());
}

pub(super) fn rest_trim(kept: &[(u64, String)]) {
    STICKY_CACHE.with(|cell| super::lru::trim_kept_sessions(cell, kept, |_| {}));
}

pub(super) fn forget_sessions(ids: &[String]) {
    STICKY_CACHE.with(|cell| {
        if let Ok(mut m) = cell.try_borrow_mut() {
            m.retain_and_shrink(|k, _| !ids.iter().any(|id| id == &k.1));
        }
    });
}

pub(super) fn cache_bytes() -> usize {
    STICKY_CACHE.with(|cell| {
        cell.try_borrow().map_or(0, |m| {
            m.table_bytes()
                .saturating_add(m.iter().fold(0usize, |acc, (k, _)| acc.saturating_add(k.1.capacity())))
        })
    })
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

#[inline]
fn is_prefixed_sticky_open_or_shutting(
    expanded: &Disclosures,
    prefix: &str,
    suffix: &str,
    default_open: bool,
) -> bool {
    if expanded.none_touched() {
        return default_open;
    }
    disclosure_open_or_shutting(expanded.get_prefixed(prefix, suffix), default_open)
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

#[inline]
fn is_open_file_key(k: &str) -> bool {
    !k.starts_with(DIFF_GAP_PREFIX) && k.starts_with("tool:") && k.contains("/file:")
}

/// Matches canonical `tool:{call_id}/file:{path}` keys (`tools::sub_key`).
fn has_open_tool_file(expanded: &Disclosures, call_id: &str) -> bool {
    expanded.iter().any(|k| {
        k.strip_prefix("tool:")
            .and_then(|rest| rest.strip_prefix(call_id))
            .is_some_and(|rest| rest.starts_with("/file:"))
    })
}

/// Matches canonical `tool:turn-diff-{id}/file:{path}` keys (`turn_diff::view_state`).
fn has_open_turn_diff_file(expanded: &Disclosures, td_id: &str) -> bool {
    expanded.iter().any(|k| {
        k.strip_prefix("tool:turn-diff-")
            .and_then(|rest| rest.strip_prefix(td_id))
            .is_some_and(|rest| rest.starts_with("/file:"))
    })
}

/// Matches canonical `tool:{msg}-{script}-file-{index}/file:{path}` keys (`tools::script::change_id`).
fn has_open_script_file(expanded: &Disclosures, msg: &str, script: &str, index: usize) -> bool {
    let mut buf = [0u8; 20];
    let idx = format_u64(index as u64, &mut buf);
    expanded.iter().any(|k| {
        k.strip_prefix("tool:")
            .and_then(|rest| rest.strip_prefix(msg))
            .and_then(|rest| rest.strip_prefix('-'))
            .and_then(|rest| rest.strip_prefix(script))
            .and_then(|rest| rest.strip_prefix("-file-"))
            .and_then(|rest| rest.strip_prefix(idx))
            .is_some_and(|rest| rest.starts_with("/file:"))
    })
}

fn has_open_files_row(
    expanded: &Disclosures,
    t: &Transcript,
    start: usize,
    group: &[turns::Loc],
    row_key: &str,
    script_diffs: bool,
) -> bool {
    let Some(slice) = t.messages.get(start..) else {
        return row_key.strip_prefix("p-").is_some_and(|id| has_open_tool_file(expanded, id));
    };
    if group.is_empty() {
        return row_key.strip_prefix("p-").is_some_and(|id| has_open_tool_file(expanded, id));
    }
    group.iter().any(|loc| match loc.step(slice, script_diffs) {
        Some(turns::Step::Change { msg, script, index, .. }) => {
            has_open_script_file(expanded, msg, script, index)
        }
        Some(step) => step.tool_ref().is_some_and(|tr| has_open_tool_file(expanded, tr.id)),
        None => false,
    })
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

mod ops {
    use std::rc::Rc;

    use opencode_kit::model::Transcript;

    use crate::TimelineHost;
    use crate::detail::Detail;
    use crate::disclosure::Disclosures;
    use crate::timeline::Projection;

    pub(super) trait PoseOps: 'static {
        fn timeline_detail(&self) -> Detail;
        fn expanded(&self) -> &Disclosures;
        fn visit_transcript(&self, id: &str, f: &mut dyn FnMut(&Transcript));
        fn rows(&self, t: &Transcript) -> Rc<Projection>;
        fn transcript_version(&self, id: &str) -> Option<u64>;
        fn transcript_source_id(&self) -> u64;
        fn full_codemode(&self, session: &str) -> bool;
    }

    const _: Option<&dyn PoseOps> = None;

    impl<S: TimelineHost> PoseOps for S {
        fn timeline_detail(&self) -> Detail { <S as TimelineHost>::timeline_detail(self) }
        fn expanded(&self) -> &Disclosures { <S as TimelineHost>::expanded(self) }
        fn visit_transcript(&self, id: &str, f: &mut dyn FnMut(&Transcript)) { let _ = <S as TimelineHost>::with_transcript(self, id, f); }
        fn rows(&self, t: &Transcript) -> Rc<Projection> { crate::timeline::rows(self, t) }
        fn transcript_version(&self, id: &str) -> Option<u64> { <S as TimelineHost>::transcript_version(self, id) }
        fn transcript_source_id(&self) -> u64 { <S as TimelineHost>::transcript_source_id(self) }
        fn full_codemode(&self, session: &str) -> bool { <S as TimelineHost>::full_codemode(self, session) }
    }
}

#[inline(never)]
fn has_sticky_disclosure_ops(s: &dyn ops::PoseOps, id: &str) -> bool {
    let detail = s.timeline_detail();
    let expanded = s.expanded();
    let Some((defaults, any_shutting)) = sticky_precheck(detail, expanded) else {
        return false;
    };
    let mut found = false;
    s.visit_transcript(id, &mut |t| {
        let specs = s.rows(t);
        found = scan_sticky_disclosure(StickyScan {
            id,
            t,
            specs: &specs,
            expanded,
            defaults,
            any_shutting,
            transcript_version: &|| s.transcript_version(id),
            source_id: &|| s.transcript_source_id(),
            full_codemode: &|| s.full_codemode(&t.session),
        });
    });
    found
}

/// Whether session `id`'s currently projected timeline contains any open or shutting sticky
/// disclosure (matching the exact rows that attach `.sticky_top(...)` in `turns::view`,
/// `style::reasoning_at`, `timeline::tail`, `compaction`, and `tools::files`), including
/// default-open Thinking/Edit disclosures and excluding unrelated sessions or non-sticky keys.
#[inline]
pub(crate) fn has_sticky_disclosure<S: TimelineHost>(s: &S, id: &str) -> bool {
    has_sticky_disclosure_ops(s, id)
}

struct StickyScan<'a> {
    id: &'a str,
    t: &'a Transcript,
    specs: &'a Projection,
    expanded: &'a Disclosures,
    defaults: u8,
    any_shutting: bool,
    transcript_version: &'a dyn Fn() -> Option<u64>,
    source_id: &'a dyn Fn() -> u64,
    full_codemode: &'a dyn Fn() -> bool,
}

#[inline(never)]
fn sticky_precheck(detail: Detail, expanded: &Disclosures) -> Option<(u8, bool)> {
    let thinking_open = detail.expanded(Category::Thinking);
    let edit_open = detail.expanded(Category::Edit);
    let any_shutting = expanded.any_shutting_matching(|_| true);
    // Early exit without touching the transcript/projection: O(1) when `none_touched()`, and
    // bounded by touched disclosures (rather than all timeline rows) when all touched keys are shut.
    if !thinking_open
        && !edit_open
        && (expanded.none_touched() || (!any_shutting && expanded.iter().next().is_none()))
    {
        return None;
    }
    Some((u8::from(thinking_open) | (u8::from(edit_open) << 1), any_shutting))
}

#[inline(never)]
fn scan_sticky_disclosure(scan: StickyScan<'_>) -> bool {
    let StickyScan {
        id,
        t,
        specs,
        expanded,
        defaults,
        any_shutting,
        transcript_version,
        source_id: read_source_id,
        full_codemode,
    } = scan;
    let thinking_open = (defaults & 1) != 0;
    let edit_open = (defaults & 2) != 0;
    // Key by global `expanded.mutation_rev()` so first-ownership toggles of shared keys in a
    // forked session invalidate cached results across all sibling forks, giving O(1) cache hits
    // while bypassing caching during active `Shutting` springs and on unversioned hosts.
    let cache_stamp = (!any_shutting)
        .then(transcript_version)
        .flatten()
        .map(|transcript_ver| StickyStamp {
            transcript_ver,
            projection_gen: specs.generation,
            expanded_rev: expanded.mutation_rev(),
            defaults,
        });
    let source_id = read_source_id();
    if let Some(stamp) = cache_stamp {
        let lookup = (source_id, id);
        if let Some((cached, result)) =
            STICKY_CACHE.with_borrow_mut(|m| m.get_mut(&lookup as &dyn SessionKey).copied())
            && cached == stamp
        {
            return result;
        }
    }
    let has_any_file_subkey =
        !expanded.none_touched() && expanded.iter().any(|k| is_open_file_key(k));
    let script_diffs = has_any_file_subkey && full_codemode();
    let result = specs.iter().any(|r| match &r.content {
        RowContent::Turn { start, detail: tr, .. } => match &tr.kind {
            TurnRowKind::Group { fold, .. } => {
                let key = fold.as_deref().unwrap_or(&r.key);
                is_sticky_open_or_shutting(expanded, key, key.starts_with("r-") && thinking_open)
            }
            TurnRowKind::Fallback { fold } => {
                if let Some(key) = fold.as_deref() {
                    is_sticky_open_or_shutting(
                        expanded,
                        key,
                        key.starts_with("r-") && thinking_open,
                    )
                } else if let Some(rest) = r.key.strip_prefix("th-") {
                    is_prefixed_sticky_open_or_shutting(expanded, "r-", rest, thinking_open)
                } else {
                    is_sticky_open_or_shutting(
                        expanded,
                        &r.key,
                        r.key.starts_with("r-") && thinking_open,
                    ) || (has_any_file_subkey
                        && r.key
                            .strip_prefix("p-")
                            .is_some_and(|cid| has_open_tool_file(expanded, cid)))
                }
            }
            // Standalone thought rows use `th-{msg}-{index}` row keys but `r-{msg}-{index}`
            // disclosure keys (`timeline/wrap.rs:85`, `row_build/turn.rs:197`).
            TurnRowKind::Thought { .. } => {
                if let Some(rest) = r.key.strip_prefix("th-") {
                    is_prefixed_sticky_open_or_shutting(expanded, "r-", rest, thinking_open)
                } else {
                    is_sticky_open_or_shutting(expanded, &r.key, thinking_open)
                }
            }
            TurnRowKind::Calls { kind: turns::Calls::Files, group, .. } => {
                edit_open
                    || (has_any_file_subkey
                        && has_open_files_row(
                            expanded,
                            t,
                            *start,
                            group,
                            &r.key,
                            script_diffs,
                        ))
            }
            _ => false,
        },
        RowContent::TurnDiff { .. } => {
            has_any_file_subkey
                && r.key
                    .strip_prefix("td-")
                    .is_some_and(|td_id| has_open_turn_diff_file(expanded, td_id))
        }
        RowContent::TurnTail { anchor, .. } => {
            is_anchor_sticky_open_or_shutting(expanded, *anchor, thinking_open)
                && tail_has_reasoning(t, *anchor)
        }
        RowContent::Compaction { .. } => {
            !expanded.none_touched()
                && (is_sticky_open_or_shutting(expanded, &r.key, false)
                    || disclosure_open_or_shutting(
                        expanded.get_prefixed(&r.key, "-quiet"),
                        false,
                    ))
        }
        _ => false,
    });
    if let Some(stamp) = cache_stamp {
        STICKY_CACHE.with_borrow_mut(|m| {
            let lookup = (source_id, id);
            if let Some(slot) = m.get_mut(&lookup as &dyn SessionKey) {
                *slot = (stamp, result);
            } else {
                super::lru::ensure_rest_hook();
                m.insert_or_evict(OwnedSessionKey(source_id, id.to_owned()), (stamp, result));
            }
        });
    }
    result
}
