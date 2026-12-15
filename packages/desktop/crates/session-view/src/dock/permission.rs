//! The permission dock: Desktop's `session-permission-dock.tsx` in the composer's place. When the
//! open page's session (or a subagent under it) waits on a permission, the composer's surface
//! morphs into it the way it does for a question: a warning and "Permission required", what the
//! tool does when Desktop names it (else the tool's own name, `shell` for a command), the
//! request's message, the tool's arguments when it sends them, the patterns it asks for, then
//! Deny, Allow always and Allow once. Several wait one at a time in FIFO order; once shown, a
//! request stays pinned until resolved, cancelled, or switched away from (with a queue counter
//! when more than one waits and an origin label when a subagent asks). With auto-accept on it
//! never shows unless the request is marked `required`.
//!
//! A press claims the request: its buttons go off until the server takes the reply, then the dock
//! goes and the next queued request (or the composer with its draft) takes its place
//! (`permission-machine.ts`).

use opencode_kit::model::{FileChangeStatus, Pending, PermissionFile};
use rune::{El, TextStyle, Tx, col, el, icon, row, spacer, text};
use rune_theme_opencode::icons as ic;

use super::{DockHost, DockPendingStamp, Variant, button, face_transition, morph};
use crate::palette::{Elevate as _, Pal};

/// `permission-header-title`: 13 px Inter optical 530/440 on the base line height.
const TITLE: TextStyle = TextStyle::new(13.0, 530.0).lh(20.0).tracking(-0.04);
const HINT: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);
/// Queue position (`1 of 3`): muted tabular digits so width stays steady as the queue drains.
const COUNTER: TextStyle = TextStyle::new(12.0, 440.0).lh(20.0).features("\"tnum\"");
/// `permission-action`, `permission-input code` and `permission-patterns code`.
const CODE: TextStyle = TextStyle::new(13.0, 440.0).mono().lh(20.0).tracking(-0.04);
/// The icon's column; the title and everything under it start past it and the gap.
const ICON_W: f32 = 20.0;
const INDENT: f32 = ICON_W + 8.0;
/// A long list of patterns scrolls inside the dock past this height (`message-part.css:1748`, `opencode#68043`).
const PATTERNS_MAX_H: f32 = 240.0;
/// The tool's arguments scroll past this (`permission-input`'s `max-height`).
const INPUT_MAX_H: f32 = 160.0;
/// Diff previews in edit permission requests scroll past this height.
const FILES_MAX_H: f32 = 240.0;
/// Card-wide preview budgets so multi-file ACP edit approvals stay bounded per frame.
const MAX_PREVIEW_FILES: usize = 8;
const MAX_CARD_PREVIEW_LINES: usize = 240;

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

/// Pending permissions eligible for the active page, in FIFO arrival order. A subagent's page
/// shows its own and its descendants'.
fn queue<S: DockHost>(s: &S) -> Vec<Pending> {
    let Some(id) = s.active_session_id() else {
        return Vec::new();
    };
    let pending = s.dock_pending(id);
    if pending.is_empty() {
        return pending;
    }
    let mut child = None;
    // `model.ts:154-156` (`opencode#67687`): requests with `metadata.required === true` bypass auto-accept.
    pending
        .into_iter()
        .filter(|p| {
            matches!(p, Pending::Permission { session, required, .. } if *required || !s.dock_auto_accept(session))
                && (!*child.get_or_insert_with(|| s.dock_parent(id).is_some()) || under(s, p.session(), id))
        })
        .collect()
}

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
    let pending = s.dock_pending(session);
    if pending.is_empty() {
        if let Some(stamp) = stamp {
            let aa = auto_accept.unwrap_or_else(|| s.dock_auto_accept(session));
            record_settled(s.dock(), session, stamp, aa, None);
        }
        if matches!(s.dock().permission, QueueState::Empty) {
            return false;
        }
        s.dock_mut().permission = QueueState::Empty;
        return true;
    }
    let auto_accept = auto_accept.unwrap_or_else(|| s.dock_auto_accept(session));
    let mut child = None;
    let pinned = match &s.dock().permission {
        QueueState::Showing {
            session: cur,
            request_id,
        } if cur == session => Some(request_id.as_str()),
        _ => None,
    };
    let mut first: Option<&str> = None;
    for p in &pending {
        if !matches!(p, Pending::Permission { session: req_session, required, .. } if *required || !s.dock_auto_accept(req_session))
        {
            continue;
        }
        if *child.get_or_insert_with(|| s.dock_parent(session).is_some())
            && !under(s, p.session(), session)
        {
            continue;
        }
        if pinned == Some(p.id()) {
            if let Some(stamp) = stamp {
                record_settled(s.dock(), session, stamp, auto_accept, pinned);
            }
            return false;
        }
        if first.is_none() {
            first = Some(p.id());
        }
    }
    let next = match first {
        Some(request_id) => QueueState::Showing {
            session: session.to_owned(),
            request_id: request_id.to_owned(),
        },
        None => {
            if matches!(s.dock().permission, QueueState::Empty) {
                if let Some(stamp) = stamp {
                    record_settled(s.dock(), session, stamp, auto_accept, None);
                }
                return false;
            }
            QueueState::Empty
        }
    };
    if let Some(stamp) = stamp {
        let next_pinned = match &next {
            QueueState::Empty => None,
            QueueState::Showing { request_id, .. } => Some(request_id.as_str()),
        };
        record_settled(s.dock(), session, stamp, auto_accept, next_pinned);
    }
    s.dock_mut().permission = next;
    true
}

/// The currently shown permission and total queued count for the open page: `None` while a
/// question stands in the composer's place or no permission waits. Keeps the pinned request until
/// it leaves the queue, then advances to the oldest remaining request in FIFO order.
fn active<S: DockHost>(s: &S) -> Option<(Pending, usize)> {
    let id = s.active_session_id()?;
    if super::question::id(s).is_some() {
        return None;
    }
    let asks = queue(s);
    let total = asks.len();
    if total == 0 {
        return None;
    }
    let pinned = match &s.dock().permission {
        QueueState::Showing {
            session,
            request_id,
        } if session == id => asks.iter().position(|p| p.id() == request_id),
        _ => None,
    };
    let idx = pinned.unwrap_or(0);
    asks.into_iter().nth(idx).map(|p| (p, total))
}

/// The permission the open page shows: none while a question stands in the composer's place or
/// auto-accept answers them. A subagent's page shows its own and its subagents'.
pub fn asked<S: DockHost>(s: &S) -> Option<Pending> {
    active(s).map(|(p, _)| p)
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
    let mut at = Some(session.to_owned());
    for _ in 0..32 {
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
fn permission_input_list(p: &Pal, input: &[String]) -> (El, El) {
    let list = col()
        .key("permission-input-list")
        .w_full()
        .gap(2.0)
        .children(input.iter().enumerate().map(|(i, line)| {
            text(line.clone())
                .key(format!("input-{i}"))
                .font(CODE)
                .color(p.muted)
                .wrap_anywhere()
        }));
    (col().w_full().max_h(INPUT_MAX_H).mt(8.0), list)
}

#[inline(never)]
fn permission_patterns_list(p: &Pal, resources: &[String]) -> (El, El) {
    let list = col()
        .key("permission-pattern-list")
        .w_full()
        .gap(6.0)
        .pt(1.0)
        .pb(8.0)
        .children(resources.iter().enumerate().map(|(i, r)| {
            text(r.clone())
                .key(format!("pattern-{i}"))
                .font(CODE)
                .color(p.text)
                .wrap_anywhere()
        }));
    (
        col()
            .w_full()
            .max_h(PATTERNS_MAX_H)
            .scroll_edge_fade(16.0)
            .mt(8.0)
            .mb(12.0),
        list,
    )
}

struct PermissionCardSpec<'a> {
    id: &'a str,
    action: &'a str,
    message: &'a str,
    input: &'a [String],
    resources: &'a [String],
    origin: Option<String>,
    total: usize,
    fade: rune::Transition,
}

#[inline(never)]
fn permission_file_card(p: &Pal, idx: usize, f: &PermissionFile, line_budget: usize) -> (El, usize) {
    let added = f.status == Some(FileChangeStatus::Added);
    let deleted = f.status == Some(FileChangeStatus::Deleted);
    let plain_add = added && f.deletions == 0;
    let mut header = row()
        .key("file-header")
        .w_full()
        .min_h(28.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .corners([6.0, 6.0, 0.0, 0.0])
        .fill(p.layer1)
        .border_sides([0.0, 0.0, 1.0, 0.0], p.border)
        .child(
            text(f.file.clone())
                .key("file-path")
                .font(CODE)
                .color(p.text)
                .truncate_fade()
                .shrink()
                .min_w(0.0),
        )
        .child(spacer().min_w(0.0));
    if added {
        header = header.child(
            text(opencode_i18n::t!("ui.patch.action.created"))
                .key("file-status")
                .font(COUNTER)
                .color(p.diff.add_icon),
        );
    } else if deleted {
        header = header.child(
            text(opencode_i18n::t!("ui.patch.action.deleted"))
                .key("file-status")
                .font(COUNTER)
                .color(p.diff.del_icon),
        );
    } else if f.additions > 0 || f.deletions > 0 {
        let mut counts = row().key("file-counts").gap(6.0).center_y();
        if f.additions > 0 {
            counts = counts.child(text(format!("+{}", f.additions)).font(COUNTER).color(p.diff.add_icon));
        }
        if f.deletions > 0 {
            counts = counts.child(text(format!("-{}", f.deletions)).font(COUNTER).color(p.diff.del_icon));
        }
        header = header.child(counts);
    }
    let (body, rendered) = crate::tools::diff::preview_patch(
        p,
        &f.file,
        added,
        deleted,
        f.preview_patch(),
        f.preview_omitted,
        line_budget,
        plain_add,
        6.0,
    );
    let card = col()
        .key(format!("perm-file-{idx}"))
        .w_full()
        .radius(6.0)
        .border(1.0, p.border)
        .child(header)
        .child(body);
    (card, rendered)
}

#[inline(never)]
fn permission_files_list(p: &Pal, files: &[PermissionFile]) -> (El, El) {
    let mut remaining_lines = MAX_CARD_PREVIEW_LINES;
    let mut shown_files = 0usize;
    let mut cards = Vec::with_capacity(files.len().min(MAX_PREVIEW_FILES));
    for (i, f) in files.iter().enumerate() {
        if shown_files >= MAX_PREVIEW_FILES || remaining_lines == 0 {
            break;
        }
        let (card, used) = permission_file_card(p, i, f, remaining_lines);
        cards.push(card);
        shown_files += 1;
        remaining_lines = remaining_lines.saturating_sub(used.max(1));
    }
    let mut list = col().key("permission-files-list").w_full().gap(8.0).pb(4.0).children(cards);
    if shown_files < files.len() {
        let more = files.len() - shown_files;
        list = list.child(
            text(format!("… +{more}"))
                .key("permission-files-more")
                .font(HINT)
                .color(p.muted),
        );
    }
    (col().w_full().max_h(FILES_MAX_H).mt(8.0).mb(4.0), list)
}

#[inline(never)]
fn permission_card_frame(
    p: &Pal,
    spec: PermissionCardSpec<'_>,
    input_el: Option<El>,
    patterns_el: Option<El>,
    files_el: Option<El>,
    actions: (El, Option<El>, El),
) -> El {
    let queue_counter = (spec.total > 1)
        .then(|| opencode_i18n::t!("rune.permission.queue", current = 1, total = spec.total));
    let said = spec
        .origin
        .as_deref()
        .into_iter()
        .chain([
            description(spec.action).unwrap_or_else(|| crate::turns::tool_title(spec.action)),
            spec.message,
        ])
        .chain(spec.input.iter().map(String::as_str))
        .chain(spec.resources.iter().map(String::as_str))
        .filter(|w| !w.trim().is_empty())
        .collect::<Vec<_>>()
        .join(". ");
    let mut header = row()
        .key("permission-header")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            el().key("permission-icon")
                .size(ICON_W, 20.0)
                .center()
                .child(icon(&ic::WARNING, 16.0).color(p.warning)),
        )
        .child(
            text(opencode_i18n::t!("notification.permission.title"))
                .key("permission-title")
                .font(TITLE)
                .color(p.text)
                .shrink(),
        )
        .children(spec.origin.map(|who| {
            row()
                .key("permission-origin")
                .gap(6.0)
                .center_y()
                .shrink()
                .min_w(0.0)
                .child(text("·").font(HINT).color(p.faint))
                .child(
                    text(who)
                        .key("permission-origin-label")
                        .font(HINT)
                        .color(p.muted)
                        .truncate_fade()
                        .shrink()
                        .min_w(0.0),
                )
        }));
    if let Some(count) = queue_counter {
        header = header.child(spacer().min_w(0.0)).child(
            text(count)
                .key("permission-queue-count")
                .font(COUNTER)
                .color(p.muted),
        );
    }
    let what = match description(spec.action) {
        Some(d) => text(d)
            .key("permission-hint")
            .font(HINT)
            .color(p.muted)
            .wrap(),
        None => text(spec.action.to_owned())
            .key("permission-action")
            .font(CODE)
            .color(p.text)
            .wrap_anywhere(),
    };
    let message_el = (!spec.message.is_empty()).then(|| {
        text(spec.message.to_owned())
            .key("permission-message")
            .font(HINT)
            .color(p.muted)
            .wrap()
    });
    let body = col()
        .key("permission")
        .w_full()
        .px(16.0)
        .pt(14.0)
        .gap(12.0)
        .child(header)
        .child(
            col()
                .key(format!("permission-{}", spec.id))
                .w_full()
                .pl(INDENT)
                .gap(4.0)
                .transition(spec.fade)
                .child(what)
                .children(message_el)
                .children(input_el)
                .children(patterns_el)
                .children(files_el),
        );
    let footer = row()
        .key("permission-footer")
        .w_full()
        .padding(8.0)
        .center_y()
        .child(spacer())
        .child(
            row()
                .key("permission-actions")
                .gap(8.0)
                .child(actions.0)
                .children(actions.1)
                .child(actions.2),
        );
    col()
        .key(PERMISSION_FOCUS)
        .role("region")
        .labelled_by("permission-title")
        .description(said)
        .focusable(true)
        .tab_index(-1)
        .w_full()
        .radius(crate::composer::RADIUS)
        .fill(crate::composer::composer_fill(p))
        .box_shadow(Pal::ring_out(p.bg_base))
        .elevate(p.raised)
        .transition(spec.fade)
        .child(body)
        .child(footer)
}

/// The permission's face of the composer surface: header and patterns, then the answers.
pub fn face<S: DockHost>(s: &S, p: &Pal) -> Option<Vec<El>> {
    let (
        Pending::Permission {
            id,
            session,
            action,
            resources,
            message,
            input,
            files,
            can_save,
            ..
        },
        total,
    ) = active(s)?
    else {
        return None;
    };
    let origin = origin(s, &session);
    let input_el = (!input.is_empty()).then(|| {
        let (vp, list) = permission_input_list(p, &input);
        crate::scroller::scroller("permission-input").build::<S>(p, vp, list)
    });
    let patterns_el = (!resources.is_empty()).then(|| {
        let (vp, list) = permission_patterns_list(p, &resources);
        crate::scroller::scroller("permission-patterns")
            .always_visible()
            .build::<S>(p, vp, list)
    });
    let files_el = (!files.is_empty()).then(|| {
        let (vp, list) = permission_files_list(p, &files);
        crate::scroller::scroller("permission-files")
            .always_visible()
            .build::<S>(p, vp, list)
    });
    let live = !s.dock_busy(&id);
    let answer = |key: &str, label: &str, variant: Variant, decision: &'static str| {
        let id = id.clone();
        let b = button(p, key, label, variant, None, live);
        if live {
            b.on_press(move |s: &mut S, tx: &mut Tx| decide(s, &id, decision, tx))
        } else {
            b
        }
    };
    let actions = (
        answer(
            "perm-deny",
            opencode_i18n::t!("ui.permission.deny"),
            Variant::Ghost,
            "reject",
        ),
        can_save.then(|| {
            answer(
                "perm-always",
                opencode_i18n::t!("ui.permission.allowAlways"),
                Variant::Neutral,
                "always",
            )
        }),
        answer(
            "perm-once",
            opencode_i18n::t!("ui.permission.allowOnce"),
            Variant::Submit,
            "once",
        ),
    );
    let card = permission_card_frame(
        p,
        PermissionCardSpec {
            id: &id,
            action: &action,
            message: &message,
            input: &input,
            resources: &resources,
            origin,
            total,
            fade: face_transition(s.knobs()),
        },
        input_el,
        patterns_el,
        files_el,
        actions,
    );
    Some(vec![card])
}
