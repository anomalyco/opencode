//! Lightweight unloaded todo-pill fast paths and visible loading/recovery popover for
//! `#[rune::split("session_overlays")]` (`all(target_arch = "wasm32", rune_wasm_split)`).
//!
//! Keeps empty-todos `O(1)` checks free of `dyn TodosHost` and avoids stale `todo_pill_stamp` /
//! `pills_region` empty-count caching when a running session has active `todowrite` items before
//! `session_overlays` downloads.

#![deny(unsafe_code)]

use opencode_i18n::{plural, t};
use opencode_kit::model::{Message, Part, SessionInfo, ToolPart, ToolStatus, Transcript};
use opencode_ui::popover::{self, LIST};
use rune::lazy::{LazyError, LazyView};
use rune::split::SplitError;
use rune::tracked::Paused;
use rune::{
    Align, Cx, Direction, El, Icon, Shadow, Side, TextStyle, Tracked, Transition, Tx, col, el,
    icon, row, text,
};
use rune_kit::ButtonVariant;
use serde_json::Value;
use session_view::style::UI;

use super::SESSION_OVERLAYS_SPLIT;
use crate::palette::{Pal, kit};
use crate::pill_menu::PillMenu;
use crate::surfaces::split::{reload_browser_page, skeleton_bar, toast_load_failure};
use crate::todos::{Status, Todo};
use crate::{App, widgets};

const PILL_TEXT_MAX: f32 = 260.0;
const RING: &str = r#"<circle cx="8" cy="8" r="6.5" stroke="currentColor"/>"#;
static PENDING: Icon = Icon { name: "todo-pending", view: 16.0, body: RING };
static IN_PROGRESS: Icon = Icon {
    name: "todo-in-progress",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="6.5" stroke="currentColor"/><path d="M8 4a4 4 0 0 0 0 8V4Z" fill="currentColor"/>"#,
};
static COMPLETED: Icon = Icon {
    name: "todo-completed",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="6.5" stroke="currentColor"/><circle cx="8" cy="8" r="4" fill="currentColor"/>"#,
};
static CANCELLED: Icon = Icon {
    name: "todo-cancelled",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="6.5" stroke="currentColor"/><path d="M3.5 12.5 12.5 3.5" stroke="currentColor"/>"#,
};
const BADGE: TextStyle = TextStyle::new(11.0, 530.0).lh(11.0).tracking(0.05).features("\"tnum\"");

/// Last checked running session snapshot while `session_overlays` is unloaded, shared across
/// `shown_todos`, `pill`, `todo_pill_stamp`, and `sync` so unchanged transcripts skip rescanning.
pub(super) struct SeenEmpty {
    scope: String,
    session: String,
    summary_ver: u64,
    revert: Option<String>,
    has_active: bool,
}

impl SeenEmpty {
    fn matches(&self, scope: &str, session: &str, summary_ver: u64, revert: Option<&str>) -> bool {
        self.scope == scope
            && self.session == session
            && self.summary_ver == summary_ver
            && self.revert.as_deref() == revert
    }

    fn update(
        slot: &mut Option<Self>,
        scope: &str,
        session: &str,
        summary_ver: u64,
        revert: Option<&str>,
        has_active: bool,
    ) {
        if let Some(seen) = slot {
            if seen.scope != scope {
                scope.clone_into(&mut seen.scope);
            }
            if seen.session != session {
                session.clone_into(&mut seen.session);
            }
            seen.summary_ver = summary_ver;
            if seen.revert.as_deref() != revert {
                seen.revert = revert.map(str::to_owned);
            }
            seen.has_active = has_active;
        } else {
            *slot = Some(Self {
                scope: scope.to_owned(),
                session: session.to_owned(),
                summary_ver,
                revert: revert.map(str::to_owned),
                has_active,
            });
        }
    }
}

fn cached_has_active(
    s: &App,
    scope: &str,
    session: &str,
    summary_ver: u64,
    revert: Option<&str>,
) -> Option<bool> {
    let st = s.kernel.slots.try_untracked(&SESSION_OVERLAYS_SPLIT)?;
    st.lazy
        .todos_seen
        .borrow()
        .as_ref()
        .filter(|seen| seen.matches(scope, session, summary_ver, revert))
        .map(|seen| seen.has_active)
}

fn record_has_active(
    s: &App,
    scope: &str,
    session: &str,
    summary_ver: u64,
    revert: Option<&str>,
    has_active: bool,
) {
    if let Some(st) = s.kernel.slots.try_untracked(&SESSION_OVERLAYS_SPLIT) {
        SeenEmpty::update(
            &mut st.lazy.todos_seen.borrow_mut(),
            scope,
            session,
            summary_ver,
            revert,
            has_active,
        );
    }
}

fn latest_todowrite<'a>(t: &'a Transcript, revert: Option<&str>) -> Option<&'a ToolPart> {
    let visible = &t.messages[..t.visible_len(revert)];
    for message in visible.iter().rev() {
        let Message::Assistant(assistant) = message else { continue };
        for part in assistant.parts.iter().rev() {
            if let Part::Tool(tool) = part
                && tool.status == ToolStatus::Completed
                && tool.name == "todowrite"
            {
                return Some(tool.as_ref());
            }
        }
    }
    None
}

fn parse_todos(input: &Value) -> Vec<Todo> {
    let Some(items) = input["todos"].as_array() else { return Vec::new() };
    items
        .iter()
        .filter_map(|item| {
            let content = item["content"].as_str().filter(|c| !c.is_empty())?;
            let status = match item["status"].as_str() {
                Some("in_progress") => Status::InProgress,
                Some("completed") => Status::Completed,
                Some("cancelled") => Status::Cancelled,
                _ => Status::Pending,
            };
            Some(Todo { content: content.to_owned(), status })
        })
        .collect()
}

/// Returns active unfinished todos for a running session without loading `session_overlays` or
/// forming `<App as TodosHost>`. Reuses `SeenEmpty` to return immediately on unchanged empty
/// transcripts; on a cache miss for a running session, scans backwards to the latest completed
/// `todowrite` call without decompressing non-`todowrite` payloads.
pub(super) fn shown_todos(s: &App, id: &str) -> Vec<Todo> {
    let _paused = Paused::new();
    if !Tracked::untracked(&s.running).contains(id) {
        return Vec::new();
    }
    let Some(transcript) = Tracked::untracked(&s.transcripts).get(id) else {
        return Vec::new();
    };
    let scope = crate::agent_rows::active_server_scope(s);
    let summary_ver = s.own_transcript_summary_version(id);
    let revert = s.session_untracked(id).and_then(SessionInfo::revert);
    if cached_has_active(s, scope, id, summary_ver, revert) == Some(false) {
        return Vec::new();
    }
    let Some(tool) = latest_todowrite(transcript, revert) else {
        record_has_active(s, scope, id, summary_ver, revert, false);
        return Vec::new();
    };
    let todos = parse_todos(&tool.payload.input());
    let has_active = todos.iter().any(|item| !item.finished());
    record_has_active(s, scope, id, summary_ver, revert, has_active);
    if has_active { todos } else { Vec::new() }
}

/// Returns whether running session `id` has at least one unfinished todo, checking the shared
/// `SeenEmpty` cache first before falling back to [`shown_todos`].
pub(super) fn has_active_todos(s: &App, id: &str) -> bool {
    let _paused = Paused::new();
    if !Tracked::untracked(&s.running).contains(id)
        || !Tracked::untracked(&s.transcripts).contains_key(id)
    {
        return false;
    }
    let scope = crate::agent_rows::active_server_scope(s);
    let summary_ver = s.own_transcript_summary_version(id);
    let revert = s.session_untracked(id).and_then(SessionInfo::revert);
    if let Some(active) = cached_has_active(s, scope, id, summary_ver, revert) {
        return active;
    }
    !shown_todos(s, id).is_empty()
}

fn pill_glyph(p: &Pal, status: Status) -> El {
    let (shape, color) = match status {
        Status::Pending => (&PENDING, p.icon_faint),
        Status::InProgress => (&IN_PROGRESS, p.warning),
        Status::Completed => (&COMPLETED, p.icon_muted),
        Status::Cancelled => (&CANCELLED, p.icon_faint),
    };
    el().key("todo-glyph")
        .size(16.0, 16.0)
        .transition(Transition::none())
        .child(
            icon(shape, 16.0)
                .key("shape")
                .color(color)
                .transition(Transition::none())
                .instant_changes(),
        )
}

/// Lightweight unloaded todo pill so `pills_region` never caches `count = 0` when a session has
/// active todos before `session_overlays` finishes loading.
pub(super) fn pill(s: &App, p: &Pal, id: &str) -> Option<El> {
    let todos = shown_todos(s, id);
    let now = crate::todos::current(&todos)?;
    super::lazy::maybe_schedule_background_load(s);
    let done = todos.iter().filter(|item| item.status == Status::Completed).count();
    let more = todos
        .iter()
        .filter(|item| item.status == Status::InProgress)
        .count()
        .saturating_sub(1);
    let label = plural!("session.todo.label", todos.len(), done = done);
    let open = crate::pill_menu::is_open(s, PillMenu::Todos);
    let pill_key = format!("todo-pill-{id}");
    let mut chip = crate::subagents::chip(s, p, &pill_key, label, open)
        .pl(8.0)
        .gap(6.0)
        .shrink()
        .min_w(0.0)
        .child(pill_glyph(p, now.status))
        .child(
            text(now.content.clone())
                .key(format!("todo-now-{id}"))
                .dir(Direction::Auto)
                .font(UI)
                .color(p.text)
                .truncate_fade()
                .max_w(PILL_TEXT_MAX)
                .shrink()
                .min_w(0.0),
        );
    if more > 0 {
        let hairline = Shadow { spread: 0.5, color: p.border, inset: true, ..Shadow::default() };
        chip = chip.child(
            row()
                .key(format!("todo-more-{id}"))
                .h(16.0)
                .px(4.0)
                .center()
                .radius(2.0)
                .fill(p.layer2)
                .box_shadow(hairline)
                .child(
                    text(t!("session.todo.moreInProgress", count = more))
                        .dir(Direction::Ltr)
                        .font(BADGE)
                        .color(p.muted),
                ),
        );
    }
    let sid = id.to_owned();
    Some(chip.on_press(move |app: &mut App, tx: &mut Tx| super::actions::toggle_todo_pill(app, &sid, tx)))
}

fn skeleton(p: &Pal) -> El {
    col()
        .key("todos-split-skeleton")
        .w_full()
        .padding(14.0)
        .gap(10.0)
        .child(skeleton_bar(p, 150.0, 12.0, 0.8))
        .child(skeleton_bar(p, 220.0, 11.0, 0.5))
        .child(skeleton_bar(p, 180.0, 11.0, 0.35))
}

fn failed(p: &Pal, err: &LazyError<SplitError>) -> El {
    let stale = matches!(err, LazyError::Load(SplitError::Stale { .. }));
    let title = if stale {
        "A new version is available"
    } else {
        "Couldn't load the todo list"
    };
    let detail = if stale {
        "Reload the page to open the todo list with the latest build."
    } else if matches!(err, LazyError::TimedOut) {
        "Loading timed out. Check your connection and try again."
    } else {
        "Check your connection and try again."
    };
    let k = &kit(p);
    let primary = if stale {
        widgets::button(t!("rune.plugins.reload"), ButtonVariant::Contrast)
            .on_press(|app: &mut App, tx: &mut Tx| {
                tx.instant();
                if !reload_browser_page() {
                    toast_load_failure(app, "todo list", true);
                }
            })
            .build(k)
            .key("todos-split-reload")
    } else {
        widgets::button(t!("common.retry"), ButtonVariant::Contrast)
            .on_press(|app: &mut App, tx: &mut Tx| {
                tx.instant();
                super::actions::retry_todo_panel(app, tx);
            })
            .build(k)
            .key("todos-split-retry")
    };
    let close = widgets::button(t!("common.close"), ButtonVariant::Neutral)
        .on_press(|app: &mut App, tx: &mut Tx| {
            tx.instant();
            super::dismiss_todos(app);
        })
        .build(k)
        .key("todos-split-close");
    col()
        .key("todos-split-failed")
        .w_full()
        .padding(14.0)
        .gap(10.0)
        .child(text(title).font(widgets::BODY_MED).color(p.text).wrap().w_full())
        .child(text(detail).font(widgets::BODY).color(p.muted).wrap().w_full())
        .child(row().gap(8.0).pt(2.0).child(primary).child(close))
}

/// Visible loading/failure popover paired with `todo-dismiss` while `session_overlays` downloads
/// (never mounts an invisible scrim alone).
pub(super) fn render_pending_popover(s: &App, cx: &Cx<App>, session: &str) -> Vec<El> {
    let split = s.kernel.slots.get(&SESSION_OVERLAYS_SPLIT);
    let p = &crate::palette::pal(s.dark(cx));
    let title = "Todo list";
    let body = if split.phase.is_requested() && split.slot.is_failed() {
        skeleton(p)
    } else {
        LazyView::new(&split.slot)
            .region("todos-split-region", title)
            .region_role("group")
            .placeholder(|| skeleton(p))
            .failed(|err| failed(p, err))
            .ready(|_| skeleton(p))
            .finish()
            .w_full()
    };
    let surface = popover::surface::<App>(p, LIST, "todos-split-surface", title)
        .w(280.0)
        .child(body)
        .on_press(|_: &mut App| {});
    let anchor = format!("todo-pill-{session}");
    vec![
        super::dismiss_todos_scrim(),
        popover::place(&s.diag.knobs, surface, &anchor, Side::Top, Align::Start, 8.0),
    ]
}
