//! Side region empty-state launcher cards and tab/`+` contextual menus.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use opencode_ui::keymap::{self, Bind};
use opencode_ui::palette::Pal;
use opencode_ui::popover::{self, MENU, Opt};
use opencode_ui::style::UI;
use opencode_ui::virtual_key::with_stack_key_parts;
use rune::present::{PopulatedRange, RetainedLayerId, RetainedLayerSpec, ScrollConfig};
use rune::{Align, El, Icon, Key, KeyEvent, PointerPress, ScrollSpec, Side, Tx, col, el, icon, row, text};
use rune_knobs::Knobs;

use crate::host::PanelsHost;
use crate::state::{
    ResolvedRegion, SideMenu, bottom_open, close_side_tab, release_strip_width_holds,
    resolve_side_region, shown_new_tab, side_open,
};
use crate::tabs::{SessionTabs, split_panel_key};
use crate::{Launch, PanelLauncherDesc, SessionPane};

/// Maximum populated content height (logical points) admitted onto the retained pose-scroll
/// fast path so off-screen paint un-culling stays strictly bounded (`<= 4,096 pt`, ~75 cards).
const MAX_POSE_POPULATED_SPAN_PT: f32 = 4_096.0;

/// Maximum visible launcher cards admitted onto the retained pose-scroll fast path.
const MAX_POSE_LAUNCHER_CARDS: usize = 64;

/// Diagnostic opt-in for attaching a Phase 1 `El::retained_layer` scrollable viewport to the
/// side-pane New tab launcher list (`C6-4` / `R1a` 16-byte GPU `PoseOnly` retained scroll pilot).
pub const LAUNCHER_POSE_SCROLL: bool = false;

/// Returns `true` when the diagnostic launcher pose-only scroll opt-in is enabled.
#[inline]
pub const fn launcher_pose_scroll(_knobs: &Knobs) -> bool {
    LAUNCHER_POSE_SCROLL
}

#[derive(Clone, Copy)]
pub(crate) struct LauncherPoseInput {
    pub(crate) pose_enabled: bool,
    pub(crate) is_owner: bool,
    pub(crate) env_scale: f32,
}

/// Single-window retained `PoseOnly` scroll owner classification across `{Side, Split, Bottom}`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PosePaneTarget {
    /// Diagnostic `LAUNCHER_POSE_SCROLL` New Tab card stack (`bottom_corners == [0.0, 0.0]`).
    Launcher,
    /// Certified host panel surface (such as plain overflowing Files HTML) with `[br, bl]`
    /// bottom-corner clip radii on `side-body` / `bottom-body`.
    Panel { bottom_corners: [f32; 2] },
}

impl PosePaneTarget {
    #[inline]
    pub const fn bottom_corners(self) -> [f32; 2] {
        match self {
            Self::Launcher => [0.0, 0.0],
            Self::Panel { bottom_corners } => bottom_corners,
        }
    }
}

/// Selects at most one visible pane across `{Side, Split, Bottom}` in the window to own the
/// Phase 1 retained `PoseOnly` scroll layer (`POSE_MAX_ARMED_LAYERS == 1`), preferring
/// `side.active_pane_focus` and declining fail-closed when geometry is unknown, or any pane resize
/// / sidebar flight / tab close / tab drag is active.
pub fn designated_pose_pane(
    host: &dyn PanelsHost,
    reg: &ResolvedRegion,
    side_w: f32,
    bottom_w: f32,
    geom_known: bool,
) -> Option<(SessionPane, PosePaneTarget)> {
    if !geom_known || host.settings_open() || host.narrow() {
        return None;
    }
    let side = host.side_untracked();
    if side.chat_resize.dragging()
        || side.split_resize.dragging()
        || side.bottom_resize.dragging()
        || host.sidebar_resizing()
        || host.sidebar_flying()
        || side.pane_flight.get() != crate::state::flight::PaneFlight::Idle
        || side.closing.session().is_some()
        || side.pane_drag.active()
    {
        return None;
    }
    let side_visible = side_open(host) || host.stage_active();
    let side_panes = if side_visible {
        crate::view::visible_side_panes(host, reg)
    } else {
        &[]
    };
    let bottom_visible = !host.stage_active()
        && bottom_open(host)
        && (!reg.pane_entries(SessionPane::Bottom).is_empty()
            || side
                .adding
                .iter()
                .any(|n| n.session_id == reg.session_id && n.pane == SessionPane::Bottom));

    let stored = if let Some(st) = side.sessions.get(&reg.session_id) {
        &st.tab_state.tabs
    } else {
        SessionTabs::empty()
    };
    let launcher_on = launcher_pose_scroll(host.knobs());

    let candidate = |pane: SessionPane| -> Option<PosePaneTarget> {
        let shown = match pane {
            SessionPane::Side | SessionPane::Split => side_panes.contains(&pane),
            SessionPane::Bottom => bottom_visible,
        };
        if !shown {
            return None;
        }
        if crate::view::pane_shows_new_tab_view(host, reg, pane) {
            return launcher_on.then_some(PosePaneTarget::Launcher);
        }
        if crate::keys::closing_side_entry(host, reg, pane).is_some() {
            return None;
        }
        let pane_active = reg.pane_active(pane, stored)?;
        if shown_new_tab(host, &reg.session_id, pane, Some(pane_active.as_str())).is_some() {
            return None;
        }
        let selected = reg.entry(&pane_active)?;
        let pane_w = if pane == SessionPane::Bottom { bottom_w } else { side_w };
        let bottom_corners =
            host.pane_pose_bottom_corners(&reg.view_session, &selected.key, pane_w)?;
        Some(PosePaneTarget::Panel { bottom_corners })
    };

    let focused = side.active_pane_focus;
    if let Some(target) = candidate(focused) {
        return Some((focused, target));
    }
    crate::SESSION_PANES
        .into_iter()
        .find_map(|pane| candidate(pane).map(|target| (pane, target)))
}

pub(crate) fn pane_add_key(pane: SessionPane) -> &'static str {
    match pane {
        SessionPane::Side => "side-add-side",
        SessionPane::Split => "side-add-split",
        SessionPane::Bottom => "side-add-bottom",
    }
}

/// Launchers shown in the `+` dropdown: hides items already opened (e.g. Review), falling back to
/// every registered launcher if all are opened.
pub(crate) fn add_menu_entries(reg: &ResolvedRegion) -> Vec<(&'static str, PanelLauncherDesc, Launch)> {
    let available: Vec<_> = reg.launchers.iter().filter(|(_, d, _)| !d.opened).cloned().collect();
    if available.is_empty() {
        reg.launchers.clone()
    } else {
        available
    }
}

/// Keyboard navigation for `SideMenu::Add` (runs directly on the focused `side-add-menu` surface
/// ahead of background buttons/trees/inputs, and as a fallback in `panels_key`).
pub(crate) fn add_menu_key(host: &mut dyn PanelsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let SideMenu::Add { pane, active } = host.side().menu else {
        return false;
    };
    if ev.key == Key::Escape || ev.key == Key::Tab || Bind::PaneTabNew.matches_tx(ev, tx) {
        tx.instant();
        host.side_mut().menu = SideMenu::Closed;
        tx.focus(pane_add_key(pane), ev.key != Key::Tab && tx.focus_visible());
        return true;
    }
    #[cfg(target_arch = "wasm32")]
    if !crate::split_bridge::is_ready() {
        crate::split_bridge::request_load();
        return false;
    }
    if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt {
        return false;
    }
    let Some(reg) = resolve_side_region(host) else {
        return false;
    };
    let entries = add_menu_entries(&reg);
    if entries.is_empty() {
        return false;
    }
    let len = entries.len();
    let cur = active.filter(|&i| i < len);
    match &ev.key {
        Key::Down => {
            tx.instant();
            let next = cur.map_or(0, |i| (i + 1) % len);
            host.side_mut().menu = SideMenu::Add { pane, active: Some(next) };
            true
        }
        Key::Up => {
            tx.instant();
            let next = cur.map_or(len - 1, |i| (i + len - 1) % len);
            host.side_mut().menu = SideMenu::Add { pane, active: Some(next) };
            true
        }
        k if *k == Key::Enter || matches!(k, Key::Text(t) if t == " ") => {
            let idx = cur.unwrap_or(0);
            if let Some((_, desc, launch)) = entries.get(idx) {
                tx.instant();
                host.side_mut().menu = SideMenu::Closed;
                launch.run(host, desc.id, pane, tx);
                return true;
            }
            false
        }
        _ => false,
    }
}

pub(crate) fn new_tab_view_in_pane<H: PanelsHost + 'static>(
    host: &H,
    p: &Pal,
    reg: &ResolvedRegion,
    pane: SessionPane,
    pane_w: f32,
    pose: LauncherPoseInput,
) -> El {
    new_tab_view_in_pane_inner(host, p, reg, pane, pane_w, pose, &|card, launch, id| {
        card.on_press(move |s: &mut H, tx: &mut Tx| on_launch_card_press(s, launch, id, pane, tx))
            .on_hover_change(move |s: &mut H, inside, tx: &mut Tx| on_launch_hover(s, launch, id, inside, tx))
    })
}

#[inline(never)]
fn new_tab_view_in_pane_inner(
    host: &dyn PanelsHost, p: &Pal, reg: &ResolvedRegion, pane: SessionPane, pane_w: f32,
    pose: LauncherPoseInput, wire_card: &dyn Fn(El, Launch, &'static str) -> El,
) -> El {
    let top_slots = host.panel_new_slots(p, &reg.session_id, pane, pane_w);
    let bottom_slots = host.panel_new_list_slots(p, &reg.session_id, pane, pane_w);
    let has_plugin_slots = !top_slots.is_empty() || !bottom_slots.is_empty();
    let visible_cards = reg.launchers.iter().filter(|(_, d, _)| !d.opened).count();
    let pose_spec = if pose.pose_enabled && pose.is_owner && !has_plugin_slots {
        build_launcher_pose_spec(host, p, reg, pane, visible_cards, pose.env_scale)
    } else {
        None
    };
    let retain_pose = pose_spec.is_some();

    // `Launchers`: flat card stack, rows 12 apart in a 560 column, 48 from the strip.
    let mut list = col()
        .key("side-launchers")
        .w_full()
        .max_w(560.0)
        .pt(48.0)
        .pb(40.0)
        .gap(12.0)
        .children(top_slots);

    for &(plugin, ref desc, launch) in &reg.launchers {
        if desc.opened {
            continue;
        }
        let id = desc.id;
        let card = wire_card(launcher_card_shell(host, p, plugin, desc, retain_pose), launch, id);
        list = list.child(card);
    }
    if !bottom_slots.is_empty() {
        list = list.children(bottom_slots);
    }

    let mut scroller = col()
        .key("side-new-tab-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(24.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(row().w_full().center().child(list));

    if !pose.pose_enabled || !pose.is_owner {
        return col()
            .key("side-new-tab-view")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .child(scroller);
    }

    if opencode_ui::scroller::use_legacy_retained_layer() && let Some(spec) = pose_spec {
        scroller = scroller.retained_layer(spec);
    }

    // Narrow the inherited clip box below `tab_bar` on `side-new-tab-view` (`clip_soft(0.0)` =
    // hard rectangular clip) and let `side-new-tab-stage`'s `open_node_layers` run
    // `trim_round_mask` before `build()` evaluates `side-new-tab-scroll`'s `El::retained_layer`,
    // clearing `side-body` / `bottom-body`'s top rounded corners (`dy >= 48.5 pt` under the full
    // tab bar or `dy >= 32.5 pt` under `compact_bar`, both `> 10 pt`) without opening an isolating
    // `Kind::Layer`; if no tab bar were shown (`dy == 0`), Rune's `detect_subtree_traits` falls
    // back cleanly via `FallbackReason::NonRectangularClip`.
    col()
        .key("side-new-tab-view")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .clip_soft(0.0)
        .child(
            col()
                .key("side-new-tab-stage")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(scroller),
        )
}

fn pane_scope_key(pane: SessionPane) -> &'static str {
    match pane {
        SessionPane::Side => "pane-side",
        SessionPane::Split => "pane-split",
        SessionPane::Bottom => "pane-bottom",
    }
}

fn build_launcher_pose_spec(
    host: &dyn PanelsHost,
    p: &Pal,
    reg: &ResolvedRegion,
    pane: SessionPane,
    visible_cards: usize,
    env_scale: f32,
) -> Option<RetainedLayerSpec> {
    if visible_cards == 0
        || visible_cards > MAX_POSE_LAUNCHER_CARDS
        || !env_scale.is_finite()
        || env_scale <= 0.0
    {
        return None;
    }
    let scope = pane_scope_key(pane);
    let vp_size = rune::memo::layout_size_in(scope, "side-new-tab-scroll");
    let list_size = rune::memo::layout_size_in(scope, "side-launchers");
    let ([vp_w, vp_h], [list_w, list_h]) = (vp_size?, list_size?);
    if !vp_w.is_finite()
        || !vp_h.is_finite()
        || !list_w.is_finite()
        || !list_h.is_finite()
        || vp_w <= 0.0
        || vp_h <= 0.0
        || list_h <= vp_h + 0.5
        || list_h > MAX_POSE_POPULATED_SPAN_PT
    {
        return None;
    }
    let layer_id = launcher_layer_id(host, p, reg, pane, (vp_w, vp_h, list_w, list_h, env_scale));
    let populated = PopulatedRange::new(0.0, vp_w, 0.0, list_h);
    Some(RetainedLayerSpec::new(layer_id).with_scroll(ScrollConfig::vertical(populated, 0.0)))
}

fn launcher_layer_id(
    host: &dyn PanelsHost,
    p: &Pal,
    reg: &ResolvedRegion,
    pane: SessionPane,
    (vp_w, vp_h, list_w, list_h, env_scale): (f32, f32, f32, f32, f32),
) -> RetainedLayerId {
    let side = host.side();
    let stored = if let Some(st) = side.sessions.get(&reg.session_id) {
        &st.tab_state.tabs
    } else {
        SessionTabs::empty()
    };
    let pane_active = crate::keys::closing_side_entry(host, reg, pane)
        .map(|e| e.key.clone())
        .or_else(|| reg.pane_active(pane, stored));
    let new_tab_id = shown_new_tab(host, &reg.session_id, pane, pane_active.as_deref())
        .map(|n| n.id.as_str());

    let mut h = DefaultHasher::new();
    (
        &reg.session_id,
        &reg.view_session,
        new_tab_id,
        (p.theme, p.generation, p.dark),
        opencode_i18n::locale().id(),
        opencode_ui::keymap::overrides::version(),
        (
            vp_w.to_bits(),
            vp_h.to_bits(),
            list_w.to_bits(),
            list_h.to_bits(),
            env_scale.to_bits(),
        ),
    )
        .hash(&mut h);
    for &(plugin, ref desc, _) in &reg.launchers {
        if desc.opened {
            continue;
        }
        (
            plugin,
            desc.id,
            &desc.title,
            &desc.description,
            desc.icon.name(),
            desc.icon.as_dynamic().map(rune::OwnedIcon::id),
            desc.keycaps(host),
        )
            .hash(&mut h);
    }
    let raw = h.finish();
    let gen32 = ((raw as u32) ^ ((raw >> 32) as u32)).max(1);
    let owner32 = ((side.window_id.max(1) & 0x1FFF_FFFF) << 3) | ((pane as u32 & 0x7) + 1);
    RetainedLayerId((u64::from(owner32) << 32) | u64::from(gen32))
}

fn launcher_card_shell(
    host: &dyn PanelsHost,
    p: &Pal,
    plugin: &'static str,
    desc: &PanelLauncherDesc,
    retain_pose: bool,
) -> El {
    let mut left = row()
        .gap(8.0)
        .center_y()
        .grow(1.0)
        .min_w(0.0)
        .child(icon(&desc.icon, 16.0).color(p.icon_muted))
        .child(text(desc.title.clone()).font(UI).color(p.text));
    if let Some(detail) = &desc.description {
        let label = text(detail.clone()).font(UI).color(p.muted);
        let label = if retain_pose {
            label.truncate()
        } else {
            label.truncate_fade()
        };
        left = left.child(label.shrink());
    }

    // `LauncherRow`: 41 tall, 8 corners, a 0.5 `border-base` edge on `layer-01`.
    let mut card = with_stack_key_parts(&["side-launch-", plugin, "-", desc.id], |k| row().key(k))
        .role("button")
        .label(desc.title.clone())
        .w_full()
        .h(41.0)
        .px(14.0)
        .gap(16.0)
        .center_y()
        .radius(8.0)
        .fill(p.layer1)
        .border(0.5, p.border)
        .border_layout()
        .hover(p.layer2)
        .child(left);
    // Its shortcut as Desktop's neutral `Keybind` chips.
    let caps = desc.keycaps(host);
    if !caps.is_empty() {
        card = card.child(keymap::chips(p, caps));
    }
    card
}

enum TabMenuAction { ToggleFreeze(String), OpenOut(u64), CopyUrl(Option<String>), Close(String), CloseList(Vec<String>) }

#[derive(Clone, Copy)]
struct AddRowMeta { pane: SessionPane, idx: usize, launch: Launch, id: &'static str }

trait ContextMenuOps {
    fn tab_row(&self, p: &Pal, key: &str, label: &str, enabled: bool, action: TabMenuAction) -> El;
    fn add_row(&self, p: &Pal, opt: Opt, meta: AddRowMeta) -> El;
    fn surface(&self, p: &Pal, key: &'static str, label: &'static str) -> El;
    fn finish_tab(&self, menu: El, rows: El, pos: (f32, f32)) -> Vec<El>;
    fn finish_add(&self, menu: El, rows: El, pane: SessionPane) -> Vec<El>;
}

impl<H: PanelsHost + 'static> ContextMenuOps for H {
    fn tab_row(&self, p: &Pal, key: &str, label: &str, enabled: bool, action: TabMenuAction) -> El {
        menu_row::<H>(p, key, None, label, &[], enabled, move |s: &mut H, tx: &mut Tx| on_tab_menu_action(s, &action, tx))
    }
    fn add_row(&self, p: &Pal, opt: Opt, meta: AddRowMeta) -> El {
        popover::option_tx::<H>(
            p, MENU, opt,
            move |s: &mut H, tx: &mut Tx| on_add_menu_hover(s, meta.pane, meta.idx, meta.launch, meta.id, tx),
            move |s: &mut H, tx: &mut Tx| on_add_menu_pick(s, meta.launch, meta.id, meta.pane, tx),
        )
    }
    fn surface(&self, p: &Pal, key: &'static str, label: &'static str) -> El { popover::surface::<H>(p, MENU, key, label) }
    fn finish_tab(&self, menu: El, rows: El, pos: (f32, f32)) -> Vec<El> {
        layer(self, pos, menu.on_drawn_layout_tx(|s: &mut H, r, tx: &mut Tx| note_menu_drawn(s, r, tx)).child(rows), clear_menu)
    }
    fn finish_add(&self, menu: El, rows: El, pane: SessionPane) -> Vec<El> {
        let menu = menu
            .on_drawn_layout_tx(|s: &mut H, r, tx: &mut Tx| note_menu_drawn(s, r, tx))
            .on_key(|s: &mut H, ev, tx: &mut Tx| add_menu_key(s, ev, tx))
            .child(rows);
        anchored_layer(self, pane_add_key(pane), menu, clear_menu)
    }
}

fn on_tab_menu_action(host: &mut dyn PanelsHost, action: &TabMenuAction, tx: &mut Tx) {
    match action {
        TabMenuAction::ToggleFreeze(key) => crate::state::toggle_freeze(host, key, tx),
        TabMenuAction::OpenOut(id) => on_tab_menu_open_out(host, *id, tx),
        TabMenuAction::CopyUrl(url) => on_tab_menu_copy_url(host, url.as_deref(), tx),
        TabMenuAction::Close(key) => on_tab_menu_close(host, key, tx),
        TabMenuAction::CloseList(keys) => on_tab_menu_close_list(host, keys, tx),
    }
}

fn on_add_menu_hover(host: &mut dyn PanelsHost, pane: SessionPane, idx: usize, launch: Launch, id: &str, tx: &mut Tx) {
    host.side_mut().menu = SideMenu::Add { pane, active: Some(idx) };
    on_launch_hover(host, launch, id, true, tx);
}

fn note_menu_drawn(host: &mut dyn PanelsHost, r: [f32; 4], tx: &mut Tx) {
    host.side_untracked().drawn_rects.menu.set(Some(r));
    tx.live_only();
}

/// The side panel's tab and `+` menus, drawn on every platform with the one popover every menu
/// is built from (`popover::MENU`). Returns scrim and menu as siblings so the anchored menu keeps
/// its overlay paint and hit-test rank above underlying panels.
pub fn context_menus<H: PanelsHost + 'static>(host: &H, p: &Pal) -> Vec<El> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        context_menus_inner(host, host, p)
    }
    #[cfg(target_arch = "wasm32")]
    if matches!(host.side().menu, SideMenu::Closed) {
        Vec::new()
    } else {
        crate::split_bridge::context_menus(host, p)
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn context_menus_hook<H: PanelsHost + 'static>(host: &dyn std::any::Any, p: &Pal) -> Vec<El> {
    host.downcast_ref::<H>().map_or_else(Vec::new, |h| context_menus_inner(h, h, p))
}

#[inline(never)]
fn context_menus_inner(host: &dyn PanelsHost, ops: &dyn ContextMenuOps, p: &Pal) -> Vec<El> {
    // Desktop's strip menu (`side-region.tsx:375-401`): Close tab, Close other tabs and Close tabs
    // to the right, each disabled when there's nothing it closes; tabs move between panes by
    // dragging.
    match &host.side().menu {
        SideMenu::Closed => Vec::new(),
        SideMenu::Tab { key: target_key, x, y } => {
            let (tk, x, y) = (target_key.clone(), *x, *y);
            let meta = tab_menu_meta(host, target_key);
            let (has_others, has_after) = (!meta.others.is_empty(), !meta.after.is_empty());
            let mut rows = col().key("side-tab-menu-rows").w_full().padding(MENU.inset);
            if let Some(label) = meta.freeze_label {
                rows = rows.child(ops.tab_row(p, "side-tab-menu-freeze", label, true, TabMenuAction::ToggleFreeze(tk.clone())));
            }
            // A browser tab's page: open it in the default browser, or copy its address.
            if let Some((id, url)) = meta.browser {
                let has_url = url.is_some();
                rows = rows
                    .child(ops.tab_row(p, "side-tab-menu-open-out", opencode_i18n::t!("plugin.browser.menu.openPage"), has_url, TabMenuAction::OpenOut(id)))
                    .child(ops.tab_row(p, "side-tab-menu-copy-url", opencode_i18n::t!("plugin.browser.link.copy"), has_url, TabMenuAction::CopyUrl(url)))
                    .child(col().w_full().py(4.0).child(popover::divider(p, "side-tab-menu-divider")));
            }
            let rows = rows
                .child(ops.tab_row(p, "side-tab-menu-close", opencode_i18n::t!("common.closeTab"), meta.can_close, TabMenuAction::Close(tk)))
                .child(ops.tab_row(p, "side-tab-menu-close-others", opencode_i18n::t!("session.tab.closeOthers"), has_others, TabMenuAction::CloseList(meta.others)))
                .child(ops.tab_row(p, "side-tab-menu-close-after", meta.after_label, has_after, TabMenuAction::CloseList(meta.after)));
            let menu = ops.surface(p, "side-tab-menu", opencode_i18n::t!("common.key.tab")).min_w(160.0);
            ops.finish_tab(menu, rows, (x, y))
        }
        SideMenu::Add { pane, active } => {
            let pane = *pane;
            let Some(reg) = resolve_side_region(host) else { return Vec::new() };
            let entries = add_menu_entries(&reg);
            if entries.is_empty() { return Vec::new(); }
            let active = active.filter(|&i| i < entries.len());
            let mut rows = col().key("side-add-menu-rows").w_full().padding(MENU.inset);
            let mut active_key = None;
            for (idx, (pl, desc, launch)) in entries.into_iter().enumerate() {
                let key = format!("side-add-menu-{pl}-{}", desc.id);
                let caps = desc.keycaps(host);
                let lit = active == Some(idx);
                if lit { active_key = Some(key.clone()); }
                let mut o = Opt::new(key, desc.title.clone()).role("menuitem").active(lit)
                    .lead(icon(&desc.icon, popover::SLOT).color(p.icon_muted));
                if !caps.is_empty() {
                    let tone = if lit { opencode_ui::keycap::Tone::Selected } else { opencode_ui::keycap::Tone::Row };
                    o = o.trailing(opencode_ui::keycap::chord(p, &caps, opencode_ui::keycap::Size::Md, tone).key("hint"));
                }
                rows = rows.child(ops.add_row(p, o, AddRowMeta { pane, idx, launch, id: desc.id }));
            }
            let mut menu = ops.surface(p, "side-add-menu", opencode_i18n::t!("session.tab.add"))
                .min_w(220.0).focusable(true).tab_index(-1).no_focus_ring();
            if let Some(key) = active_key { menu = menu.active_descendant(key); }
            ops.finish_add(menu, rows, pane)
        }
    }
}

struct TabMenuMeta {
    freeze_label: Option<&'static str>,
    can_close: bool,
    others: Vec<String>,
    after: Vec<String>,
    after_label: &'static str,
    browser: Option<(u64, Option<String>)>,
}

/// The Freeze or Unfreeze row for tab `key`'s menu, also offered by panels with their own
/// tab menu (such as terminals). A saved tab can always be unfrozen, even with the flag off.
pub fn freeze_label(host: &dyn PanelsHost, key: &str) -> Option<&'static str> {
    let reg = resolve_side_region(host)?;
    let entry = reg.entry(key)?;
    if entry.frozen {
        return Some(opencode_i18n::t!("rune.tabs.unfreeze"));
    }
    (!entry.tab.pinned && !entry.tab.transient && host.can_freeze_tabs(&reg.session_id))
        .then(|| opencode_i18n::t!("rune.tabs.freeze"))
}

fn tab_menu_meta(host: &dyn PanelsHost, target_key: &str) -> TabMenuMeta {
    let reg = resolve_side_region(host);
    let entry = reg.as_ref().and_then(|r| r.entry(target_key));
    let can_close = entry.is_some_and(|e| e.tab.can_close());
    let freeze_label = freeze_label(host, target_key);
    let pane = entry.map_or(SessionPane::Side, |e| e.pane);
    let others: Vec<String> = reg
        .as_ref()
        .map(|r| {
            r.pane_entries(pane)
                .into_iter()
                .filter(|e| e.key != *target_key && !e.frozen && e.tab.can_close())
                .map(|e| e.key.clone())
                .collect()
        })
        .unwrap_or_default();
    // Close tabs to the right (left, right to left) of the target, in its pane (`after`).
    let after: Vec<String> = reg
        .as_ref()
        .map(|r| {
            r.pane_entries(pane)
                .into_iter()
                .skip_while(|e| e.key != *target_key)
                .skip(1)
                .filter(|e| !e.frozen && e.tab.can_close())
                .map(|e| e.key.clone())
                .collect()
        })
        .unwrap_or_default();
    let after_label = if opencode_i18n::direction() == opencode_i18n::Direction::Rtl {
        opencode_i18n::t!("common.closeTabsToLeft")
    } else {
        opencode_i18n::t!("common.closeTabsToRight")
    };
    let browser = split_panel_key(target_key)
        .filter(|(plugin, _)| *plugin == "browser")
        .and_then(|(_, tid)| tid.parse::<u64>().ok())
        .map(|id| (id, host.browser_tab_external_url(id)));
    TabMenuMeta { freeze_label, can_close, others, after, after_label, browser }
}

/// `menu` at the point (`x`, `y`), kept inside the window, over a dismiss scrim as siblings.
fn layer<H: PanelsHost + 'static>(host: &H, (x, y): (f32, f32), menu: El, close: fn(&mut dyn PanelsHost)) -> Vec<El> {
    let scrim = menu_scrim::<H>(close);
    let point = el().key("side-menu-point").absolute(x, y).unmirrored().size(0.0, 0.0);
    let placed = popover::place(host.knobs(), menu, "side-menu-point", Side::Bottom, Align::Start, 2.0);
    vec![scrim, point, placed]
}

/// `menu` anchored beneath `anchor` (`bottom-start`, 4 pt gap), over a dismiss scrim as siblings.
fn anchored_layer<H: PanelsHost + 'static>(host: &H, anchor: &str, menu: El, close: fn(&mut dyn PanelsHost)) -> Vec<El> {
    let scrim = menu_scrim::<H>(close);
    let placed = popover::place(host.knobs(), menu, anchor, Side::Bottom, Align::Start, 4.0);
    vec![scrim, placed]
}

fn menu_scrim<H: PanelsHost + 'static>(close: fn(&mut dyn PanelsHost)) -> El {
    let scrim = el()
        .key("side-menu-backdrop")
        .transition(rune::Transition::none())
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .focusable(false)
        .a11y_hidden()
        .press_focuses_below()
        .on_press(move |s: &mut H, tx: &mut Tx| close_menu_layer(s, close, tx))
        .on_secondary_press(move |s: &mut H, _: PointerPress, tx: &mut Tx| close_menu_layer(s, close, tx));
    if opencode_ui::popup::PRESS_ON_DOWN {
        scrim.press_on_down()
    } else {
        scrim
    }
}

/// A menu row as the shared popover draws one: lit while the pointer is on it.
#[allow(clippy::too_many_arguments)]
fn menu_row<H: PanelsHost + 'static>(
    p: &Pal,
    key: &str,
    glyph: Option<&'static Icon>,
    label: &str,
    caps: &[String],
    enabled: bool,
    pick: impl Fn(&mut H, &mut Tx) + 'static,
) -> El {
    let mut o = Opt::new(key.to_owned(), label.to_owned()).role("menuitem").disabled(!enabled);
    if let Some(glyph) = glyph {
        o = o.lead(icon(glyph, popover::SLOT).color(p.icon_muted));
    }
    if !caps.is_empty() {
        o = o.trailing(opencode_ui::keycap::chord(p, caps, opencode_ui::keycap::Size::Md, opencode_ui::keycap::Tone::Row).key("hint"));
    }
    popover::option::<H>(p, MENU, o, |_| {}, pick)
        .hover(p.row_active)
}

fn on_launch_card_press(host: &mut dyn PanelsHost, launch: Launch, id: &str, pane: SessionPane, tx: &mut Tx) {
    tx.instant();
    launch.run(host, id, pane, tx);
}

fn on_launch_hover(host: &mut dyn PanelsHost, launch: Launch, id: &str, inside: bool, tx: &mut Tx) {
    if inside {
        launch.hover(host, id, tx);
    }
}

fn on_tab_menu_open_out(host: &mut dyn PanelsHost, id: u64, tx: &mut Tx) {
    tx.instant();
    host.side_mut().menu = SideMenu::Closed;
    host.open_browser_tab_externally(id, tx);
}

fn on_tab_menu_copy_url(host: &mut dyn PanelsHost, url: Option<&str>, tx: &mut Tx) {
    tx.instant();
    host.side_mut().menu = SideMenu::Closed;
    if let Some(url) = url {
        tx.copy(url.to_owned());
    }
}

fn on_tab_menu_close(host: &mut dyn PanelsHost, key: &str, tx: &mut Tx) {
    release_strip_width_holds(host);
    host.side_mut().menu = SideMenu::Closed;
    close_side_tab(host, key, tx);
}

fn on_tab_menu_close_list(host: &mut dyn PanelsHost, keys: &[String], tx: &mut Tx) {
    tx.instant();
    release_strip_width_holds(host);
    host.side_mut().menu = SideMenu::Closed;
    for k in keys {
        close_side_tab(host, k, tx);
    }
}

fn on_add_menu_pick(host: &mut dyn PanelsHost, launch: Launch, id: &str, pane: SessionPane, tx: &mut Tx) {
    tx.instant();
    host.side_mut().menu = SideMenu::Closed;
    launch.run(host, id, pane, tx);
}

fn close_menu_layer(host: &mut dyn PanelsHost, close: fn(&mut dyn PanelsHost), tx: &mut Tx) {
    tx.instant();
    close(host);
}

fn clear_menu(host: &mut dyn PanelsHost) {
    host.side_mut().menu = SideMenu::Closed;
}
