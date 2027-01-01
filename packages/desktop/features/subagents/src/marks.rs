//! The mark that leads each row of the activity list: subagent rows show their model's provider
//! logo (`activity-chips.tsx:373-387`, `opencode#68460`) when known, falling back to the
//! subagent kind glyph; background scripts and shells show the glyph of the timeline's icon tiles
//! (`session_view::activity::tiles`) without its tile, which would crowd a 28 pt row. Running work
//! stays monochrome; only a subagent that needs you (`p.warning`) or whose latest step failed or
//! is retrying (`p.danger`) carries a corner status dot.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ptr;

use opencode_kit::model::{Message, Transcript};
use rune::{Color, El, Icon, Transition, el, icon};
use serde_json::Value;
use session_view::activity::tiles::{self, TileKind};
use session_view::palette::Pal;

use crate::SubagentsHost;
use crate::activity::Kind;

pub(crate) const BOX: f32 = 16.0;
pub(crate) const GLYPH: f32 = 14.0;
const DOT: f32 = 6.0;
const HALO: f32 = 1.5;
const MAX_FAILED_SESSIONS: usize = 256;

/// Per-server set of sessions whose latest live step failed or is waiting to retry, kept in its
/// own host slot so steady-state SSE traffic and closed activity popovers incur zero [`crate::Shells`]
/// or timeline invalidations.
#[derive(Default)]
pub struct SubagentFailures {
    by_server: BTreeMap<String, HashSet<String>>,
}

impl SubagentFailures {
    pub fn contains(&self, scope: &str, id: &str) -> bool {
        self.by_server.get(scope).is_some_and(|set| set.contains(id))
    }

    pub fn has_scope(&self, scope: &str) -> bool {
        self.by_server.get(scope).is_some_and(|set| !set.is_empty())
    }

    fn at_cap(&self, scope: &str) -> bool {
        self.by_server.get(scope).is_some_and(|set| set.len() >= MAX_FAILED_SESSIONS)
    }

    fn insert(&mut self, scope: &str, id: &str, running: Option<&HashSet<String>>) -> bool {
        let set = self.by_server.entry(scope.to_owned()).or_default();
        if set.contains(id) {
            return false;
        }
        if set.len() >= MAX_FAILED_SESSIONS {
            if let Some(live) = running {
                set.retain(|s| live.contains(s));
            }
            if set.len() >= MAX_FAILED_SESSIONS
                && let Some(evict) = set.iter().next().cloned()
            {
                set.remove(&evict);
            }
        }
        set.insert(id.to_owned())
    }

    fn remove(&mut self, scope: &str, id: &str) -> bool {
        let Some(set) = self.by_server.get_mut(scope) else {
            return false;
        };
        let removed = set.remove(id);
        if set.is_empty() {
            self.by_server.remove(scope);
        } else if set.capacity() > set.len().saturating_mul(4).max(16) {
            set.shrink_to(set.len().saturating_mul(2).max(16));
        }
        removed
    }

    fn clear_scope(&mut self, scope: &str) -> bool {
        self.by_server.remove(scope).is_some_and(|set| !set.is_empty())
    }

    /// Approximate heap bytes owned by per-server failed/retrying subagent sets.
    pub fn estimated_bytes(&self) -> usize {
        let mut total = self
            .by_server
            .len()
            .saturating_mul(size_of::<(String, HashSet<String>)>().saturating_mul(2));
        for (scope, set) in &self.by_server {
            total = total.saturating_add(scope.capacity());
            if set.capacity() > 0 {
                let raw = set.capacity().saturating_mul(8).saturating_add(6).saturating_div(7).max(4);
                let buckets = raw.checked_next_power_of_two().unwrap_or(raw);
                total = total.saturating_add(
                    buckets.saturating_mul(size_of::<String>().saturating_add(1)).saturating_add(16),
                );
            }
            for sid in set {
                total = total.saturating_add(sid.capacity());
            }
        }
        total
    }
}

/// Explicit live SSE failure transition for a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FailureOp {
    Ignore,
    Set,
    Clear,
    Delete,
}

fn classify_event(ty: &str, data: &Value) -> FailureOp {
    match ty {
        "session.retry.scheduled" => FailureOp::Set,
        "session.step.failed" => {
            let aborted = data["error"]["type"]
                .as_str()
                .is_some_and(session_view::timeline::interrupted);
            if aborted { FailureOp::Clear } else { FailureOp::Set }
        }
        "session.execution.failed" => {
            let aborted = data["error"]["type"]
                .as_str()
                .is_some_and(session_view::timeline::interrupted)
                || (data["error"]["type"].is_null()
                    && matches!(
                        data["error"]["message"].as_str().or_else(|| data["error"].as_str()),
                        Some("Aborted" | "Interrupted")
                    ));
            if aborted { FailureOp::Clear } else { FailureOp::Set }
        }
        "session.step.started"
        | "session.step.ended"
        | "session.execution.started"
        | "session.execution.succeeded"
        | "session.execution.interrupted"
        | "session.user.message"
        | "session.prompted" => FailureOp::Clear,
        "session.deleted" => FailureOp::Delete,
        _ => FailureOp::Ignore,
    }
}

/// Updates tracked live retry/step-failure state from one SSE event, guarding writes on an
/// untracked read first so steady-state events never dirty [`rune::Tracked`] state.
pub fn event(
    host: &mut dyn SubagentsHost,
    ty: &str,
    data: &Value,
    sid: &str,
    deleted: &[String],
) -> bool {
    let op = classify_event(ty, data);
    if op == FailureOp::Ignore {
        return false;
    }
    let scope = host.server_scope();
    let Some(current) = host.subagent_failures_untracked() else {
        return false;
    };
    let needs_write = match op {
        FailureOp::Ignore => false,
        FailureOp::Set => !sid.is_empty() && !current.contains(scope, sid),
        FailureOp::Clear => !sid.is_empty() && current.contains(scope, sid),
        FailureOp::Delete => {
            (!sid.is_empty() && current.contains(scope, sid))
                || deleted.iter().any(|id| current.contains(scope, id))
        }
    };
    if !needs_write {
        return false;
    }
    let scope = scope.to_owned();
    match op {
        FailureOp::Ignore => false,
        FailureOp::Set => {
            let keep = current.at_cap(&scope).then(|| host.running_sessions().clone());
            host.subagent_failures_mut()
                .is_some_and(|f| f.insert(&scope, sid, keep.as_ref()))
        }
        FailureOp::Clear => host.subagent_failures_mut().is_some_and(|f| f.remove(&scope, sid)),
        FailureOp::Delete => host.subagent_failures_mut().is_some_and(|f| {
            let mut changed = !sid.is_empty() && f.remove(&scope, sid);
            for id in deleted {
                changed |= f.remove(&scope, id);
            }
            changed
        }),
    }
}

/// Clears the active server's live step-failure state on reconnect resync (untracked when empty).
pub fn reset(host: &mut dyn SubagentsHost) {
    let has_any = host
        .subagent_failures_untracked()
        .is_some_and(|f| f.has_scope(host.server_scope()));
    if !has_any {
        return;
    }
    let scope = host.server_scope().to_owned();
    if let Some(f) = host.subagent_failures_mut() {
        f.clear_scope(&scope);
    }
}

fn note_failed(
    host: &mut dyn SubagentsHost,
    id: &str,
    failed: impl FnOnce(&dyn SubagentsHost, Option<&str>, Option<i64>) -> bool,
) -> bool {
    if id.is_empty() {
        return false;
    }
    let scope = host.server_scope();
    let Some(current) = host.subagent_failures_untracked() else {
        return false;
    };
    if current.contains(scope, id) {
        return false;
    }
    let info = host.session_info(id);
    let revert = info.and_then(opencode_kit::model::SessionInfo::revert);
    let busy = info.and_then(|i| i.busy.get());
    if !failed(host, revert, busy) {
        return false;
    }
    let scope = scope.to_owned();
    let keep = current.at_cap(&scope).then(|| host.running_sessions().clone());
    host.subagent_failures_mut()
        .is_some_and(|f| f.insert(&scope, id, keep.as_ref()))
}

/// Records `id` in [`SubagentFailures`] when a freshly fetched newest message page shows its
/// current turn failing or retrying, waking an open activity popover once `prefetch_session` lands.
pub fn note_messages(host: &mut dyn SubagentsHost, id: &str, messages: &[Message]) -> bool {
    note_failed(host, id, |_, revert, busy| messages_failed(messages, revert, busy))
}

/// Records `id` in [`SubagentFailures`] when its merged resident transcript shows its current turn
/// failing or retrying.
pub fn note_transcript(host: &mut dyn SubagentsHost, id: &str) -> bool {
    note_failed(host, id, |h, revert, busy| {
        h.transcript(id).is_some_and(|t| transcript_failed(t, revert, busy))
    })
}

fn framed(p: &Pal, glyph: El, dot: Option<Color>) -> El {
    el().key("mark")
        .size(BOX, BOX)
        .center()
        .transition(Transition::none())
        .child(glyph)
        .children(dot.map(|fill| {
            let r = DOT / 2.0 + HALO;
            let disc = |c: Color| el().size(2.0 * r, 2.0 * r).radius(r).fill(c);
            el().key("pip")
                .pin(Some(BOX - 0.5 - r), Some(BOX - 0.5 - r), None, None)
                .size(2.0 * r, 2.0 * r)
                .center()
                .child(disc(p.layer1).absolute(0.0, 0.0))
                .child(disc(p.row_active).key("pip-hover").absolute(0.0, 0.0).group_opacity(0.0, 1.0))
                .child(el().size(DOT, DOT).radius(DOT / 2.0).fill(fill))
        }))
}

fn tile_kind(kind: Kind) -> TileKind {
    match kind {
        Kind::Subagent => TileKind::Subagent,
        Kind::Script => TileKind::Script,
        Kind::Image => TileKind::Image,
        Kind::Video => TileKind::Video,
        Kind::Shell => TileKind::Shell,
    }
}

/// The glyph and square layout box of a kind's leading mark.
pub(crate) fn kind_mark(kind: Kind) -> (&'static Icon, f32) {
    (tiles::glyph_of(tile_kind(kind)), GLYPH)
}

/// The provider logo (or fallback kind glyph) and square layout box of a subagent row's mark.
pub(crate) fn subagent_mark(provider_icon: Option<&'static Icon>) -> (&'static Icon, f32) {
    match provider_icon {
        Some(logo) => (logo, BOX),
        None => kind_mark(Kind::Subagent),
    }
}

thread_local! {
    static INK_BOUNDS: RefCell<HashMap<usize, (f32, f32)>> = RefCell::new(HashMap::new());
}

fn ink_bounds(icon: &'static Icon) -> (f32, f32) {
    let key = ptr::from_ref(icon) as usize;
    INK_BOUNDS.with(|cache| {
        if let Some(value) = cache.borrow().get(&key) {
            return *value;
        }
        let value = measure_ink_bounds(icon);
        cache.borrow_mut().insert(key, value);
        value
    })
}

fn measure_ink_bounds(icon: &'static Icon) -> (f32, f32) {
    const PX: u32 = 128;
    let Some(view_box) = icon.view_box() else { return (0.0, 1.0) };
    let Ok(bytes) = rune_svg::render_icon_rgba(icon.body, view_box, PX, [255, 255, 255, 255], 1.0) else {
        return (0.0, 1.0);
    };
    let stride = PX as usize * 4;
    let inked = |y: usize| bytes[y * stride..(y + 1) * stride].chunks_exact(4).any(|px| px[3] > 8);
    let top = (0..PX as usize).find(|&y| inked(y));
    let bottom = (0..PX as usize).rev().find(|&y| inked(y));
    match (top, bottom) {
        (Some(top), Some(bottom)) => (top as f32 / PX as f32, (bottom + 1) as f32 / PX as f32),
        _ => (0.0, 1.0),
    }
}

/// Vertical offset that centers `icon`'s inked bounds inside its `box_size` square.
pub(crate) fn ink_center_offset(icon: &'static Icon, box_size: f32) -> f32 {
    let (top, bottom) = ink_bounds(icon);
    (0.5 - (top + bottom) * 0.5) * box_size
}

/// The bottom of `icon`'s inked bounds inside its `box_size` square, after optical centering.
pub(crate) fn ink_bottom(icon: &'static Icon, box_size: f32) -> f32 {
    let (_, bottom) = ink_bounds(icon);
    (bottom * box_size + ink_center_offset(icon, box_size)).clamp(0.0, box_size)
}

/// Row `kind`'s `16 pt` leading mark with active `p.icon` ink and an optional `6 pt` corner
/// status dot whose `1.5 pt` halo matches both the popover surface and the hovered row fill.
pub(crate) fn lead(p: &Pal, kind: Kind, dot: Option<Color>) -> El {
    let (glyph, _) = kind_mark(kind);
    let glyph = icon(glyph, GLYPH).key("glyph").color(p.icon).offset(0.0, ink_center_offset(glyph, GLYPH));
    framed(p, glyph, dot)
}

/// Leading `16 pt` mark for a subagent row: its model's provider logo (`16 pt`, `p.icon`,
/// matching `lead` and `activity-chips.tsx:373-387`, `opencode#68460`) when known, falling back to
/// the subagent kind glyph, with an optional corner status dot overlaid above it. Idle context
/// rows use the muted icon ink.
pub(crate) fn subagent_lead(p: &Pal, provider_icon: Option<&'static rune::Icon>, dot: Option<Color>, idle: bool) -> El {
    let ink = if idle { p.icon_muted } else { p.icon };
    let (glyph, box_size) = subagent_mark(provider_icon);
    let glyph = icon(glyph, box_size).key("glyph").color(ink).offset(0.0, ink_center_offset(glyph, box_size));
    framed(p, glyph, dot)
}

/// Corner dot colour for subagent `id` in the activity list: amber (`p.warning`) when it or a
/// descendant waits on a permission or question, red (`p.danger`) when its latest step failed or
/// is retrying, or `None` while running normally.
pub(crate) fn subagent_dot(host: &dyn SubagentsHost, p: &Pal, id: &str) -> Option<Color> {
    if host.subagent_waiting(id) {
        return Some(p.warning);
    }
    if is_subagent_failed(host, id) {
        return Some(p.danger);
    }
    None
}

fn is_subagent_failed(host: &dyn SubagentsHost, id: &str) -> bool {
    if host.subagent_failed(id) {
        return true;
    }
    let info = host.session_info(id);
    if !host.running_sessions().contains(id) && info.and_then(|i| i.outcome_str()) == Some("failed") {
        return true;
    }
    let revert = info.and_then(opencode_kit::model::SessionInfo::revert);
    let busy = info.and_then(|i| i.busy.get());
    host.transcript(id).is_some_and(|t| transcript_failed(t, revert, busy))
}

/// Whether `messages`' visible current turn (messages after the last `Message::User`, up to
/// `revert`) ends on a retrying or non-interrupted failed assistant step that did not settle
/// before `busy`.
pub fn messages_failed(messages: &[Message], revert: Option<&str>, busy: Option<i64>) -> bool {
    let visible = &messages[..revert.map_or(messages.len(), |b| messages.partition_point(|m| m.id() < b))];
    let last = visible
        .iter()
        .rev()
        .take_while(|m| !matches!(m, Message::User { .. }))
        .find_map(|m| match m {
            Message::Assistant(a) => Some(a),
            _ => None,
        });
    last.is_some_and(|a| {
        if a.completed.is_some_and(|done| busy.is_some_and(|b| done < b)) {
            return false;
        }
        let errored = a.has_error()
            && !a.failure().is_some_and(|f| session_view::timeline::interrupted(&f.kind));
        a.retry().is_some() || errored
    })
}

/// Whether `t`'s visible current turn (messages after the last `Message::User`, up to `revert`)
/// ends on a retrying or non-interrupted failed assistant step that did not settle before `busy`.
pub fn transcript_failed(t: &Transcript, revert: Option<&str>, busy: Option<i64>) -> bool {
    messages_failed(&t.messages, revert, busy)
}
