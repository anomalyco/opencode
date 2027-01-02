//! The permission dock replaces the composer while a tool waits for approval.
//! Requests appear in FIFO order and stay pinned until resolved, cancelled, or switched away
//! from. Show a queue counter when more than one waits and an origin label when a subagent asks.
//! With auto-accept on, only requests marked `required` appear.
//!
//! A press claims the request: its buttons go off until the server takes the reply, then the dock
//! goes and the next queued request (or the composer with its draft) takes its place
//! (`permission-machine.ts`).

use opencode_i18n::t;
use opencode_kit::model::{Pending, PermissionAutomation, PermissionInput, capitalize};
use opencode_ui::focus::split_half;
use rune::{Direction, El, TextStyle, Transition, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::{DockHost, Variant, button, face_transition, ops, submit_chrome, submit_hover};
use crate::focus::FocusExt;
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
        details: Details,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Details {
    Summary,
    Raw,
}

impl QueueState {
    pub fn expanded(&self) -> bool {
        matches!(self, Self::Showing { details: Details::Raw, .. })
    }
}

/// Events that advance [`QueueState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueEvent<'a> {
    ToggleDetails,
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
/// pinned request or its detail view changed.
pub fn step(state: &mut QueueState, event: QueueEvent<'_>) -> bool {
    let next = match event {
        QueueEvent::ToggleDetails => {
            let QueueState::Showing { details, .. } = state else {
                return false;
            };
            *details = match details {
                Details::Summary => Details::Raw,
                Details::Raw => Details::Summary,
            };
            return true;
        }
        QueueEvent::Clear => QueueState::Empty,
        QueueEvent::Sync { session: None, .. } | QueueEvent::Sync { queue: &[], .. } => {
            QueueState::Empty
        }
        QueueEvent::Sync {
            session: Some(session),
            queue,
        } => {
            if let QueueState::Showing { session: cur, request_id, .. } = state
                && cur == session && queue.contains(&request_id.as_str())
            {
                return false;
            }
            QueueState::Showing {
                session: session.to_owned(),
                request_id: queue[0].to_owned(),
                details: Details::Summary,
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
                ..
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

pub(super) fn is_settled(dock: &super::Dock, session: &str, stamp: u64, auto_accept: bool) -> bool {
    dock.permission_sync.borrow().as_ref().is_some_and(|e| {
        e.stamp == stamp
            && e.auto_accept == auto_accept
            && e.session == session
            && queue_matches(&dock.permission, session, e.pinned.as_deref())
    })
}

pub(super) fn record_settled(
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

pub(super) fn clear_settled(dock: &super::Dock) {
    if dock.permission_sync.borrow().is_some() {
        *dock.permission_sync.borrow_mut() = None;
    }
}

/// Reconciles the pinned permission request with the active session's FIFO queue. Only writes to
/// `Dock` when the state actually changes so idle frames never dirty the tracked dock slot.
#[inline]
pub fn sync<S: DockHost>(s: &mut S) -> bool {
    ops::perm_sync(s)
}

/// The permission the open page shows: none while a question stands in the composer's place or
/// auto-accept answers them. A subagent's page shows its own and its subagents'.
#[inline]
pub fn asked<S: DockHost>(s: &S) -> Option<Pending> {
    ops::perm_asked(s)
}

/// Active permission id only when it is both the displayed dock face and the exact permission
/// currently rendered in this window (matching server, active session, id, and request session).
#[inline]
pub fn rendered_id<S: DockHost>(s: &S) -> Option<String> {
    ops::perm_rendered_id(s)
}

/// Display label identifying the subagent session that raised a permission request when it
/// differs from the currently viewed session.
#[inline]
pub fn origin<S: DockHost>(s: &S, request_session: &str) -> Option<String> {
    ops::perm_origin(s, request_session)
}

/// A press on the dock: the reply goes, the queue advances if already settled, and the composer
/// (or the next request) takes the dock's place.
#[inline]
pub fn decide<S: DockHost>(s: &mut S, id: &str, decision: &str, tx: &mut Tx) {
    ops::perm_decide(s, id, decision, tx);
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
    let arrow = if live {
        arrow.hover(submit_hover(p)).press(p.v2.contrast_pressed)
    } else {
        arrow.disabled(true).focusable(false).opacity(0.4)
    };
    submit_chrome(arrow, p, true)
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
    title: El,
    total: usize,
    said: String,
    mut details: Option<El>,
    script: Option<El>,
    source: Option<El>,
    (deny, approve): (El, El),
    fade: rune::Transition,
) -> El {
    let queue_counter = (total > 1)
        .then(|| opencode_i18n::t!("rune.permission.queue", current = 1, total = total));
    let heading = title.key("permission-title").shrink().min_w(0.0).wrap_anywhere();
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
        .child(if source.is_some() {
            heading.font(TextStyle::new(13.0, 560.0).lh(20.0)).color(p.text)
        } else {
            heading.font(HINT).color(p.muted)
        });
    if let Some(count) = queue_counter {
        prompt = prompt.child(
            text(count)
                .key("permission-queue-count")
                .font(COUNTER)
                .color(p.muted),
        );
    }
    let footer = row().key("permission-footer").w_full().flex_wrap().justify_end().gap(8.0).center_y();
    let mut header = None;
    let mut footer = if let Some(source) = source {
        let heading = row().center_y().gap(8.0).child(prompt).child(source);
        if let Some(script) = script {
            header = Some(heading.w_full());
            let body = col().grow(1.0).min_w(0.0).gap(10.0).children(details).child(script);
            details = Some(row().w_full().child(el().w(ICON_W + 8.0)).child(body));
            footer
        } else if let Some(details) = details.take() {
            header = Some(heading.w_full());
            footer.child(row().grow(1.0).min_w(200.0).child(el().w(ICON_W + 8.0)).child(details.grow(1.0).min_w(0.0).shrink()))
        } else {
            footer.child(heading.grow(1.0).min_w(250.0))
        }
    } else {
        footer.child(prompt)
    };
    footer = footer.child(
        row()
            .key("permission-actions")
            .gap(8.0)
            .flex_wrap()
            .justify_end()
            .child(deny)
            .child(approve),
    );
    let card = col()
        .key(PERMISSION_FOCUS)
        .role("region")
        .labelled_by("permission-title")
        .description(said)
        .focusable(true)
        .tab_index(-1)
        .focus_default(p)
        .landmark_entry()
        .w_full()
        .padding(12.0)
        .gap(10.0)
        .radius(crate::composer::RADIUS)
        .transition(fade)
        .children(header)
        .children(details)
        .child(footer);
    if opencode_ui::glass::is_active() {
        opencode_ui::glass::apply(card, opencode_ui::glass::GlassTier::Popover)
    } else {
        card.fill(crate::composer::composer_fill(p))
            .box_shadow(Pal::ring_out(p.bg_base))
            .elevate(p.raised)
    }
}

/// The approval covers future runs of the named automation rather than a single invocation.
pub fn automation_question(action: &str) -> String {
    let action = action.trim();
    match action {
        "" => t!("rune.permission.allowAutomation").to_owned(),
        "read" => t!("rune.permission.automationRead").to_owned(),
        _ => t!("rune.permission.automation", action = action),
    }
}

fn question(action: &str, count: usize) -> String {
    let action = action.trim();
    match action {
        "" => t!("notification.permission.title"),
        "shell" | "bash" if count > 1 => t!("rune.permission.commands"),
        "shell" | "bash" => t!("rune.permission.command"),
        "read" if count > 1 => t!("rune.permission.reads"),
        "read" => t!("rune.permission.read"),
        "edit" if count > 1 => t!("rune.permission.edits"),
        "edit" => t!("rune.permission.edit"),
        "external_directory" => t!("rune.permission.directory"),
        "webfetch" => t!("rune.permission.fetch"),
        "opencode_api" => t!("rune.permission.api"),
        "websearch" => t!("rune.permission.search"),
        "glob" => t!("rune.permission.glob"),
        "grep" => t!("rune.permission.grep"),
        "skill" => t!("rune.permission.skill"),
        "question" => t!("rune.permission.question"),
        "todowrite" => t!("rune.permission.todos"),
        "task" | "subagent" => t!("rune.permission.task"),
        _ => return t!("rune.permission.tool", action = action),
    }.to_owned()
}

/// Only shell commands and automation source are executable. Paths, URLs and tool
/// arguments are ordinary rows, even when they share a scroll area with code.
enum Detail {
    Summary,
    Text,
    Argument,
    Target,
    Code,
}

fn detail_row(p: &Pal, action: &str, index: usize, line: String, kind: Detail) -> El {
    let key = format!("pattern-{index}");
    let words = text(line).key(key).font(HINT).color(p.text).wrap_anywhere();
    match kind {
        Detail::Summary => words.color(p.muted).dir(Direction::Auto),
        Detail::Text => words.dir(Direction::Auto),
        Detail::Argument => words.dir(Direction::Ltr),
        Detail::Code => col().w_full().px(10.0).py(6.0).radius(6.0).fill(if opencode_ui::glass::is_active() { p.code_bg } else { p.bg_base })
            .box_shadow(Pal::ring_in(p.border))
            .child(words.font(CODE).dir(Direction::Ltr)),
        Detail::Target => {
            let glyph = match action {
                "read" | "edit" => &ic::FILE_DOCUMENT,
                "external_directory" | "list" => &ic::FOLDER,
                "webfetch" | "opencode_api" => &ic::GLOBE,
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

#[inline(never)]
fn build_permission_details(
    action: &str,
    who: Option<String>,
    message: String,
    input: Option<&PermissionInput>,
    expanded: bool,
    resources: Vec<String>,
    automation: Option<&PermissionAutomation>,
    schedule: Option<String>,
) -> (String, Vec<(String, Detail)>, String) {
    let title = match input {
        _ if automation.is_some() => automation_question(action),
        Some(PermissionInput::Publish { title, .. }) =>
            t!("rune.permission.publish", title = crate::tools::plain::one_line(title)),
        _ => question(action, resources.len()),
    };
    let args = match input {
        Some(PermissionInput::Arguments(args)) => args.as_slice(),
        _ => &[],
    };
    let raw_args = args.iter().map(|(key, value)| (format!("{key}: {value}"), Detail::Argument));
    let mut lines = Vec::new();
    if let Some(who) = who {
        lines.push((who, Detail::Text));
    }
    if !message.is_empty() {
        lines.push((message, Detail::Text));
    }
    let is_shell = matches!(action, "shell" | "bash");
    let wildcard_is_scope = is_shell || action == "external_directory";
    if let Some(job) = automation {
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
        if has_prompt {
            lines.push((job.prompt.clone(), Detail::Text));
        }
        let has_input = !args.is_empty();
        lines.extend(raw_args);
        let placeholder = !wildcard_is_scope && resources == ["*"] && (has_command || has_prompt || has_input);
        // Code automations request the catch-all followed by scoped ask rules.
        // Those rules still need approval at run time, even if the script mentions them.
        if has_code && let [scope, asks @ ..] = resources.as_slice() && scope == "*" {
            let target = match action {
                "read" => t!("rune.permission.allFiles"),
                _ => t!("rune.permission.allResources"),
            };
            lines.push((target.to_owned(), Detail::Target));
            if !asks.is_empty() {
                lines.push((t!("rune.permission.stillAsk", patterns = asks.join(", ")), Detail::Summary));
            }
        } else if !placeholder {
            // Keep shell scopes visible unless the command already shows them verbatim.
            // A literal `*` must match the entire command.
            let remaining = resources
                .into_iter()
                .filter(|r| {
                    let shown = if r == "*" { job.command == "*" } else { job.command.contains(r.as_str()) };
                    !(is_shell && has_command && shown)
                })
                .collect();
            push_resources(&mut lines, is_shell, remaining);
        }
    } else if let Some(PermissionInput::Publish { title, provider, destination, visibility }) = input {
        if expanded {
            lines.push((action.to_owned(), Detail::Argument));
            lines.push((title.clone(), Detail::Text));
            push_resources(&mut lines, false, resources);
        } else {
            let target = destination.strip_prefix(provider).and_then(|s| s.strip_prefix(':')).unwrap_or(destination);
            let target = crate::media::parse::middle_truncate(target, 22);
            match visibility.as_str() {
                "private" => lines.push((t!("rune.permission.private", destination = target), Detail::Summary)),
                "public" => lines.push((t!("rune.permission.public", destination = target), Detail::Summary)),
                _ => push_resources(&mut lines, false, resources),
            }
        }
    } else {
        if expanded {
            lines.push((action.to_owned(), Detail::Argument));
            lines.extend(raw_args);
        } else if !args.is_empty() {
            let summary = args.iter().map(|(key, value)| {
                let label = capitalize(&key.replace('_', " "));
                match label.strip_suffix(" id") {
                    Some(name) => format!("{name} ID: {value}"),
                    None if key == "id" => format!("ID: {value}"),
                    None => format!("{label}: {value}"),
                }
            }).collect::<Vec<_>>().join("  ·  ");
            lines.push((summary, Detail::Summary));
        }
        // Tool-wide requests (questions, todos, MCP calls) use "*" in place of a target.
        // Keep actual patterns such as a glob of "*" and shell/external_directory "*" visible.
        let placeholder = !wildcard_is_scope
            && resources == ["*"]
            && (input.is_some() || matches!(action, "question" | "todowrite"));
        if !placeholder {
            push_resources(&mut lines, is_shell, resources);
        }
    }
    let said = lines.iter().map(|(line, _)| line.as_str()).collect::<Vec<_>>().join(". ");
    (title, lines, said)
}

mod face_ops {
    use std::rc::Rc;

    use opencode_kit::model::{AutomationTrigger, Pending};
    use rune::{El, Tx};
    use rune_knobs::Knobs;

    use super::decide;
    use crate::TimelineHost;
    use crate::dock::{BoundRequest, Dock, DockHost, ops};
    use crate::palette::Pal;

    pub(super) trait PermFaceOps: 'static {
        fn active(&self) -> Option<(Pending, usize)>;
        fn origin(&self, session: &str) -> Option<String>;
        fn schedule(&self, trigger: &AutomationTrigger) -> String;
        fn pane_h(&self) -> Option<f32>;
        fn build_scroller(&self, p: &Pal, key: &str, vp: El, list: El) -> El;
        fn knobs(&self) -> &Knobs;
        fn reduced_motion(&self) -> bool;
        fn busy(&self, id: &str) -> bool;
        fn capture_bound(&self, id: &str, session: &str) -> Rc<BoundRequest>;
        fn dock(&self) -> &Dock;
        fn wire_answer(&self, b: El, bound: Rc<BoundRequest>, decision: &'static str, primary: bool) -> El;
        fn wire_details(&self, b: El, bound: Rc<BoundRequest>, primary: bool) -> El;
        fn permission_menu(&self, id: &str, arrow: El) -> El;
    }

    const _: Option<&dyn PermFaceOps> = None;

    impl<S: DockHost> PermFaceOps for S {
        fn active(&self) -> Option<(Pending, usize)> { ops::perm_active(self) }
        fn origin(&self, session: &str) -> Option<String> { ops::perm_origin(self, session) }
        fn schedule(&self, trigger: &AutomationTrigger) -> String {
            <S as DockHost>::dock_automation_schedule(self, trigger)
        }
        fn pane_h(&self) -> Option<f32> { <S as DockHost>::dock_pane_h(self) }
        fn build_scroller(&self, p: &Pal, key: &str, vp: El, list: El) -> El {
            crate::scroller::scroller(key).always_visible().build::<S>(p, vp, list)
        }
        fn knobs(&self) -> &Knobs { <S as TimelineHost>::knobs(self) }
        fn reduced_motion(&self) -> bool { <S as TimelineHost>::reduced_motion(self) }
        fn busy(&self, id: &str) -> bool { <S as DockHost>::dock_busy(self, id) }
        fn capture_bound(&self, id: &str, session: &str) -> Rc<BoundRequest> {
            ops::bound_capture(self, id, session)
        }
        fn dock(&self) -> &Dock { <S as DockHost>::dock(self) }
        fn wire_answer(&self, b: El, bound: Rc<BoundRequest>, decision: &'static str, primary: bool) -> El {
            b.on_press(move |s: &mut S, tx: &mut Tx| {
                let ok = if primary { ops::perm_matches_bound(s, &bound) } else { ops::perm_matches_session_bound(s, &bound) };
                if ok { decide(s, &bound.id, decision, tx); }
            })
        }
        fn wire_details(&self, b: El, bound: Rc<BoundRequest>, primary: bool) -> El {
            b.on_press(move |s: &mut S, tx: &mut Tx| {
                let ok = if primary { ops::perm_matches_bound(s, &bound) } else { ops::perm_matches_session_bound(s, &bound) };
                if ok {
                    super::step(&mut s.dock_mut().permission, super::QueueEvent::ToggleDetails);
                    tx.animated();
                }
            })
        }
        fn permission_menu(&self, id: &str, arrow: El) -> El {
            <S as DockHost>::dock_permission_menu(self, id, arrow)
        }
    }
}

#[inline(never)]
fn face_inner(s: &dyn face_ops::PermFaceOps, p: &Pal) -> Option<Vec<El>> {
    let (request, total) = s.active()?;
    let who = s.origin(request.session());
    card_inner(s, p, request, total, who, true)
}

#[inline(never)]
fn card_inner(
    s: &dyn face_ops::PermFaceOps,
    p: &Pal,
    request: Pending,
    total: usize,
    who: Option<String>,
    primary: bool,
) -> Option<Vec<El>> {
    let Pending::Permission {
        id, session, action, resources, message, input, can_save, automation, ..
    } = request else {
        return None;
    };
    let schedule = automation
        .as_ref()
        .and_then(|job| job.trigger.as_ref())
        .map(|trigger| s.schedule(trigger));
    let code = automation.as_ref().map(|job| job.code.as_str()).filter(|code| !code.trim().is_empty());
    let source = match input.as_deref() {
        _ if code.is_some() => Some(t!("rune.permission.script").to_owned()),
        _ if automation.is_some() => None,
        Some(PermissionInput::Publish { provider, .. }) if !provider.is_empty() => Some(capitalize(provider)),
        Some(_) => Some(t!("rune.permission.details").to_owned()),
        None => None,
    };
    let expanded = source.is_some() && s.dock().permission.expanded();
    let (title, lines, mut said) = build_permission_details(
        &action, who, message, input.as_deref(), expanded, resources, automation.as_deref(), schedule,
    );
    let limit = s.pane_h().map_or(PATTERNS_MAX_H, |h| (h * 0.4).min(PATTERNS_MAX_H));
    let script = code.filter(|_| expanded).map(|code| {
        said.push_str(". ");
        said.push_str(code);
        let vp = col().w_full().max_h(limit * 0.75).scroll_edge_fade(12.0);
        let body = detail_row(p, &action, lines.len(), code.to_owned(), Detail::Code);
        s.build_scroller(p, "permission-script", vp, body)
    });
    let fade = || {
        if s.reduced_motion() || opencode_ui::style::settled_software() {
            Transition::none()
        } else {
            face_transition(s.knobs())
        }
    };
    let details = (!lines.is_empty()).then(|| {
        let height = if script.is_some() { limit.min(PATTERNS_MAX_H * 0.5) } else { limit };
        let (vp, list) = permission_patterns_list(p, &action, lines, height);
        let scroll = s.build_scroller(p, "permission-patterns", vp, list);
        col().key(format!("permission-{id}")).w_full().transition(fade()).child(scroll)
    });
    let live = !s.busy(&id);
    let bound = s.capture_bound(&id, &session);
    if primary {
        s.dock().set_rendered(Some(super::RenderedDock {
            kind: super::DockKind::Permission,
            bound: std::rc::Rc::clone(&bound),
        }));
    }
    let answer = |key: &str, label: &str, variant: Variant, decision: &'static str| {
        let b = button(p, key, label, variant, None, live);
        if live { s.wire_answer(b, std::rc::Rc::clone(&bound), decision, primary) } else { b }
    };
    let deny = answer("perm-deny", t!("ui.permission.deny"), Variant::Neutral, "reject");
    let approve = if !can_save {
        let label = if automation.is_some() { t!("rune.permission.allowAutomation") } else { t!("ui.permission.allowOnce") };
        answer("perm-once", label, Variant::Submit, "once")
    } else {
        let main = answer("perm-once", t!("ui.permission.allowOnce"), Variant::Submit, "once");
        let mut arrow = permission_split_arrow(p, live);
        if live {
            arrow = s.permission_menu(&id, arrow);
        }
        permission_split_row(p, main, arrow)
    };
    let source = source.map(|label| {
        let button = row().key("perm-details").role("button")
            .label(if code.is_some() { label.clone() } else { t!("rune.permission.detailsFor", action = action.as_str()) })
            .expanded(expanded).gap(4.0).center_y().max_w(176.0).shrink().min_w(0.0).radius(4.0)
            .child(text(label).font(HINT).color(p.muted).wrap_anywhere().shrink().min_w(0.0).dir(Direction::Ltr))
            .child(icon(&ic::CHEVRON_DOWN, 14.0).color(p.icon_muted)
                .icon_rotation(if expanded { std::f32::consts::PI } else { 0.0 }));
        if !live {
            return button.disabled(true).focusable(false);
        }
        s.wire_details(button.focus_default(p).hover(p.hover).press(p.pressed), bound, primary)
    });
    // Keep the entire permission identifier visible, even in a narrow pane.
    let heading = match input.as_deref() {
        Some(PermissionInput::Publish { .. }) => text(title).max_lines(3),
        _ => text(title),
    };
    let card = permission_card_frame(
        p,
        heading,
        total,
        said,
        details,
        script,
        source,
        (deny, approve),
        fade(),
    );
    Some(vec![card])
}

/// A nonempty `save` list in `packages/schema/src/permission.ts` offers a persistent choice.
/// Rune keeps Allow once as the split button's main action and puts Allow always in its menu
/// under the scrolling details so a long script never pushes the controls away from the
/// composer's bottom edge.
#[inline]
pub fn face<S: DockHost>(s: &S, p: &Pal) -> Option<Vec<El>> {
    face_inner(s, p)
}

/// Render the approval dock for a session displayed alongside the active page.
#[inline]
pub fn card<S: DockHost>(s: &S, p: &Pal, request: Pending, total: usize, origin: Option<String>) -> Option<Vec<El>> {
    card_inner(s, p, request, total, origin, false)
}
