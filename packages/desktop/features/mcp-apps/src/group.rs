//! Inline MCP App turn-group paging, collapse, and page-zoom scaling.
//!
//! Multiple MCP App views in one timeline group share a single slot with a `‹ i / n ›` pager so
//! only the active view mounts a live browser tab. Inline views also sync CEF's page zoom to the
//! app's zoom (scaled by [`INLINE_SCALE`]); moved side-panel views stay at `1.0×` app zoom.

use std::rc::Rc;

use opencode_i18n::{plural, t};
use opencode_kit::model::ToolStatus;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::style::{UI, UI_SMALL, hover_reveal};
use rune::{El, Icon, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::host::McpAppsHost;
use super::machine::{Placement, ViewPhase};
use super::panel;
use super::protocol::{ExtractedView, extract_views, tab_id};
use super::state::{MAX_GROUPS, McpApps, PendingEnsure, ViewKey, bump_session_rev};
use super::view::{
    CardChrome, FRAME_PAD, ViewOps, render_card_body, render_loading, render_moved, small_ghost,
};

/// Inline page-zoom multiplier relative to `host.zoom()` so web-styled MCP App cards match the
/// timeline's 13 pt UI density. Side-panel views render at `1.0×` `host.zoom()`.
pub(super) const INLINE_SCALE: f32 = 0.82;

pub(super) const TOP_PAD: f32 = 8.0;
const BAR_H: f32 = 24.0;
const BAR_GAP: f32 = 6.0;
const COLLAPSED_H: f32 = 42.0;

/// Target CEF page zoom factor for an MCP App tab.
pub(super) fn target_page_zoom(app_zoom: f32, placement: Placement) -> f64 {
    let mult = match placement {
        Placement::Inline => INLINE_SCALE,
        Placement::SidePanel => 1.0,
    };
    f64::from(app_zoom * mult).clamp(0.25, 5.0)
}

/// Converts a view's reported CSS-px height to Rune layout points at the active inline page zoom.
pub(super) fn inline_frame_height(css_height: f32, app_zoom: f32) -> f32 {
    let target = target_page_zoom(app_zoom, Placement::Inline) as f32;
    (css_height * target / app_zoom).ceil()
}

/// Explicit UI state machine for an inline MCP App group (one or more views in a timeline row).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GroupMode {
    /// Showing one view (`None` follows the latest view as new ones arrive).
    Open { index: Option<usize> },
    /// Collapsed to a single compact row, remembering the selected view.
    Collapsed { index: Option<usize> },
}

impl Default for GroupMode {
    fn default() -> Self {
        Self::Open { index: None }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct GroupState {
    pub mode: GroupMode,
    pub seq: u64,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum GroupEvent {
    Step { delta: isize, len: usize },
    Collapse,
    Open,
}

fn resolve_index(index: Option<usize>, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    index.unwrap_or(len - 1).min(len - 1)
}

pub(super) fn step_group(mode: &mut GroupMode, event: GroupEvent) -> bool {
    let next = match (*mode, event) {
        (GroupMode::Open { index }, GroupEvent::Step { delta, len }) if len > 0 => {
            let cur = resolve_index(index, len) as isize;
            let dst = (cur + delta).clamp(0, len as isize - 1) as usize;
            GroupMode::Open { index: Some(dst) }
        }
        (GroupMode::Open { index }, GroupEvent::Collapse) => GroupMode::Collapsed { index },
        (GroupMode::Collapsed { index }, GroupEvent::Open) => GroupMode::Open { index },
        (cur, _) => cur,
    };
    if next == *mode {
        return false;
    }
    *mode = next;
    true
}

pub(super) fn apply_group_event(
    host: &mut dyn McpAppsHost,
    group_key: &ViewKey,
    event: GroupEvent,
    tx: &mut Tx,
) {
    let changed = {
        let state = host.mcp_apps_mut();
        let mut mode = state
            .groups
            .get(group_key)
            .map_or_else(GroupMode::default, |g| g.mode);
        if !step_group(&mut mode, event) {
            false
        } else {
            if mode == GroupMode::default() {
                state.groups.remove(group_key);
            } else {
                let seq = state.alloc_group_seq();
                if !state.groups.contains_key(group_key)
                    && state.groups.len() >= MAX_GROUPS
                    && let Some(oldest) = state
                        .groups
                        .iter()
                        .min_by_key(|(_, g)| g.seq)
                        .map(|(k, _)| k.clone())
                {
                    state.groups.remove(&oldest);
                }
                state.groups.insert(group_key.clone(), GroupState { mode, seq });
            }
            true
        }
    };
    if changed {
        bump_session_rev(host, &group_key.server, &group_key.session);
        host.sync_visible_browser_tabs();
        tx.instant();
    }
}

struct Slot {
    key: ViewKey,
    extracted: ExtractedView,
}

fn collect_slots(
    host: &dyn McpAppsHost,
    state: Option<&McpApps>,
    session: &str,
    calls: &[session_view::tools::Call<'_>],
) -> Vec<Slot> {
    let active = host.active_server();
    let mut out = Vec::new();
    for call in calls {
        if !call.summary().has_mcp_app()
            || (call.name != "execute" && *call.status != ToolStatus::Completed)
        {
            continue;
        }
        let views: Rc<[ExtractedView]> = match state {
            Some(s) => s.cached_views(call),
            None => Rc::from(extract_views(call.name, call.status, call.payload)),
        };
        for extracted in views.iter() {
            let tid = tab_id(call.id, extracted.index);
            let key = ViewKey::new(active.clone(), session.to_owned(), tid);
            out.push(Slot {
                key,
                extracted: extracted.clone(),
            });
        }
    }
    out
}

/// Queues a slot's view, handing it the document of a view of the group that already loaded it.
fn ensure_slot(state: &McpApps, slots: &[Slot], slot: &Slot) {
    if state.entries.contains_key(&slot.key) {
        return;
    }
    let call = &slot.extracted.call;
    let document = slots
        .iter()
        .filter(|other| {
            other.extracted.call.server == call.server
                && other.extracted.call.resource_uri == call.resource_uri
        })
        .find_map(|other| Some(state.entries.get(&other.key)?.ready()?.document.clone()));
    state.queue_ensure(PendingEnsure {
        key: slot.key.clone(),
        call: Rc::clone(call),
        input: Rc::clone(&slot.extracted.input),
        document,
    });
}

/// Index of the slot to draw while `target` is selected.
fn displayed_index(state: &McpApps, slots: &[Slot], target: usize) -> usize {
    let shown = state.displayed(&slots[0].key, &slots[target].key);
    slots
        .iter()
        .position(|slot| slot.key == shown)
        .unwrap_or(target)
}

fn render_slot(
    host: &dyn McpAppsHost,
    ops: &dyn ViewOps,
    p: &Pal,
    state: &McpApps,
    slots: &[Slot],
    slot: &Slot,
    chrome: CardChrome,
) -> El {
    let top_pad = if chrome == CardChrome::Deck {
        0.0
    } else {
        TOP_PAD
    };
    if let Some(entry) = state.entries.get(&slot.key) {
        if entry.placement == Placement::SidePanel {
            render_moved(ops, p, &slot.key, &entry.call.server, top_pad)
        } else {
            render_card_body(host, ops, p, &slot.key, entry, chrome)
        }
    } else {
        ensure_slot(state, slots, slot);
        col()
            .key(["mcp-app-", slot.key.tab_id.as_str()].concat())
            .w_full()
            .pt(top_pad)
            .child(render_loading(host, p, &slot.key.tab_id))
    }
}

struct StepButton<'a> {
    key: String,
    label: &'a str,
    glyph: &'static Icon,
    disabled: bool,
    event: GroupEvent,
}

fn render_step_button(
    ops: &dyn ViewOps,
    p: &Pal,
    group_key: &ViewKey,
    spec: StepButton<'_>,
) -> El {
    let ink = if spec.disabled {
        p.icon_faint
    } else {
        p.icon_muted
    };
    let btn = row()
        .key(spec.key)
        .role("button")
        .label(spec.label)
        .size(22.0, 22.0)
        .radius(5.0)
        .center()
        .focusable(!spec.disabled)
        .disabled(spec.disabled)
        .child(icon(spec.glyph, 14.0).color(ink));
    if spec.disabled {
        return btn;
    }
    ops.wire_el_group(btn.hover(p.hover), group_key.clone(), spec.event)
        .focus_default(p)
}

fn render_collapsed_row(ops: &dyn ViewOps, p: &Pal, group_key: &ViewKey, count: usize) -> El {
    let btn_key = ["mcp-app-group-open-", group_key.tab_id.as_str()].concat();
    let show_btn = ops
        .wire_btn_group(
            small_ghost(t!("rune.mcpApp.show"), None),
            group_key.clone(),
            GroupEvent::Open,
        )
        .build(&kit(p))
        .key(btn_key)
        .focus_default(p);
    row()
        .key(["mcp-app-group-collapsed-", group_key.tab_id.as_str()].concat())
        .w_full()
        .mt(TOP_PAD)
        .py(5.0)
        .pl(10.0)
        .pr(6.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .border(0.5, p.border)
        .child(icon(&ic::CHEVRON_RIGHT, 14.0).color(p.icon_muted))
        .child(
            text(plural!("rune.mcpApp.views", count))
                .font(UI)
                .color(p.muted)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
        .child(show_btn)
}

fn render_pager_bar(
    ops: &dyn ViewOps,
    p: &Pal,
    group_key: &ViewKey,
    active_key: &ViewKey,
    active_idx: usize,
    len: usize,
    can_move: bool,
) -> El {
    let prev = render_step_button(
        ops,
        p,
        group_key,
        StepButton {
            key: ["mcp-app-prev-", group_key.tab_id.as_str()].concat(),
            label: t!("rune.mcpApp.previous"),
            glyph: &ic::CHEVRON_LEFT,
            disabled: active_idx == 0,
            event: GroupEvent::Step { delta: -1, len },
        },
    );
    let next = render_step_button(
        ops,
        p,
        group_key,
        StepButton {
            key: ["mcp-app-next-", group_key.tab_id.as_str()].concat(),
            label: t!("rune.mcpApp.next"),
            glyph: &ic::CHEVRON_RIGHT,
            disabled: active_idx + 1 >= len,
            event: GroupEvent::Step { delta: 1, len },
        },
    );
    let counter = text(format!("{} / {len}", active_idx + 1))
        .font(UI_SMALL.features("\"tnum\""))
        .color(p.muted);
    // Pull the leading button's internal padding back so the chevron aligns with the row above.
    let pager = row()
        .key(["mcp-app-pager-", group_key.tab_id.as_str()].concat())
        .ml(-4.0)
        .gap(2.0)
        .center_y()
        .child(prev)
        .child(row().px(3.0).center_y().child(counter))
        .child(next);

    let hide_key = ["mcp-app-group-hide-", group_key.tab_id.as_str()].concat();
    let hide_btn = ops
        .wire_btn_group(
            small_ghost(t!("rune.mcpApp.hide"), None),
            group_key.clone(),
            GroupEvent::Collapse,
        )
        .build(&kit(p))
        .key(hide_key)
        .focus_default(p);
    let mut actions = row().gap(2.0).center_y().child(hide_btn);
    if can_move {
        let btn_key = ["mcp-app-move-", active_key.tab_id.as_str()].concat();
        let move_btn = ops
            .wire_key_action(
                small_ghost(
                    t!("rune.mcpApp.move"),
                    Some(&ic::OUTLINE_ARROW_TO_CORNER_TOP_RIGHT),
                ),
                active_key.clone(),
                panel::move_to_panel,
            )
            .build(&kit(p))
            .key(btn_key)
            .focus_default(p);
        actions = actions.child(move_btn);
    }

    row()
        .key(["mcp-app-group-bar-", group_key.tab_id.as_str()].concat())
        .w_full()
        .min_h(BAR_H)
        .mb(BAR_GAP)
        .center_y()
        .child(pager)
        .child(el().grow(1.0))
        .child(hover_reveal(actions))
}

#[inline(never)]
pub(super) fn render_group_inner(
    host: &dyn McpAppsHost,
    ops: &dyn ViewOps,
    p: &Pal,
    session: &str,
    calls: &[session_view::tools::Call<'_>],
) -> Option<El> {
    let state = host.try_mcp_apps_untracked()?;
    let slots = collect_slots(host, Some(state), session, calls);
    let first = slots.first()?;
    let group_key = &first.key;
    let len = slots.len();
    let mode = state
        .groups
        .get(group_key)
        .map_or_else(GroupMode::default, |g| g.mode);

    let root = match mode {
        GroupMode::Collapsed { .. } => col()
            .key(["mcp-app-group-", group_key.tab_id.as_str()].concat())
            .w_full()
            .min_w(0.0)
            .child(render_collapsed_row(ops, p, group_key, len)),
        GroupMode::Open { .. } if len == 1 => col()
            .key(["mcp-apps-", group_key.tab_id.as_str()].concat())
            .w_full()
            .min_w(0.0)
            .child({
                state.track_reveal(group_key, group_key, group_key);
                render_slot(host, ops, p, state, &slots, first, CardChrome::Inline)
            }),
        GroupMode::Open { index } => {
            let active_idx = resolve_index(index, len);
            let active = &slots[displayed_index(state, &slots, active_idx)];
            let selected = &slots[active_idx];
            state.track_reveal(group_key, &active.key, &selected.key);
            ensure_slot(state, &slots, selected);
            let can_move = state.entries.get(&active.key).is_some_and(|e| {
                e.placement == Placement::Inline && matches!(e.phase, ViewPhase::Ready(_))
            });
            let bar = render_pager_bar(ops, p, group_key, &active.key, active_idx, len, can_move);
            let body = render_slot(host, ops, p, state, &slots, active, CardChrome::Deck);
            col()
                .key(["mcp-app-group-", group_key.tab_id.as_str()].concat())
                .w_full()
                .min_w(0.0)
                .pt(TOP_PAD)
                .hover_group_focus()
                .child(bar)
                .child(body)
        }
    };
    Some(root)
}

fn slot_height(
    host: &dyn McpAppsHost,
    state: Option<&McpApps>,
    key: &ViewKey,
    chrome: CardChrome,
) -> f32 {
    let (top_pad, bar) = match chrome {
        CardChrome::Deck => (0.0, 0.0),
        CardChrome::Inline | CardChrome::Panel => (TOP_PAD, 28.0),
    };
    match state.and_then(|s| s.entries.get(key)) {
        Some(entry) if entry.placement == Placement::SidePanel => top_pad + 36.0,
        Some(entry) => match &entry.phase {
            ViewPhase::Ready(r) => {
                let pad = if r.document.border {
                    2.0 * FRAME_PAD
                } else {
                    0.0
                };
                top_pad + bar + inline_frame_height(r.height, host.zoom()) + pad
            }
            // The failure's reason takes a line of its own below the title.
            ViewPhase::Failed { message, .. } if !message.is_empty() => top_pad + 24.0 + 16.0,
            ViewPhase::Loading { .. } | ViewPhase::Failed { .. } => top_pad + 24.0,
        },
        None => top_pad + 24.0,
    }
}

pub(super) fn estimate_group_height_inner(
    host: &dyn McpAppsHost,
    session: &str,
    calls: &[session_view::tools::Call<'_>],
) -> f32 {
    let state = host.try_mcp_apps_untracked();
    let slots = collect_slots(host, state, session, calls);
    let Some(first) = slots.first() else {
        return 0.0;
    };
    let len = slots.len();
    let mode = state
        .and_then(|s| s.groups.get(&first.key))
        .map_or_else(GroupMode::default, |g| g.mode);
    match mode {
        GroupMode::Collapsed { .. } => COLLAPSED_H,
        GroupMode::Open { .. } if len == 1 => {
            slot_height(host, state, &first.key, CardChrome::Inline)
        }
        GroupMode::Open { index } => {
            let target = resolve_index(index, len);
            let idx = state.map_or(target, |s| displayed_index(s, &slots, target));
            TOP_PAD + BAR_H + BAR_GAP + slot_height(host, state, &slots[idx].key, CardChrome::Deck)
        }
    }
}