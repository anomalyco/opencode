//! The permission dock replaces the composer while a tool waits for approval.
//! Requests appear in FIFO order and stay pinned until resolved, cancelled, or switched away
//! from. Show a queue counter when more than one waits and an origin label when a subagent asks.
//! With auto-accept on, only requests marked `required` appear.
//!
//! A press claims the request: its buttons go off until the server takes the reply, then the dock
//! goes and the next queued request (or the composer with its draft) takes its place
//! (`permission-machine.ts`).

mod details;
mod syntax;

pub use details::{automation_question, description};
use details::{CODE, DetailsInput, HINT, build_permission_details, permission_patterns_list};

use opencode_i18n::t;
use opencode_kit::model::{Pending, PermissionInput, capitalize};
use opencode_ui::focus::split_half;
use rune::{Direction, El, TextStyle, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::{DockHost, Variant, button, face_transition, ops};
use crate::focus::FocusExt;
use crate::palette::{Elevate as _, Pal};

/// Queue position (`1 of 3`): muted tabular digits so width stays steady as the queue drains.
const COUNTER: TextStyle = TextStyle::new(12.0, 440.0).lh(20.0).features("\"tnum\"");
/// Pill label for `Script` / `Details` inside the well.
const TOGGLE_FONT: TextStyle = TextStyle::new(12.0, 480.0).lh(16.0);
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
fn well_toggle_holder(p: &Pal, toggle: El, expanded: bool) -> El {
    let backdrop = el()
        .key("permission-toggle-backdrop")
        .pin(Some(-20.0), Some(-4.0), Some(-4.0), Some(-4.0))
        .clip_fade_linear(20.0, 4.0, 0.0, 4.0)
        .child(el().w_full().h_full().fill(p.bg_base));
    let holder = el()
        .key("permission-toggle-holder")
        .pin(None, Some(8.0), Some(10.0), None)
        .child(backdrop)
        .child(toggle);
    if expanded {
        holder
    } else {
        crate::style::hover_reveal(holder)
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn permission_card_frame(
    p: &Pal,
    id: &str,
    title: El,
    origin: Option<String>,
    total: usize,
    said: String,
    details: Option<El>,
    script: Option<El>,
    source: Option<El>,
    expanded: bool,
    (deny, approve): (El, El),
    fade: rune::Transition,
) -> El {
    let queue_counter = (total > 1)
        .then(|| opencode_i18n::t!("rune.permission.queue", current = 1, total = total));
    let heading = title
        .key("permission-title")
        .font(TextStyle::new(13.0, 560.0).lh(20.0))
        .color(p.text)
        .shrink()
        .min_w(0.0)
        .wrap();
    let mut title_row = row()
        .key("permission-prompt")
        .grow(1.0)
        .min_w(0.0)
        .gap(8.0)
        .items_start()
        .child(
            el().key("permission-icon")
                .size(ICON_W, 20.0)
                .center()
                .child(icon(&ic::WARNING, 16.0).color(p.warning)),
        )
        .child(heading);
    if let Some(who) = origin {
        title_row = title_row.child(
            text(format!("· {who}"))
                .key("permission-origin")
                .font(HINT)
                .color(p.muted)
                .wrap(),
        );
    }
    let mut header = row()
        .key("permission-header")
        .w_full()
        .gap(8.0)
        .items_start()
        .child(title_row);
    if let Some(count) = queue_counter {
        header = header.child(
            text(count)
                .key("permission-queue-count")
                .font(COUNTER)
                .color(p.muted),
        );
    }

    let has_well = details.is_some() || script.is_some() || source.is_some();
    let well = has_well.then(|| {
        let has_details = details.is_some();
        let mut inner = col()
            .key("permission-well-body")
            .w_full()
            .px(12.0)
            .py(10.0)
            .gap(8.0);
        if let Some(details) = details {
            inner = inner.child(details);
        } else if script.is_none() {
            // Keep space for the toggle pill when a request has no summary lines yet.
            inner = inner.min_h(40.0);
        }
        if let Some(script) = script {
            if has_details {
                inner = inner.child(el().key("permission-well-divider").w_full().h(1.0).fill(p.border));
            }
            inner = inner.child(script);
        }
        let mut box_el = col()
            .key(format!("permission-{id}"))
            .w_full()
            .radius(8.0)
            .fill(p.bg_base)
            .box_shadow(Pal::ring_in(p.border))
            .hover_group_focus()
            .hover_motion(crate::style::HOVER_FADE, crate::style::HOVER_FADE)
            .transition(fade)
            .child(inner);
        if let Some(toggle) = source {
            box_el = box_el.child(well_toggle_holder(p, toggle, expanded));
        }
        box_el
    });

    let footer = row()
        .key("permission-footer")
        .w_full()
        .justify_end()
        .center_y()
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
        .landmark_entry()
        .w_full()
        .padding(12.0)
        .gap(10.0)
        .radius(crate::composer::RADIUS)
        .fill(crate::composer::composer_fill(p))
        .box_shadow(Pal::ring_out(p.bg_base))
        .elevate(p.raised)
        .transition(fade)
        .child(header)
        .children(well)
        .child(footer)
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
        fn busy(&self, id: &str) -> bool;
        fn capture_bound(&self, id: &str, session: &str) -> Rc<BoundRequest>;
        fn dock(&self) -> &Dock;
        fn wire_answer(&self, b: El, bound: Rc<BoundRequest>, decision: &'static str) -> El;
        fn wire_details(&self, b: El, bound: Rc<BoundRequest>) -> El;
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
        fn busy(&self, id: &str) -> bool { <S as DockHost>::dock_busy(self, id) }
        fn capture_bound(&self, id: &str, session: &str) -> Rc<BoundRequest> {
            ops::bound_capture(self, id, session)
        }
        fn dock(&self) -> &Dock { <S as DockHost>::dock(self) }
        fn wire_answer(&self, b: El, bound: Rc<BoundRequest>, decision: &'static str) -> El {
            b.on_press(move |s: &mut S, tx: &mut Tx| {
                if ops::perm_matches_bound(s, &bound) {
                    decide(s, &bound.id, decision, tx);
                }
            })
        }
        fn wire_details(&self, b: El, bound: Rc<BoundRequest>) -> El {
            b.on_press(move |s: &mut S, tx: &mut Tx| {
                if ops::perm_matches_bound(s, &bound) {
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
    ) = s.active()?
    else {
        return None;
    };
    let who = s.origin(&session);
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
    let (title, lines, mut said) = build_permission_details(DetailsInput {
        action: &action,
        who: who.as_deref(),
        message,
        input: input.as_deref(),
        expanded,
        resources,
        automation: automation.as_deref(),
        schedule,
    });
    let limit = s.pane_h().map_or(PATTERNS_MAX_H, |h| (h * 0.4).min(PATTERNS_MAX_H));
    let script = code.filter(|_| expanded).map(|code| {
        said.push_str(". ");
        said.push_str(code);
        let vp = col().w_full().max_h(limit * 0.75).scroll_edge_fade(12.0);
        let body = syntax::code_text(p, "permission-script-code".to_owned(), code, "js", CODE);
        s.build_scroller(p, "permission-script", vp, body)
    });
    let details = (!lines.is_empty()).then(|| {
        let height = if script.is_some() { limit.min(PATTERNS_MAX_H * 0.5) } else { limit };
        let (vp, list) = permission_patterns_list(p, &action, lines, height);
        s.build_scroller(p, "permission-patterns", vp, list)
    });
    let live = !s.busy(&id);
    let bound = s.capture_bound(&id, &session);
    s.dock().set_rendered(Some(super::RenderedDock {
        kind: super::DockKind::Permission,
        bound: std::rc::Rc::clone(&bound),
    }));
    let answer = |key: &str, label: &str, variant: Variant, decision: &'static str| {
        let b = button(p, key, label, variant, None, live);
        if live { s.wire_answer(b, std::rc::Rc::clone(&bound), decision) } else { b }
    };
    let deny = answer("perm-deny", t!("ui.permission.deny"), Variant::Neutral, "reject");
    let approve = if !can_save {
        let label = if automation.is_some() { t!("rune.permission.allowAutomation") } else { t!("ui.permission.allowOnce") };
        answer("perm-once", label, Variant::Submit, "once")
    } else {
        let main = answer("perm-always", t!("ui.permission.allowAlways"), Variant::Submit, "always");
        let mut arrow = permission_split_arrow(p, live);
        if live {
            arrow = s.permission_menu(&id, arrow);
        }
        permission_split_row(p, main, arrow)
    };
    let source = source.map(|label| {
        let button = row().key("perm-details").role("button")
            .label(if code.is_some() { label.clone() } else { t!("rune.permission.detailsFor", action = action.as_str()) })
            .expanded(expanded)
            .h(22.0).px(7.0).gap(4.0).center_y().max_w(176.0).shrink().min_w(0.0).radius(5.0)
            .fill(p.layer1).box_shadow(Pal::ring_in(p.border))
            .child(text(label).font(TOGGLE_FONT).color(p.text).wrap_anywhere().shrink().min_w(0.0).dir(Direction::Ltr))
            .child(icon(&ic::CHEVRON_DOWN, 12.0).color(p.icon_muted)
                .icon_rotation(if expanded { std::f32::consts::PI } else { 0.0 }));
        if !live {
            return button.disabled(true).focusable(false);
        }
        s.wire_details(button.focus_default(p).hover(p.hover).press(p.pressed), bound)
    });
    // Keep the entire permission identifier visible, even in a narrow pane.
    let heading = match input.as_deref() {
        Some(PermissionInput::Publish { .. }) => text(title).max_lines(3),
        _ => text(title),
    };
    let card = permission_card_frame(
        p,
        &id,
        heading,
        who,
        total,
        said,
        details,
        script,
        source,
        expanded,
        (deny, approve),
        face_transition(s.knobs()),
    );
    Some(vec![card])
}

/// A nonempty `save` list in `packages/schema/src/permission.ts` offers a persistent choice.
/// Rune groups the approvals into a split button under the scrolling details so a long script
/// never pushes the controls away from the composer's bottom edge.
#[inline]
pub fn face<S: DockHost>(s: &S, p: &Pal) -> Option<Vec<El>> {
    face_inner(s, p)
}
