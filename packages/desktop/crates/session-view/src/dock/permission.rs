//! The permission dock replaces the composer while a tool waits for approval.
//! Requests appear in FIFO order and stay pinned until resolved, cancelled, or switched away
//! from. Show a queue counter when more than one waits and an origin label when a subagent asks.
//! With auto-accept on, only requests marked `required` appear.
//!
//! A press claims the request: its buttons go off until the server takes the reply, then the dock
//! goes and the next queued request (or the composer with its draft) takes its place
//! (`permission-machine.ts`).

use std::ops::ControlFlow;

use opencode_i18n::t;
use opencode_kit::model::Pending;
use opencode_ui::focus::split_half;
use rune::{Direction, El, TextStyle, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::{DockHost, DockPendingStamp, Variant, button, face_transition, morph};
use crate::palette::{Elevate as _, Pal};

const HINT: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);
/// Queue position (`1 of 3`): muted tabular digits so width stays steady as the queue drains.
const COUNTER: TextStyle = TextStyle::new(12.0, 440.0).lh(20.0).features("\"tnum\"");
/// Shell commands and automation scripts.
const CODE: TextStyle = TextStyle::new(13.0, 440.0).mono().lh(20.0).tracking(-0.04);
const ICON_W: f32 = 20.0;
/// Scroll longer requests without moving the decisions off screen.
const PATTERNS_MAX_H: f32 = 240.0;

/// Single-slot FIFO permission queue state.
///
/// Intentional divergence from official Desktop's `sessionPermissionRequest`
/// (`packages/app/src/session/requests/session-request-tree.ts:57-64`), which walks
/// `[sessionID, ...descendants]` on every read and lets a later main-session request replace an
/// unanswered subagent request mid-read (`anomalyco/opencode#63838`, `#64010`). Pinning the open
/// request here keeps it stable until resolved, cancelled, or switched away from, and drains
/// concurrent requests strictly in FIFO arrival order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum QueueState {
    #[default]
    Empty,
    Showing {
        session: String,
        request_id: String,
    },
}

/// Events that advance [`QueueState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueEvent<'a> {
    /// Reconcile the pinned request against the active session and its FIFO queue of waiting
    /// permission IDs.
    Sync {
        session: Option<&'a str>,
        queue: &'a [&'a str],
    },
    /// Drop the pinned request immediately (e.g. when forgotten on reply/cancel).
    Clear,
}

/// Pure transition for the permission dock's single-slot FIFO queue. Returns `true` when the
/// pinned `(session, request_id)` changed.
pub fn step(state: &mut QueueState, event: QueueEvent<'_>) -> bool {
    let next = match event {
        QueueEvent::Clear => QueueState::Empty,
        QueueEvent::Sync { session: None, .. } | QueueEvent::Sync { queue: &[], .. } => {
            QueueState::Empty
        }
        QueueEvent::Sync {
            session: Some(session),
            queue,
        } => {
            let keep = match state {
                QueueState::Showing {
                    session: cur,
                    request_id,
                } if cur == session => queue
                    .contains(&request_id.as_str())
                    .then(|| request_id.clone()),
                _ => None,
            };
            let request_id = keep.unwrap_or_else(|| queue[0].to_owned());
            QueueState::Showing {
                session: session.to_owned(),
                request_id,
            }
        }
    };
    if *state == next {
        return false;
    }
    *state = next;
    true
}

/// What the tool does, in Desktop's words (`settings.permissions.tool.<action>.description`).
/// Desktop has none for `shell` (its key is still `bash`), so a command shows the tool's name.
pub fn description(action: &str) -> Option<&'static str> {
    Some(match action {
        "read" => opencode_i18n::t!("settings.permissions.tool.read.description"),
        "edit" => opencode_i18n::t!("settings.permissions.tool.edit.description"),
        "glob" => opencode_i18n::t!("settings.permissions.tool.glob.description"),
        "grep" => opencode_i18n::t!("settings.permissions.tool.grep.description"),
        "list" => opencode_i18n::t!("settings.permissions.tool.list.description"),
        "bash" => opencode_i18n::t!("settings.permissions.tool.bash.description"),
        "task" => opencode_i18n::t!("settings.permissions.tool.task.description"),
        "skill" => opencode_i18n::t!("settings.permissions.tool.skill.description"),
        "lsp" => opencode_i18n::t!("settings.permissions.tool.lsp.description"),
        "todowrite" => opencode_i18n::t!("settings.permissions.tool.todowrite.description"),
        "webfetch" => opencode_i18n::t!("settings.permissions.tool.webfetch.description"),
        "websearch" => opencode_i18n::t!("settings.permissions.tool.websearch.description"),
        "external_directory" => {
            opencode_i18n::t!("settings.permissions.tool.external_directory.description")
        }
        "doom_loop" => opencode_i18n::t!("settings.permissions.tool.doom_loop.description"),
        _ => return None,
    })
}

/// The key of the permission's card, which takes focus when the request arrives.
pub const PERMISSION_FOCUS: &str = "permission-card";

/// Last reconciled permission-sync inputs stored directly on `Dock` (interior-mutable so
/// settled-frame updates never dirty the tracked `Dock` slot, with full per-host isolation).
pub(super) struct SettledSync {
    pub(super) session: String,
    stamp: u64,
    auto_accept: bool,
    pub(super) pinned: Option<String>,
}

fn queue_matches(state: &QueueState, session: &str, pinned: Option<&str>) -> bool {
    match (state, pinned) {
        (QueueState::Empty, None) => true,
        (
            QueueState::Showing {
                session: cur,
                request_id,
            },
            Some(id),
        ) => cur == session && request_id == id,
        _ => false,
    }
}

fn sync_str(slot: &mut String, value: &str) {
    if slot != value {
        slot.clear();
        slot.push_str(value);
    }
}

fn is_settled(dock: &super::Dock, session: &str, stamp: u64, auto_accept: bool) -> bool {
    dock.permission_sync.borrow().as_ref().is_some_and(|e| {
        e.stamp == stamp
            && e.auto_accept == auto_accept
            && e.session == session
            && queue_matches(&dock.permission, session, e.pinned.as_deref())
    })
}

fn record_settled(
    dock: &super::Dock,
    session: &str,
    stamp: u64,
    auto_accept: bool,
    pinned: Option<&str>,
) {
    let mut slot = dock.permission_sync.borrow_mut();
    if let Some(entry) = slot.as_mut() {
        sync_str(&mut entry.session, session);
        entry.stamp = stamp;
        entry.auto_accept = auto_accept;
        match (&mut entry.pinned, pinned) {
            (Some(cur), Some(val)) => sync_str(cur, val),
            (p, val) => *p = val.map(str::to_owned),
        }
        return;
    }
    *slot = Some(SettledSync {
        session: session.to_owned(),
        stamp,
        auto_accept,
        pinned: pinned.map(str::to_owned),
    });
}

fn clear_settled(dock: &super::Dock) {
    if dock.permission_sync.borrow().is_some() {
        *dock.permission_sync.borrow_mut() = None;
    }
}

/// Reconciles the pinned permission request with the active session's FIFO queue. Only writes to
/// `Dock` when the state actually changes so idle frames never dirty the tracked dock slot.
pub fn sync<S: DockHost>(s: &mut S) -> bool {
    let Some(session) = s.active_session_id() else {
        if matches!(s.dock().permission, QueueState::Empty) {
            return false;
        }
        clear_settled(s.dock());
        s.dock_mut().permission = QueueState::Empty;
        return true;
    };
    let stamp = match s.dock_pending_stamp(session) {
        DockPendingStamp::Empty => {
            clear_settled(s.dock());
            if matches!(s.dock().permission, QueueState::Empty) {
                return false;
            }
            s.dock_mut().permission = QueueState::Empty;
            return true;
        }
        DockPendingStamp::Uncached => None,
        DockPendingStamp::NonEmpty(v) => Some(v),
    };
    let mut auto_accept = None;
    if let Some(stamp) = stamp {
        let aa = s.dock_auto_accept(session);
        if is_settled(s.dock(), session, stamp, aa) {
            return false;
        }
        auto_accept = Some(aa);
    }
    let pinned = pinned_request_id(s, session);
    let mut child = None;
    let mut matched_pinned = false;
    let mut first: Option<String> = None;
    s.visit_dock_pending(session, &mut |p| {
        if !matches!(p, Pending::Permission { session: req_session, required, .. } if *required || !s.dock_auto_accept(req_session))
            || !in_scope(s, &mut child, p.session(), session)
        {
            return ControlFlow::Continue(());
        }
        if pinned == Some(p.id()) {
            matched_pinned = true;
            return ControlFlow::Break(());
        }
        if first.is_none() {
            first = Some(p.id().to_owned());
        }
        ControlFlow::Continue(())
    });
    if matched_pinned {
        if let Some(stamp) = stamp {
            let aa = auto_accept.unwrap_or_else(|| s.dock_auto_accept(session));
            record_settled(s.dock(), session, stamp, aa, pinned);
        }
        return false;
    }
    let next = match first {
        Some(request_id) => QueueState::Showing {
            session: session.to_owned(),
            request_id,
        },
        None => {
            if matches!(s.dock().permission, QueueState::Empty) {
                if let Some(stamp) = stamp {
                    let aa = auto_accept.unwrap_or_else(|| s.dock_auto_accept(session));
                    record_settled(s.dock(), session, stamp, aa, None);
                }
                return false;
            }
            QueueState::Empty
        }
    };
    if let Some(stamp) = stamp {
        let aa = auto_accept.unwrap_or_else(|| s.dock_auto_accept(session));
        let next_pinned = match &next {
            QueueState::Empty => None,
            QueueState::Showing { request_id, .. } => Some(request_id.as_str()),
        };
        record_settled(s.dock(), session, stamp, aa, next_pinned);
    }
    s.dock_mut().permission = next;
    true
}

fn pinned_request_id<'a, S: DockHost>(s: &'a S, id: &str) -> Option<&'a str> {
    match &s.dock().permission {
        QueueState::Showing { session, request_id } if session == id => Some(request_id.as_str()),
        _ => None,
    }
}

fn in_scope<S: DockHost>(s: &S, child: &mut Option<bool>, session: &str, active: &str) -> bool {
    !*child.get_or_insert_with(|| s.dock_parent(active).is_some()) || under(s, session, active)
}

fn scan_active<S: DockHost>(s: &S, id: &str) -> Option<(usize, usize)> {
    let mut child = None;
    let mut pinned_slot: Option<Option<&str>> = None;
    let mut total = 0usize;
    let mut seen = 0usize;
    let mut first = None;
    let mut pinned = None;
    let mut blocked = false;
    s.visit_dock_pending(id, &mut |p| {
        let idx = seen;
        seen += 1;
        match p {
            // Match `question::asking` so a waiting question hides permissions in one scan.
            Pending::Form { session, fields, secret: None, .. }
                if !fields.is_empty() && in_scope(s, &mut child, session, id) =>
            {
                blocked = true;
                return ControlFlow::Break(());
            }
            // `model.ts:154-156` (`opencode#67687`): requests with `metadata.required === true` bypass auto-accept.
            Pending::Permission { id: req_id, session, required, .. }
                if (*required || !s.dock_auto_accept(session))
                    && in_scope(s, &mut child, session, id) =>
            {
                total += 1;
                let want = *pinned_slot.get_or_insert_with(|| pinned_request_id(s, id));
                if first.is_none() {
                    first = Some(idx);
                }
                if pinned.is_none() && want == Some(req_id.as_str()) {
                    pinned = Some(idx);
                }
            }
            _ => {}
        }
        ControlFlow::Continue(())
    });
    if blocked { None } else { pinned.or(first).map(|idx| (idx, total)) }
}

fn with_active<S: DockHost, R>(s: &S, f: impl FnOnce(&Pending, usize) -> R) -> Option<R> {
    let id = s.active_session_id()?;
    let (target, total) = scan_active(s, id)?;
    let mut seen = 0usize;
    let mut f = Some(f);
    let mut out = None;
    s.visit_dock_pending(id, &mut |p| {
        if seen == target {
            if let Some(f) = f.take() {
                out = Some(f(p, total));
            }
            return ControlFlow::Break(());
        }
        seen += 1;
        ControlFlow::Continue(())
    });
    out
}

/// The currently shown permission and total queued count for the open page: `None` while a
/// question stands in the composer's place or no permission waits. Keeps the pinned request until
/// it leaves the queue, then advances to the oldest remaining request in FIFO order. A subagent's
/// page shows its own and its descendants'.
fn active<S: DockHost>(s: &S) -> Option<(Pending, usize)> {
    with_active(s, |p, total| (p.clone(), total))
}

/// The permission the open page shows: none while a question stands in the composer's place or
/// auto-accept answers them. A subagent's page shows its own and its subagents'.
pub fn asked<S: DockHost>(s: &S) -> Option<Pending> {
    active(s).map(|(p, _)| p)
}

pub(super) fn id<S: DockHost>(s: &S) -> Option<String> {
    with_active(s, |p, _| p.id().to_owned())
}

pub(super) fn has_asked<S: DockHost>(s: &S) -> bool {
    s.active_session_id().and_then(|id| scan_active(s, id)).is_some()
}

fn matches_bound<S: DockHost>(s: &S, bound: &super::BoundRequest) -> bool {
    bound.matches_context(s)
        && with_active(s, |p, _| p.id() == bound.id && p.session() == bound.session)
            .unwrap_or(false)
        && !super::secret::has_asking(s)
}

/// Active permission id only when it is both the displayed dock face and the exact permission
/// currently rendered in this window (matching server, active session, id, and request session).
pub fn rendered_id<S: DockHost>(s: &S) -> Option<String> {
    let bound = s.dock().rendered_for(super::DockKind::Permission)?;
    matches_bound(s, &bound).then(|| bound.id.clone())
}

/// Display label identifying the subagent session that raised a permission request when it
/// differs from the currently viewed session.
pub fn origin<S: DockHost>(s: &S, request_session: &str) -> Option<String> {
    let active = s.active_session_id()?;
    if request_session.is_empty() || request_session == active {
        return None;
    }
    Some(
        s.dock_session_label(request_session)
            .filter(|label| !label.trim().is_empty())
            .unwrap_or_else(|| opencode_i18n::t!("rune.session.chip.subagent").to_owned()),
    )
}

/// Whether `session` is `top` or a subagent somewhere under it.
pub(super) fn under<S: DockHost>(s: &S, session: &str, top: &str) -> bool {
    if session == top {
        return true;
    }
    let mut at = s.dock_parent(session);
    for _ in 0..31 {
        match at {
            Some(x) if x == top => return true,
            Some(x) => at = s.dock_parent(&x),
            None => return false,
        }
    }
    false
}

/// A press on the dock: the reply goes, the queue advances if already settled, and the composer
/// (or the next request) takes the dock's place.
pub fn decide<S: DockHost>(s: &mut S, id: &str, decision: &str, tx: &mut Tx) {
    s.dock_reply_permission(id, decision);
    sync(s);
    morph(s, tx);
}

#[inline(never)]
fn permission_split_arrow(p: &Pal, live: bool) -> El {
    let arrow = el()
        .size(28.0, 28.0)
        .center()
        .role("button")
        .label_static(t!("rune.permission.options"))
        .fill(p.q.submit)
        .child(icon(&ic::CHEVRON_DOWN, 14.0).color(p.q.submit_text));
    if live {
        arrow.hover(p.v2.contrast_hover).press(p.v2.contrast_pressed)
    } else {
        arrow.disabled(true).focusable(false).opacity(0.4)
    }
}

#[inline(never)]
fn permission_split_row(p: &Pal, main: El, arrow: El) -> El {
    row()
        .key("permission-split")
        .child(split_half(main, p, 6.0, false))
        .child(el().size(1.0, 28.0).fill(p.q.submit_text.alpha(0.22)))
        .child(split_half(arrow, p, 6.0, true))
}

#[inline(never)]
fn permission_patterns_list(p: &Pal, action: &str, lines: Vec<(String, Detail)>, limit: f32) -> (El, El) {
    let list = col()
        .key("permission-pattern-list")
        .w_full()
        .gap(6.0)
        .children(lines.into_iter().enumerate().map(|(i, (line, kind))| detail_row(p, action, i, line, kind)));
    (col().w_full().max_h(limit).scroll_edge_fade(12.0), list)
}

#[inline(never)]
fn permission_card_frame(
    p: &Pal,
    title: String,
    total: usize,
    said: String,
    details: Option<El>,
    (deny, approve): (El, El),
    fade: rune::Transition,
) -> El {
    let queue_counter = (total > 1)
        .then(|| opencode_i18n::t!("rune.permission.queue", current = 1, total = total));
    let mut prompt = row()
        .key("permission-prompt")
        .grow(1.0)
        .min_w(156.0)
        .gap(8.0)
        .center_y()
        .child(
            el().key("permission-icon")
                .size(ICON_W, 20.0)
                .center()
                .child(icon(&ic::WARNING, 16.0).color(p.warning)),
        )
        .child(
            text(title)
                .key("permission-title")
                .font(HINT)
                .color(p.muted)
                .shrink()
                .min_w(0.0)
                .wrap_anywhere(),
        );
    if let Some(count) = queue_counter {
        prompt = prompt.child(
            text(count)
                .key("permission-queue-count")
                .font(COUNTER)
                .color(p.muted),
        );
    }
    let footer = row()
        .key("permission-footer")
        .w_full()
        .flex_wrap()
        .justify_end()
        .gap(8.0)
        .center_y()
        .child(prompt)
        .child(
            row()
                .key("permission-actions")
                .gap(8.0)
                .flex_wrap()
                .justify_end()
                .child(deny)
                .child(approve),
        );
    col()
        .key(PERMISSION_FOCUS)
        .role("region")
        .labelled_by("permission-title")
        .description(said)
        .focusable(true)
        .tab_index(-1)
        .w_full()
        .padding(12.0)
        .gap(10.0)
        .radius(crate::composer::RADIUS)
        .fill(crate::composer::composer_fill(p))
        .box_shadow(Pal::ring_out(p.bg_base))
        .elevate(p.raised)
        .transition(fade)
        .children(details)
        .child(footer)
}

/// The approval covers future runs of the named automation rather than a single invocation.
pub fn automation_question(action: &str) -> String {
    match action {
        "read" => t!("rune.permission.automationRead").to_owned(),
        _ => t!("rune.permission.automation", action = action),
    }
}

fn question(action: &str, count: usize) -> String {
    match action {
        "shell" | "bash" if count > 1 => t!("rune.permission.commands"),
        "shell" | "bash" => t!("rune.permission.command"),
        "read" if count > 1 => t!("rune.permission.reads"),
        "read" => t!("rune.permission.read"),
        "edit" if count > 1 => t!("rune.permission.edits"),
        "edit" => t!("rune.permission.edit"),
        "external_directory" => t!("rune.permission.directory"),
        "webfetch" => t!("rune.permission.fetch"),
        "websearch" => t!("rune.permission.search"),
        "glob" => t!("rune.permission.glob"),
        "grep" => t!("rune.permission.grep"),
        "skill" => t!("rune.permission.skill"),
        "question" => t!("rune.permission.question"),
        "todowrite" => t!("rune.permission.todos"),
        "request_secret" => t!("rune.permission.secret"),
        "task" | "subagent" => t!("rune.permission.task"),
        _ => return t!("rune.permission.tool", action = action),
    }.to_owned()
}

/// Only shell commands and automation source are executable. Paths, URLs and tool
/// arguments are ordinary rows, even when they share a scroll area with code.
enum Detail {
    Text,
    Argument,
    Target,
    Code,
}

fn detail_row(p: &Pal, action: &str, index: usize, line: String, kind: Detail) -> El {
    let key = format!("pattern-{index}");
    let words = text(line).key(key).font(HINT).color(p.text).wrap_anywhere();
    match kind {
        Detail::Text => words.dir(Direction::Auto),
        Detail::Argument => words.dir(Direction::Ltr),
        Detail::Code => col().w_full().px(10.0).py(6.0).radius(6.0).fill(p.bg_base)
            .box_shadow(Pal::ring_in(p.border))
            .child(words.font(CODE).dir(Direction::Ltr)),
        Detail::Target => {
            let glyph = match action {
                "read" | "edit" => &ic::FILE_DOCUMENT,
                "external_directory" | "list" => &ic::FOLDER,
                "webfetch" => &ic::GLOBE,
                "websearch" | "glob" | "grep" => &ic::MAGNIFYING_GLASS,
                _ => return words.dir(Direction::Auto),
            };
            let dir = if action == "websearch" { Direction::Auto } else { Direction::Ltr };
            row().w_full().gap(8.0)
                .child(el().size(20.0, 20.0).center().child(icon(glyph, 16.0).color(p.icon_muted)))
                .child(words.shrink().min_w(0.0).dir(dir))
        }
    }
}

fn push_resources(lines: &mut Vec<(String, Detail)>, is_shell: bool, resources: Vec<String>) {
    if resources.is_empty() {
        return;
    }
    if is_shell {
        lines.push((resources.join("\n"), Detail::Code));
    } else {
        lines.extend(resources.into_iter().map(|resource| (resource, Detail::Target)));
    }
}

/// A nonempty `save` list in `packages/schema/src/permission.ts` offers a persistent choice.
/// Rune groups the approvals into a split button under the scrolling details so a long script
/// never pushes the controls away from the composer's bottom edge.
pub fn face<S: DockHost>(s: &S, p: &Pal) -> Option<Vec<El>> {
    let (
        Pending::Permission {
            id,
            session,
            action,
            resources,
            message,
            input,
            can_save,
            automation,
            ..
        },
        total,
    ) = active(s)?
    else {
        return None;
    };
    let title = if automation.is_some() { automation_question(&action) } else { question(&action, resources.len()) };
    let mut lines = Vec::new();
    if let Some(who) = origin(s, &session) {
        lines.push((who, Detail::Text));
    }
    if !message.is_empty() {
        lines.push((message, Detail::Text));
    }
    let is_shell = matches!(action.as_str(), "shell" | "bash");
    let wildcard_is_scope = is_shell || action == "external_directory";
    if let Some(job) = &automation {
        let schedule = job.trigger.as_ref().map(|trigger| s.dock_automation_schedule(trigger));
        let name = match (job.name.is_empty(), schedule) {
            (false, Some(when)) => format!("{} · {when}", job.name),
            (false, None) => job.name.clone(),
            (true, Some(when)) => when,
            (true, None) => String::new(),
        };
        if !name.is_empty() {
            lines.push((name, Detail::Text));
        }
        let has_command = !job.command.trim().is_empty();
        let has_code = !job.code.trim().is_empty();
        let has_prompt = !job.prompt.trim().is_empty();
        if has_command {
            lines.push((job.command.clone(), Detail::Code));
        }
        if has_code {
            lines.push((job.code.clone(), Detail::Code));
        }
        if has_prompt {
            lines.push((job.prompt.clone(), Detail::Text));
        }
        let has_input = !input.is_empty();
        lines.extend(input.into_iter().map(|arg| (arg, Detail::Argument)));
        // Fail closed: keep `resources` visible unless already shown verbatim inside the command
        // or code block (never matching a bare `*` as a substring, and never suppressing `*` for
        // `shell`, `bash`, or `external_directory`).
        let has_body = has_command || has_code || has_prompt;
        let placeholder = !wildcard_is_scope && resources == ["*"] && (has_body || has_input);
        if !placeholder && !resources.is_empty() {
            let remaining: Vec<String> = resources
                .into_iter()
                .filter(|r| {
                    let shown_in = |body: &str, non_empty: bool| {
                        non_empty && if r == "*" { body == "*" } else { body.contains(r.as_str()) }
                    };
                    !(is_shell && shown_in(&job.command, has_command)) && !shown_in(&job.code, has_code)
                })
                .collect();
            push_resources(&mut lines, is_shell, remaining);
        }
    } else {
        // Tool-wide requests (questions, todos, MCP calls) use "*" in place of a target.
        // Keep actual patterns such as a glob of "*" and shell/external_directory "*" visible.
        let placeholder = !wildcard_is_scope
            && resources == ["*"]
            && (!input.is_empty() || matches!(action.as_str(), "question" | "todowrite"));
        lines.extend(input.into_iter().map(|arg| (arg, Detail::Argument)));
        if !placeholder {
            push_resources(&mut lines, is_shell, resources);
        }
    }
    let said = lines.iter().map(|(line, _)| line.as_str()).collect::<Vec<_>>().join(". ");
    let details = (!lines.is_empty()).then(|| {
        let limit = s.dock_pane_h().map_or(PATTERNS_MAX_H, |h| (h * 0.4).min(PATTERNS_MAX_H));
        let (vp, list) = permission_patterns_list(p, &action, lines, limit);
        let scroll = crate::scroller::scroller("permission-patterns")
            .always_visible()
            .build::<S>(p, vp, list);
        col().key(format!("permission-{id}")).w_full().transition(face_transition(s.knobs())).child(scroll)
    });
    let live = !s.dock_busy(&id);
    let bound = super::BoundRequest::capture(s, &id, &session);
    s.dock().set_rendered(Some(super::RenderedDock {
        kind: super::DockKind::Permission,
        bound: std::rc::Rc::clone(&bound),
    }));
    let answer = |key: &str, label: &str, variant: Variant, decision: &'static str| {
        let bound = std::rc::Rc::clone(&bound);
        let b = button(p, key, label, variant, None, live);
        if live {
            b.on_press(move |s: &mut S, tx: &mut Tx| {
                if matches_bound(s, &bound) {
                    decide(s, &bound.id, decision, tx);
                }
            })
        } else {
            b
        }
    };
    let deny = answer("perm-deny", t!("ui.permission.deny"), Variant::Neutral, "reject");
    let approve = if !can_save {
        let label = if automation.is_some() { t!("rune.permission.allowAutomation") } else { t!("ui.permission.allowOnce") };
        answer("perm-once", label, Variant::Submit, "once")
    } else {
        let main = answer("perm-always", t!("ui.permission.allowAlways"), Variant::Submit, "always");
        let mut arrow = permission_split_arrow(p, live);
        if live {
            arrow = s.dock_permission_menu(&id, arrow);
        }
        permission_split_row(p, main, arrow)
    };
    let card = permission_card_frame(
        p,
        title,
        total,
        said,
        details,
        (deny, approve),
        face_transition(s.knobs()),
    );
    Some(vec![card])
}
