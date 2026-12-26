//! Hook-registration, readiness, and unloaded placeholder bridge for
//! `session_view::activity::event_row` and `notice_glyph::{tile, classic}` under
//! `all(target_arch = "wasm32", rune_wasm_split)`.
//!
//! Keeps `event_row`'s rendering bodies, `activity::shell_event`, and `notice_glyph` /
//! `script_notice` row renderers behind `#[rune::split("activity_rows")]` while exporting
//! `#[doc(hidden)]` `activity_rows_*` inherent methods on `DetailsSplitBridge` so
//! `event_row.rs`, `activity/mod.rs`, and `lib.rs` stay untouched.

use std::any::Any;
use std::cell::Cell;
use std::rc::Rc;

use opencode_kit::model::{Notice, NoticeKind, ToolStatus};
use opencode_ui::virtual_key::{format_u64, with_stack_key_parts};
use rune::{El, Tracked, Transition, Tx, col, row, text};

use super::{grouped_view_in_row, subagent_with_impl, view_in_row_impl};
use crate::TimelineHost;
use crate::activity::events::{Event, Kind, Verb};
use crate::activity::notice_glyph;
use crate::diagram::DetailsSplitBridge;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{ROW_GAP, UI};

const ROW_H: f32 = 28.0;
const CLASSIC_ROW_H: f32 = 16.0;
const MAX_PLACEHOLDER_ITEMS: usize = 16;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ActivityRowsLoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

type HostAction = Rc<dyn Fn(&mut dyn Any, &mut Tx)>;

struct EventRowArgs<'a> {
    ids: (&'a str, &'a str, &'a str),
    events: &'a [Event],
    open: bool,
    press: HostAction,
    collapse: HostAction,
}

#[derive(Clone, Copy)]
struct SubagentArgs<'a> {
    session: &'a str,
    event: &'a Event,
    call: Option<(&'a str, &'a ToolStatus)>,
    stagger: usize,
}

#[derive(Clone, Copy)]
struct NoticeArgs<'a> {
    session: &'a str,
    notice: &'a Notice,
    row_key: &'a str,
}

#[derive(Clone, Copy)]
struct ActivityRowsHooks {
    view_in_row: fn(&dyn Any, &Pal, EventRowArgs<'_>) -> El,
    grouped_view: fn(&dyn Any, &Pal, EventRowArgs<'_>) -> El,
    subagent_with: fn(&dyn Any, &Pal, SubagentArgs<'_>) -> El,
    notice_tile: fn(&dyn Any, &Pal, NoticeArgs<'_>) -> El,
    notice_classic: fn(&dyn Any, &Pal, NoticeArgs<'_>) -> El,
}

thread_local! {
    static HOOKS: Cell<Option<ActivityRowsHooks>> = const { Cell::new(None) };
    static READY_GEN: Tracked<()> = Tracked::new(());
    static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    static LOAD_STATE: Cell<ActivityRowsLoadState> = const { Cell::new(ActivityRowsLoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static HOST_RELOAD: Cell<Option<fn(&mut dyn Any)>> = const { Cell::new(None) };
    static HOST_WIRE_RECOVERY: Cell<Option<fn(El, bool) -> El>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
}

fn set_load_state(next: ActivityRowsLoadState) {
    if LOAD_STATE.replace(next) != next {
        MEMO_GEN.with(|cell| cell.set(cell.get().wrapping_add(1)));
        READY_GEN.with(Tracked::touch);
    }
}

fn wire_recovery_for<S: TimelineHost>(btn: El, stale: bool) -> El {
    btn.on_press(move |s: &mut S, tx: &mut Tx| {
        tx.instant();
        if stale {
            if let Some(reload) = HOST_RELOAD.get() {
                reload(s);
            }
        } else {
            request_retry();
        }
    })
}

fn wrap_action<S: TimelineHost>(f: impl Fn(&mut S, &mut Tx) + 'static) -> HostAction {
    Rc::new(move |host: &mut dyn Any, tx: &mut Tx| {
        if let Some(s) = host.downcast_mut::<S>() {
            f(s, tx);
        }
    })
}

fn view_in_row_hook<S: TimelineHost>(host: &dyn Any, p: &Pal, a: EventRowArgs<'_>) -> El {
    let Some(s) = host.downcast_ref::<S>() else { return col() };
    let (press, collapse) = (a.press, a.collapse);
    view_in_row_impl(
        s, p, a.ids, a.events, a.open,
        (move |app: &mut S, tx: &mut Tx| press(app, tx), move |app: &mut S, tx: &mut Tx| collapse(app, tx)),
    )
}

fn grouped_view_hook<S: TimelineHost>(host: &dyn Any, p: &Pal, a: EventRowArgs<'_>) -> El {
    let Some(s) = host.downcast_ref::<S>() else { return col() };
    let (press, collapse) = (a.press, a.collapse);
    grouped_view_in_row(
        s, p, a.ids, a.events, (a.open, true),
        (move |app: &mut S, tx: &mut Tx| press(app, tx), move |app: &mut S, tx: &mut Tx| collapse(app, tx)),
    )
}

fn subagent_with_hook<S: TimelineHost>(host: &dyn Any, p: &Pal, a: SubagentArgs<'_>) -> El {
    host.downcast_ref::<S>()
        .map_or_else(col, |s| subagent_with_impl(s, p, a.session, a.event, a.call, a.stagger))
}

fn notice_tile_hook<S: TimelineHost>(host: &dyn Any, p: &Pal, a: NoticeArgs<'_>) -> El {
    host.downcast_ref::<S>()
        .map_or_else(col, |s| notice_glyph::tile_impl(s, p, a.session, a.notice, a.row_key))
}

fn notice_classic_hook<S: TimelineHost>(host: &dyn Any, p: &Pal, a: NoticeArgs<'_>) -> El {
    host.downcast_ref::<S>()
        .map_or_else(col, |s| notice_glyph::classic_impl(s, p, a.session, a.notice, a.row_key))
}

impl DetailsSplitBridge {
    #[doc(hidden)]
    pub fn activity_rows_register_host<S: TimelineHost>(wake: fn(), reload: fn(&mut dyn Any)) {
        HOST_WAKE.set(Some(wake));
        HOST_RELOAD.set(Some(reload));
        HOST_WIRE_RECOVERY.set(Some(wire_recovery_for::<S>));
    }

    #[doc(hidden)]
    pub fn activity_rows_set_state(next: ActivityRowsLoadState) {
        set_load_state(next);
    }

    #[doc(hidden)]
    pub fn activity_rows_has_request() -> bool {
        LOAD_REQ.get() || RETRY_REQ.get()
    }

    #[doc(hidden)]
    pub fn activity_rows_take_requests() -> (bool, bool) {
        (LOAD_REQ.replace(false), RETRY_REQ.replace(false))
    }

    #[doc(hidden)]
    pub fn activity_rows_install<S: TimelineHost>() -> bool {
        HOOKS.set(Some(ActivityRowsHooks {
            view_in_row: view_in_row_hook::<S>,
            grouped_view: grouped_view_hook::<S>,
            subagent_with: subagent_with_hook::<S>,
            notice_tile: notice_tile_hook::<S>,
            notice_classic: notice_classic_hook::<S>,
        }));
        DEFERRED_RENDERED.replace(false)
    }

    pub(crate) fn activity_rows_notice_tile<S: TimelineHost>(
        s: &S, p: &Pal, session: &str, notice: &Notice, row_key: &str,
    ) -> El {
        if let Some(h) = HOOKS.get() {
            return (h.notice_tile)(s, p, NoticeArgs { session, notice, row_key });
        }
        unloaded_notice(p, "ar-nt-", session, notice, row_key, ROW_H)
    }

    pub(crate) fn activity_rows_notice_classic<S: TimelineHost>(
        s: &S, p: &Pal, session: &str, notice: &Notice, row_key: &str,
    ) -> El {
        if let Some(h) = HOOKS.get() {
            return (h.notice_classic)(s, p, NoticeArgs { session, notice, row_key });
        }
        unloaded_notice(p, "ar-nc-", session, notice, row_key, CLASSIC_ROW_H)
    }
}

#[inline]
fn subscribe_ready() {
    READY_GEN.with(|cell| Tracked::token(cell).record());
    MEMO_GEN.with(rune::memo::track_generation);
}

fn request_load() {
    if LOAD_STATE.get() == ActivityRowsLoadState::Idle
        && !LOAD_REQ.replace(true)
        && let Some(wake) = HOST_WAKE.get()
    {
        wake();
    }
}

fn request_retry() {
    if !matches!(LOAD_STATE.get(), ActivityRowsLoadState::Failed { stale: false }) {
        return;
    }
    RETRY_REQ.set(true);
    LOAD_REQ.set(true);
    set_load_state(ActivityRowsLoadState::Loading);
    if let Some(wake) = HOST_WAKE.get() {
        wake();
    }
}

#[inline]
fn defer_load() {
    DEFERRED_RENDERED.set(true);
    subscribe_ready();
    request_load();
}

fn recovery_button(p: &Pal, stale: bool) -> El {
    let label = if stale { opencode_i18n::t!("rune.plugins.reload") } else { opencode_i18n::t!("common.retry") };
    let btn = row()
        .role("button").label_static(label).h(20.0).px(6.0).center().radius(4.0)
        .hover(p.hover).press(p.pressed).focus_default(p)
        .child(text(label).font(UI).color(p.text));
    match HOST_WIRE_RECOVERY.get() {
        Some(wire) => wire(btn, stale),
        None => btn,
    }
}

fn unloaded_face(p: &Pal, label: &'static str, row_h: f32, state: ActivityRowsLoadState) -> El {
    let base = row()
        .w_full()
        .min_h(row_h)
        .gap(6.0)
        .center_y()
        .children((!label.is_empty()).then(|| text(label).key("title").font(UI).color(p.muted)));
    match state {
        ActivityRowsLoadState::Failed { stale } => base.child(recovery_button(p, stale).key("action")),
        ActivityRowsLoadState::Idle | ActivityRowsLoadState::Loading | ActivityRowsLoadState::Ready => {
            base.child(text(opencode_i18n::t!("common.loading")).key("status").font(UI).color(p.faint))
        }
    }
}

fn unloaded_region(p: &Pal, key_parts: &[&str], label: &'static str, height: f32) -> El {
    defer_load();
    let state = LOAD_STATE.get();
    let inputs = (
        p.theme, p.generation, p.dark, opencode_i18n::locale().id(),
        opencode_i18n::direction() as u8, label, height.to_bits(), state,
    );
    let inner = with_stack_key_parts(key_parts, |key| {
        rune::region_with(key, inputs, || {
            subscribe_ready();
            unloaded_face(p, label, height.min(ROW_H), state)
        })
    });
    col().w_full().min_h(height).transition(Transition::none()).child(inner)
}

fn unloaded_events(
    p: &Pal, prefix: &'static str, ids: (&str, &str), events: &[Event], open: bool, grouped: bool,
) -> El {
    let shells = events.iter().filter(|e| e.kind == Kind::Shell && e.verb != Verb::Updated).count();
    if shells == 0 {
        return col();
    }
    let items = if open && (grouped || shells > 1) {
        events.iter().filter(|e| e.title.is_some()).count().min(MAX_PLACEHOLDER_ITEMS)
    } else {
        0
    };
    let height = ROW_H + (items as f32) * (ROW_H + ROW_GAP);
    unloaded_region(p, &[prefix, ids.0, "-", ids.1], opencode_i18n::t!("ui.tool.shell"), height)
}

fn notice_placeholder_label(kind: &NoticeKind) -> Option<&'static str> {
    match kind {
        NoticeKind::Instructions { .. } => Some(opencode_i18n::t!("ui.sessionTimeline.notice.instructionsUpdated")),
        NoticeKind::Restart => Some(opencode_i18n::t!("ui.sessionTimeline.notice.restart")),
        NoticeKind::Job { script: Some(_), .. } => Some(opencode_i18n::t!("ui.timeline.script.title")),
        NoticeKind::Job { .. } | NoticeKind::Text(_) | NoticeKind::Event(_) => Some(""),
        _ => None,
    }
}

fn unloaded_notice(p: &Pal, prefix: &'static str, session: &str, notice: &Notice, row_key: &str, height: f32) -> El {
    let Some(label) = notice_placeholder_label(&notice.kind) else { return col() };
    unloaded_region(p, &[prefix, session, "-", row_key, "-", &notice.id], label, height)
}

pub(super) fn view_in_row<S: TimelineHost, P, C>(
    s: &S, p: &Pal, ids: (&str, &str, &str), events: &[Event], open: bool, (press, collapse): (P, C),
) -> El
where
    P: Fn(&mut S, &mut Tx) + 'static,
    C: Fn(&mut S, &mut Tx) + 'static,
{
    if let Some(h) = HOOKS.get() {
        let args = EventRowArgs { ids, events, open, press: wrap_action(press), collapse: wrap_action(collapse) };
        return (h.view_in_row)(s, p, args);
    }
    unloaded_events(p, "ar-ev-", (ids.0, ids.1), events, open, !s.timeline_tiles())
}

pub(super) fn grouped_view<S: TimelineHost, P, C>(
    s: &S, p: &Pal, ids: (&str, &str, &str), events: &[Event], open: bool, (press, collapse): (P, C),
) -> El
where
    P: Fn(&mut S, &mut Tx) + 'static,
    C: Fn(&mut S, &mut Tx) + 'static,
{
    if let Some(h) = HOOKS.get() {
        let args = EventRowArgs { ids, events, open, press: wrap_action(press), collapse: wrap_action(collapse) };
        return (h.grouped_view)(s, p, args);
    }
    unloaded_events(p, "ar-gv-", (ids.0, ids.1), events, open, true)
}

pub(super) fn subagent_with<S: TimelineHost>(
    s: &S, p: &Pal, session: &str, event: &Event, call: Option<(&str, &ToolStatus)>, stagger: usize,
) -> El {
    if let Some(h) = HOOKS.get() {
        return (h.subagent_with)(s, p, SubagentArgs { session, event, call, stagger });
    }
    let key_id = call.map(|(id, _)| id).or_else(|| event.confirmed_session()).or(event.title.as_deref()).unwrap_or("");
    let mut buf = [0u8; 20];
    let stagger_str = format_u64(stagger as u64, &mut buf);
    unloaded_region(
        p,
        &["ar-sub-", session, "-", key_id, "-", stagger_str],
        opencode_i18n::t!("ui.tool.agent.default"),
        ROW_H,
    )
}
