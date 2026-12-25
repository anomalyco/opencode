//! Single pane frame (`pane_box`): memoized tab bar, active panel/launcher content, and empty state.

#[cfg(target_arch = "wasm32")]
use std::any::Any;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use rune::{Anim, Color, El, PointerEvent, Tx, col, el, text};
use opencode_ui::palette::Pal;
use opencode_ui::virtual_key::{with_prefixed_key, with_stack_key_parts};

use super::SIDE_SPRING;
use crate::host::PanelsHost;
use crate::keys::closing_side_entry;
use crate::menus::{LauncherPoseInput, launcher_pose_scroll, new_tab_view_in_pane};
use crate::state::{NewTabEntry, ResolvedEntry, ResolvedRegion, live_new_tabs, routed_unlisted, shown_new_tab};
#[cfg(target_arch = "wasm32")]
use crate::split_bridge::{PaneBoxCall, PaneBoxFn, PaneBoxProvider, PaneChromeRegistrar};
use crate::tabs::SessionTabs;
use crate::{PanelViewCtx, SessionPane};

use super::strip::{is_pane_focused, tab_bar};

/// Hashes an `Option<&rune::IconSource>` by exact glyph identity (static `Icon` address,
/// name, viewBox, and SVG body slice, or dynamic `OwnedIcon::id`) so distinct static icons
/// sharing a name (such as `console` vs `file:script.sh`) never collide in memo stamps.
#[inline]
pub(super) fn hash_icon_source(ic: Option<&rune::IconSource>, h: &mut impl Hasher) {
    match ic {
        None => 0u8.hash(h),
        Some(rune::IconSource::Static(s)) => {
            (1u8, std::ptr::from_ref(*s).addr(), s.name, s.view.to_bits(), s.body.as_ptr().addr(), s.body.len()).hash(h);
        }
        Some(rune::IconSource::Dynamic(d)) => {
            (2u8, d.id()).hash(h);
        }
    }
}

pub(super) fn pane_slug(pane: SessionPane) -> &'static str {
    match pane {
        SessionPane::Side => "side",
        SessionPane::Split => "split",
        SessionPane::Bottom => "bottom",
    }
}

/// Whether an empty side strip falls back to the launcher list (some launcher not opened yet).
fn launchers_fill(reg: &ResolvedRegion, pane: SessionPane) -> bool {
    pane == SessionPane::Side && reg.strip.is_empty() && reg.launchers.iter().any(|(_, d, _)| !d.opened)
}

pub(crate) fn pane_shows_new_tab_view(host: &dyn PanelsHost, reg: &ResolvedRegion, pane: SessionPane) -> bool {
    let stored = if let Some(st) = host.side().sessions.get(&reg.session_id) {
        &st.tab_state.tabs
    } else {
        SessionTabs::empty()
    };
    let held = closing_side_entry(host, reg, pane);
    let pane_active = held.map(|e| e.key.clone()).or_else(|| reg.pane_active(pane, stored));
    if shown_new_tab(host, &reg.session_id, pane, pane_active.as_deref()).is_some() {
        return true;
    }
    if held.is_some() || pane_active.as_deref().and_then(|k| reg.entry(k)).is_some() {
        return false;
    }
    if routed_unlisted(host) && stored.all.iter().any(|k| host.side_tab_on_active_server(k)) {
        return false;
    }
    launchers_fill(reg, pane)
}

/// Deterministic per-session fingerprint of `reg` and its visible side/split panes (excluding
/// global `resolved_gen`), so `side-body-{view_session}` parks warm across tab switches and
/// invalidates immediately on any tab, focus, menu, drag, launcher, or layout change.
#[allow(clippy::too_many_arguments)]
pub(super) fn hash_side_region_stamp(
    host: &dyn PanelsHost,
    p: &Pal,
    reg: &ResolvedRegion,
    panes: &[SessionPane],
    held_side: Option<&ResolvedEntry>,
    held_split: Option<&ResolvedEntry>,
    compact_side: Option<&str>,
    compact_split: Option<&str>,
    unlisted: bool,
    pose_target: Option<(SessionPane, crate::menus::PosePaneTarget)>,
    body_w: f32,
) -> u64 {
    let side = host.side();
    let stored_state = side.sessions.get(&reg.session_id);
    let stored = if let Some(st) = stored_state {
        &st.tab_state.tabs
    } else {
        SessionTabs::empty()
    };
    let preview_key = stored_state.and_then(|st| st.tab_state.preview.as_deref());
    let mut h = DefaultHasher::new();
    (
        (&reg.session_id, &reg.view_session, &reg.directory, &reg.project_id),
        (&reg.active, reg.active_pane as u8, reg.wide, unlisted, side.pane_drag.dragging()),
        (compact_side, compact_split, preview_key, panes.len()),
        pose_target.map(|(pane, t)| {
            let [br, bl] = t.bottom_corners();
            (pane as u8, t == crate::menus::PosePaneTarget::Launcher, br.to_bits(), bl.to_bits())
        }),
    )
        .hash(&mut h);
    for &pane in panes {
        let held = if pane == SessionPane::Split { held_split } else { held_side };
        let pane_active = held.map(|e| e.key.clone()).or_else(|| reg.pane_active(pane, stored));
        let active_key = pane_active.as_deref();
        let shown_new = shown_new_tab(host, &reg.session_id, pane, active_key);
        let live_new = live_new_tabs(host, &reg.session_id, pane, active_key);
        let entries = reg.pane_entries(pane);
        let focused = side.focus.is_focused() && side.active_pane_focus == pane;
        (
            pane as u8,
            active_key,
            shown_new.map(|n| n.id.as_str()),
            live_new.len(),
            entries.len(),
            (focused, side.focus.mode()),
            matches!(side.menu, crate::state::SideMenu::Add { pane: mp, .. } if mp == pane),
            side.width_holds[pane as usize]
                .active(&reg.session_id, body_w, entries.len() + usize::from(held.is_some()) + live_new.len())
                .to_bits(),
        )
            .hash(&mut h);
        for e in entries.iter().copied().chain(held) {
            let active = shown_new.is_none() && active_key == Some(e.key.as_str());
            hash_icon_source(e.tab.icon.as_ref(), &mut h);
            (
                (&e.key, e.plugin, e.pane as u8, &e.tab.id, &e.tab.title),
                (&e.tab.file, &e.tab.badge),
                (e.tab.group, e.tab.pinned, e.tab.first, e.tab.fallback, e.tab.closable as u8),
                (e.tab.missing, e.tab.hidden, e.tab.transient, e.tab.draggable),
                e.provider.lead_stamp(host, p, &e.tab, active && focused),
            )
                .hash(&mut h);
        }
        for nt in &live_new {
            nt.id.hash(&mut h);
        }
    }
    for (plugin, d, _) in &reg.launchers {
        (*plugin, d.id, d.order, d.opened, &d.title, &d.description).hash(&mut h);
    }
    h.finish()
}

struct PaneBoxArgs<'a> {
    reg: &'a ResolvedRegion,
    pane: SessionPane,
    pane_size: (f32, f32),
    env_scale: f32,
    pose_owner: Option<SessionPane>,
    held: Option<&'a ResolvedEntry>,
    compact_key: Option<&'a str>,
    flags: (bool, bool, bool, bool),
}

struct TabBarRender<'a> {
    pane: SessionPane,
    session_id: &'a str,
    bar_w: f32,
    entries: &'a [&'a ResolvedEntry],
    active: Option<&'a str>,
    preview_key: Option<&'a str>,
    new_id: Option<&'a str>,
    live_new: &'a [&'a NewTabEntry],
    reserve_toggle: bool,
    compact_bar: bool,
    in_strip: bool,
    focused: bool,
    compact_side: bool,
}

/// Rendered height of `plugins/browser/panel.js`'s address bar (`43 pt` border-box row + `1 pt` rule).
pub(crate) const BROWSER_BAR_H: f32 = 44.0;

trait PaneBoxOps {
    fn render_bar(&self, p: &Pal, bar: &TabBarRender<'_>) -> El;
    fn new_tab_view(&self, p: &Pal, reg: &ResolvedRegion, pane: SessionPane, pane_w: f32, pose: LauncherPoseInput) -> El;
    fn wire_background_press(&self, frame: El, pane: SessionPane) -> El;
    fn wire_browser_bar_hover(&self, frame: El, tab_bar_h: f32) -> El;
}

impl<H: PanelsHost + 'static> PaneBoxOps for H {
    fn render_bar(&self, p: &Pal, bar: &TabBarRender<'_>) -> El {
        if bar.compact_side {
            super::strip::compact_side_bar(self, p, bar.pane, bar.entries, bar.active, bar.new_id, bar.focused)
        } else {
            tab_bar(
                self, p, bar.pane, (bar.session_id, bar.bar_w), bar.entries, bar.active,
                bar.preview_key, bar.new_id, bar.live_new, bar.reserve_toggle,
                bar.compact_bar, bar.in_strip, bar.focused,
            )
        }
    }

    fn new_tab_view(&self, p: &Pal, reg: &ResolvedRegion, pane: SessionPane, pane_w: f32, pose: LauncherPoseInput) -> El {
        new_tab_view_in_pane(self, p, reg, pane, pane_w, pose)
    }

    fn wire_background_press(&self, frame: El, pane: SessionPane) -> El {
        frame.on_background_press(move |s: &mut H| focus_pane_background(s, pane))
    }

    fn wire_browser_bar_hover(&self, frame: El, tab_bar_h: f32) -> El {
        frame
            .on_pointer_move_local(move |s: &mut H, ev: PointerEvent, tx: &mut Tx| {
                s.on_browser_pane_pointer(ev.y, tab_bar_h, tx);
            })
            .on_hover_change(|s: &mut H, inside: bool, tx: &mut Tx| {
                if !inside {
                    s.on_browser_pane_leave(tx);
                } else {
                    tx.live_only();
                }
            })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn pane_box<H: PanelsHost + 'static>(
    host: &H,
    p: &Pal,
    reg: &ResolvedRegion,
    pane: SessionPane,
    pane_size: (f32, f32),
    env_scale: f32,
    pose_owner: Option<SessionPane>,
    held: Option<&ResolvedEntry>,
    compact_key: Option<&str>,
    flags: (bool, bool, bool, bool),
) -> El {
    #[cfg(not(target_arch = "wasm32"))]
    {
        pane_box_inner(
            host,
            host,
            p,
            PaneBoxArgs { reg, pane, pane_size, env_scale, pose_owner, held, compact_key, flags },
        )
    }
    #[cfg(target_arch = "wasm32")]
    {
        crate::split_bridge::pane_box(
            host,
            p,
            PaneBoxCall { reg, pane, pane_size, env_scale, pose_owner, held, compact_key, flags },
        )
    }
}

#[cfg(target_arch = "wasm32")]
fn pane_box_hook<H: PanelsHost + 'static>(host: &dyn Any, p: &Pal, call: PaneBoxCall<'_>) -> El {
    match host.downcast_ref::<H>() {
        Some(h) => pane_box_inner(
            h,
            h,
            p,
            PaneBoxArgs {
                reg: call.reg,
                pane: call.pane,
                pane_size: call.pane_size,
                env_scale: call.env_scale,
                pose_owner: call.pose_owner,
                held: call.held,
                compact_key: call.compact_key,
                flags: call.flags,
            },
        ),
        None => col().w_full().min_w(0.0).min_h(0.0),
    }
}

#[cfg(target_arch = "wasm32")]
impl<H: PanelsHost + 'static> PaneBoxProvider<H> for PaneChromeRegistrar {
    fn pane_box_hook() -> PaneBoxFn {
        pane_box_hook::<H>
    }
}

#[inline(never)]
fn pane_box_inner(host: &dyn PanelsHost, ops: &dyn PaneBoxOps, p: &Pal, args: PaneBoxArgs<'_>) -> El {
    let PaneBoxArgs { reg, pane, pane_size, env_scale, pose_owner, held, compact_key, flags } = args;
    let (reserve_toggle, pane_visible, in_strip, unlisted) = flags;
    let side = host.side_untracked();
    let stored_state = side.sessions.get(&reg.session_id);
    let stored = if let Some(st) = stored_state {
        &st.tab_state.tabs
    } else {
        SessionTabs::empty()
    };
    let preview_key = stored_state.and_then(|st| st.tab_state.preview.as_deref());
    let pane_active = held.map(|e| e.key.clone()).or_else(|| reg.pane_active(pane, stored));
    let (shown_new, live_new) = {
        let _paused = rune::tracked::Paused::new();
        (
            shown_new_tab(host, &reg.session_id, pane, pane_active.as_deref()),
            live_new_tabs(host, &reg.session_id, pane, pane_active.as_deref()),
        )
    };
    let mut entries = reg.pane_entries(pane);
    entries.extend(held);

    let reserve_toggle = reserve_toggle && !host.stage_active();
    let compact_active = shown_new.is_none()
        && compact_key.is_some()
        && pane_active.as_deref() == compact_key;
    // Generic chromeless rule: any sole-tab pane in effective compact mode omits its tab strip
    // entirely and relies on the panel's own expand toggle; sibling tabs reveal the bar automatically.
    let hide_bar = compact_active && entries.len() == 1 && live_new.is_empty();
    let compact_bar = (pane == SessionPane::Bottom && compact_active)
        || (pane != SessionPane::Bottom && pane_size.0 <= 88.0);
    let bar_slot = &side.tabbar_drag_w[pane as usize];
    let side_pane = pane != SessionPane::Bottom;
    // A side bar keeps the width it had when a resize drag started; compact bars hold none.
    let bar_w = match bar_slot.get() {
        _ if side_pane && (compact_bar || compact_active) => {
            bar_slot.set(None);
            if compact_bar { 0.0 } else { pane_size.0 }
        }
        Some(held) if side_pane && (side.chat_resize.dragging() || host.sidebar_resizing()) => held,
        _ => {
            bar_slot.set(Some(pane_size.0));
            pane_size.0
        }
    };
    let bar = (!hide_bar).then(|| {
        let active = pane_active.as_deref();
        let focused = is_pane_focused(host, pane, &entries, active);
        let bar_hash = compute_bar_hash(
            host, p, pane, &reg.session_id, bar_w, &entries, active, preview_key, shown_new, &live_new, reserve_toggle,
            compact_bar, in_strip, focused,
        );
        let (prefix, inner_key) = match pane {
            SessionPane::Side => ("side-tabbar-side-", "side-tabbar-side"),
            SessionPane::Split => ("side-tabbar-split-", "side-tabbar-split"),
            SessionPane::Bottom => ("side-tabbar-bottom-", "side-tabbar-bottom"),
        };
        with_prefixed_key(prefix, &reg.session_id, |bar_key| {
            rune::memo(bar_key, bar_hash, || {
                let inner = ops.render_bar(p, &TabBarRender {
                    pane,
                    session_id: reg.session_id.as_str(),
                    bar_w,
                    entries: &entries,
                    active,
                    preview_key,
                    new_id: shown_new.map(|n| n.id.as_str()),
                    live_new: &live_new,
                    reserve_toggle,
                    compact_bar,
                    in_strip,
                    focused,
                    compact_side: side_pane && compact_bar,
                });
                col().w_full().child(inner.key(inner_key))
            })
        })
    });

    let pose_input = LauncherPoseInput {
        pose_enabled: launcher_pose_scroll(host.knobs()),
        is_owner: pose_owner == Some(pane),
        env_scale,
    };
    let selected = if shown_new.is_some() {
        None
    } else {
        held.or_else(|| pane_active.as_deref().and_then(|k| reg.entry(k)))
    };
    let tab_bar_h = if hide_bar {
        0.0
    } else if pane == SessionPane::Bottom && compact_active {
        crate::width::COMPACT_BOTTOM_BAR_H + 0.5
    } else if pane != SessionPane::Bottom && pane_size.0 <= 88.0 {
        crate::width::COMPACT_SIDE_BAR_H + 0.5
    } else {
        48.5
    };
    let auto_hide_bar = selected.is_some_and(|e| e.plugin == "browser" && host.browser_bar_auto_hide(pane, &e.tab.id));
    let bar_shown = !auto_hide_bar || host.browser_bar_shown(pane);

    let content = if shown_new.is_some() {
        ops.new_tab_view(p, reg, pane, pane_size.0, pose_input)
    } else if let Some(selected) = selected {
        render_selected_panel(host, p, reg, pane, pane_size, env_scale, selected, tab_bar_h, auto_hide_bar, bar_shown, pane_visible)
    } else if unlisted && stored.all.iter().any(|k| host.side_tab_on_active_server(k)) {
        // Desktop lists a restored tab hidden while its plugin loads the session's store (`btw/renderer.tsx`):
        // no tab is drawn and the pane stays blank; the placeholder is for a strip that stores no tab.
        col().key("side-pending").w_full().grow(1.0).min_h(0.0)
    } else if launchers_fill(reg, pane) {
        ops.new_tab_view(p, reg, pane, pane_size.0, pose_input)
    } else {
        empty_pane_view(p)
    };

    let slug = pane_slug(pane);
    let mut frame = ops.wire_background_press(
        with_prefixed_key("pane-", slug, |k| col().key(k)).w_full().min_w(0.0).min_h(0.0),
        pane,
    );
    if auto_hide_bar {
        frame = ops.wire_browser_bar_hover(frame, tab_bar_h);
    }
    // Keep `pane-panel-{slug}` mounted unconditionally so showing or hiding the tab bar, opening a
    // launcher, or emptying the pane does not shift descendant key paths and drop focus or scroll.
    let mut panel = with_prefixed_key("pane-panel-", slug, |k| col().key(k))
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0);
    if auto_hide_bar {
        panel = panel.clip_soft(0.0);
    }
    if let Some(bar) = bar {
        let is_compact = side_pane && compact_bar;
        let active_tab_key = if let Some(nt) = shown_new {
            (!is_compact).then(|| ["side-new-", nt.id.as_str()].concat())
        } else {
            pane_active
                .as_deref()
                .filter(|k| entries.iter().any(|e| e.key == *k))
                .map(|k| {
                    let prefix = if is_compact {
                        "side-compact-tab-"
                    } else {
                        "side-tab-"
                    };
                    super::strip::prefixed_safe_id(prefix, k)
                })
        };
        if let Some(tab_key) = active_tab_key {
            panel = panel.role("tabpanel").labelled_by(tab_key);
        }
        // `tabs.css:589`: `border-bottom: 0.5px solid border-base`, a device pixel of room.
        frame
            .child(bar)
            .child(rune::rule(0.5, p.border))
            .child(panel.child(content))
    } else {
        frame.child(panel.child(content))
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_bar_hash(
    host: &dyn PanelsHost,
    p: &Pal,
    pane: SessionPane,
    session_id: &str,
    pane_w: f32,
    entries: &[&ResolvedEntry],
    pane_active: Option<&str>,
    preview_key: Option<&str>,
    shown_new: Option<&NewTabEntry>,
    live_new: &[&NewTabEntry],
    reserve_toggle: bool,
    compact_bar: bool,
    in_strip: bool,
    focused: bool,
) -> u64 {
    let mut h = DefaultHasher::new();
    let side = host.side_untracked();
    (
        (
            (p.theme, p.generation, p.dark),
            opencode_i18n::locale().id(),
            opencode_ui::keymap::overrides::version(),
            pane as u8,
            session_id,
            pane_w.to_bits(),
            pane_active,
        ),
        (
            preview_key,
            shown_new.map(|n| n.id.as_str()),
            (reserve_toggle, compact_bar, in_strip),
            (focused, side.focus.mode()),
            matches!(side.menu, crate::state::SideMenu::Add { pane: mp, .. } if mp == pane),
            side.pane_drag.dragging(),
            entries.len(),
            live_new.len(),
            side.width_holds[pane as usize]
                .active(session_id, pane_w, entries.len() + live_new.len())
                .to_bits(),
            (
                host.panel_end_slots_version(),
                pane == SessionPane::Side && host.panel_header_window_drag(),
                if pane == SessionPane::Side { host.panel_chrome().lead_inset.to_bits() } else { 0 },
                host.timeline_hidden(),
            ),
        ),
    )
        .hash(&mut h);
    for e in entries {
        let active = shown_new.is_none() && pane_active == Some(e.key.as_str());
        hash_icon_source(e.tab.icon.as_ref(), &mut h);
        (
            (&e.key, e.plugin, &e.tab.id, &e.tab.title, &e.tab.file, &e.tab.badge),
            (
                e.tab.pinned,
                e.tab.first,
                e.tab.closable as u8,
                e.tab.missing,
                e.tab.transient,
                e.tab.draggable,
                e.provider.lead_stamp(host, p, &e.tab, active && focused),
            ),
        )
            .hash(&mut h);
    }
    for nt in live_new {
        nt.id.hash(&mut h);
    }
    h.finish()
}

#[allow(clippy::too_many_arguments)]
fn render_selected_panel(
    host: &dyn PanelsHost,
    p: &Pal,
    reg: &ResolvedRegion,
    pane: SessionPane,
    pane_size: (f32, f32),
    env_scale: f32,
    selected: &ResolvedEntry,
    bar_h: f32,
    auto_hide_bar: bool,
    bar_shown: bool,
    visible: bool,
) -> El {
    let side = host.side_untracked();
    let avail_h = (pane_size.1 - bar_h).max(1.0) + if auto_hide_bar { BROWSER_BAR_H } else { 0.0 };
    let vctx = PanelViewCtx {
        plugin: selected.plugin,
        session_id: &reg.view_session,
        directory: &reg.directory,
        project_id: &reg.project_id,
        pane,
        pane_size: (pane_size.0, avail_h),
        env_scale,
        tab: &selected.tab,
        visible,
        focused: side.focus.is_focused() && side.active_pane_focus == pane,
        mobile: false,
    };
    let panel_el = selected.provider.render(host, p, &vctx);
    let wrap = match selected.tab.group {
        Some(g) => with_stack_key_parts(&["panel-", selected.plugin, "-", g], |k| col().key(k)),
        None => with_prefixed_key("panel-", &selected.key, |k| col().key(k)),
    };
    if auto_hide_bar {
        let sw = opencode_ui::style::settled_software();
        wrap.pin(Some(0.0), Some(-BROWSER_BAR_H), Some(0.0), Some(0.0))
            .offset(0.0, if bar_shown { BROWSER_BAR_H } else { 0.0 })
            .offset_motion(if sw { Anim::INSTANT } else { SIDE_SPRING.into() })
            .child(panel_el)
    } else {
        wrap.w_full().grow(1.0).min_h(0.0).child(panel_el)
    }
}

/// A pane that shows nothing (`side-region.tsx`'s empty state): OpenCode's mark, 56 wide at 10%,
/// over "Select a file to open" in `text-weak`, raised a little off centre.
fn empty_pane_view(p: &Pal) -> El {
    // `Mark` on its 16 by 20 grid at 3.5x: the O in `icon-strong-base`, its shadow in `icon-weak-base`.
    let u = 3.5;
    // The 5 bars are pairwise disjoint, so premultiplying 0.1 into each fill matches container
    // `.opacity(0.1)` pixel-for-pixel in the main render pass with zero offscreen `Kind::Layer`.
    let bar = |x: f32, y: f32, w: f32, h: f32, c: Color| {
        el().absolute(x * u, y * u).size(w * u, h * u).fill(c.alpha(c.a * 0.1))
    };
    let mark = el()
        .key("side-empty-mark")
        .size(16.0 * u, 20.0 * u)
        .child(bar(4.0, 8.0, 8.0, 8.0, p.v1_icon_weak))
        .child(bar(0.0, 0.0, 16.0, 4.0, p.v1_icon_strong))
        .child(bar(0.0, 16.0, 16.0, 4.0, p.v1_icon_strong))
        .child(bar(0.0, 4.0, 4.0, 12.0, p.v1_icon_strong))
        .child(bar(12.0, 4.0, 4.0, 12.0, p.v1_icon_strong));
    col()
        .key("side-empty")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .center()
        .px(24.0)
        // `pt-2`, `-mt-4` and `pb-42` centre the group at (height - 192) / 2.
        .pb(8.0 + 16.0 + 168.0)
        .gap(24.0)
        .child(mark)
        // Desktop's line box measures 25.2 (14 at 1.8).
        .child(
            text(opencode_i18n::t!("session.files.selectToOpen"))
                .font(rune::TextStyle::new(14.0, 400.0).lh(25.2))
                .color(p.v1_text_weak)
                .wrap()
                .align(rune::Align::Center)
                .max_w(224.0),
        )
}

fn focus_pane_background(host: &mut dyn PanelsHost, pane: SessionPane) {
    let side = host.side_mut();
    side.focus.press();
    side.active_pane_focus = pane;
    host.set_composer_focused(false);
}
