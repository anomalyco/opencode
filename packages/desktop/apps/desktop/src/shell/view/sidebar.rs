use rune::Shadow;
use rune_kit::headless::split_drag::{
    self, DragDirection, SplitDragConfig, SplitDragEffect, SplitDragEvent, SplitDragState,
};
use rune_kit::shell::TabOrientation;
use rune_knobs::{Group, Knob};

use super::*;
use crate::layout_state::{PeekEvent, SidebarPeekState};
use opencode_i18n::t;

mod auto_sections;
pub(crate) mod customized;
mod list_stamp;
mod menu;
pub(crate) mod grouping;
pub(crate) mod pinned_area;
pub(crate) mod recent;
pub(crate) mod recent_view;
pub(crate) mod pins;
pub(super) mod rows;
use rows::{block_transition, tab_transition};
pub(crate) mod sections;
pub(crate) mod selection;
pub(crate) mod tab_groups;
pub(crate) mod state;

// ---------------------------------------------------------------------------------------------
// Sidebar: Desktop's vertical tabs (`shell.tsx`, `titlebar.tsx`, `tab-strip.tsx`). Top tabs have
// none: the aside narrows to nothing and its tabs fly to the titlebar.

/// Default, minimum and maximum widths (`shell.tsx`'s `tabsWidth` and its ResizeHandle).
pub const SIDEBAR_W: f32 = 240.0;
pub const SIDEBAR_MIN: f32 = 136.0;
pub const SIDEBAR_MAX: f32 = 640.0;
/// The sidebar's start and end padding (`--sidebar-inset-start`, `--sidebar-inset-end`).
pub(super) const INSET_START: f32 = 11.0;
pub(super) const INSET_END: f32 = 3.0;
/// The sidebars' shared spring, "smooth" (`panel-motion.ts`).
pub(super) const SIDEBAR_SPRING: Spring = Spring::new(0.3, 0.0);
/// Under Reduce Motion a peek fades in place (`0.15s`).
const PEEK_FADE: Spring = Spring::new(0.15, 0.0);
/// How far a closed panel's contents dim at the end of the flight.
pub(super) const FADE_FLOOR: f32 = 0.5;
/// The peek's edge zone starts this far below the sidebar's top, clear of the traffic lights
/// and the toggle (`sidebar-peek.ts`); the corridor reaches this far past the sidebar.
const EDGE_TOP: f32 = 56.0;
const CORRIDOR: f32 = 15.0;

/// How far in from the window's start the pointer must be for the sidebar to peek. Desktop's
/// 24 (its 8pt gutter and 16 more) caught passes to the panel's first column.
pub const PEEK_EDGE: Knob = Knob::new("Peek edge", 2.0, 24.0, 6.0).step(1.0).about("How close to the edge it opens");
/// How long the pointer rests there first (Desktop's 40 ms).
pub const PEEK_DELAY: Knob = Knob::new("Peek delay", 0.0, 0.4, 0.08).step(0.01).about("Rest at the edge before it opens");
/// The slide in's and the slide out's springs, with no bounce (Desktop's 0.18 s both ways).
pub const PEEK_IN: Knob = Knob::new("Peek in", 0.08, 0.4, 0.18).step(0.01).about("Slide-in spring duration");
pub const PEEK_OUT: Knob = Knob::new("Peek out", 0.06, 0.4, 0.13).step(0.01).about("Slide-out spring duration");
/// The shadow along the peek's end edge: its strength, and the soft layer's blur.
pub const PEEK_SHADOW: Knob = Knob::new("Peek shadow", 0.0, 3.0, 1.8).step(0.05).about("Strength of the edge shadow");
pub const PEEK_SHADOW_BLUR: Knob = Knob::new("Peek shadow blur", 0.0, 64.0, 28.0).step(1.0).about("How far the soft shadow spreads");
pub const PEEK_KNOBS: Group = Group::new("Sidebar peek", "window", &[PEEK_EDGE, PEEK_DELAY, PEEK_IN, PEEK_OUT, PEEK_SHADOW, PEEK_SHADOW_BLUR]);

/// Home, Search sessions and New session (`data-titlebar-tab-action`): 28pt rows, `px-2 gap-2`,
/// faint until hovered or pressed, their keys as keycap chips at the row's end on hover or
/// keyboard focus (`titlebar.tsx` SidebarAction, `recently-closed-tabs-menu.tsx`).
pub(super) fn action_row(p: &Pal, key: &str, glyph: &'static Icon, label: &str, keys: Vec<String>, pressed: bool) -> El {
    let ink = if pressed { p.text } else { p.faint };
    // `text-[13px] leading-[var(--line-height-compact)]` (no negative tracking), `min-w-0 truncate`.
    let name = || text(label).font(TextStyle::new(13.0, 440.0).lh(16.0)).color(ink).group_color(p.text).truncate();
    let r = row()
        .key(key)
        .role("button")
        .label(label)
        .h(28.0)
        .w_full()
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .focus_inset(p)
        .hover_group_focus()
        .hover(if pressed { Color::TRANSPARENT } else { p.hover })
        .press(if pressed { Color::TRANSPARENT } else { p.pressed })
        .hover_motion(INSTANT, INSTANT)
        .child(icon(glyph, 16.0).color(ink).group_color(p.text));
    let r = if pressed { r.fill(p.pressed) } else { r };
    if keys.is_empty() {
        return r.child(name());
    }
    // `ms-auto hidden shrink-0 group-hover:block group-focus-visible:block`: the keys take room
    // only while they show, and the label shortens for them. A group's styles paint and lay
    // nothing out, so the row holds both layouts and shows one.
    let whole = Some(0.0);
    r.child(
        el().key("name")
            .grow(1.0)
            .min_w(0.0)
            .h(28.0)
            .child(row().key("rest").pin(whole, whole, whole, whole).center_y().child(name()).group_opacity(1.0, 0.0))
            .child(
                // Desktop's keys never shrink, so in a sidebar too narrow for them they run past
                // the row's end. Here they wrap out of sight instead and the label keeps the row.
                row().key("keyed")
                    .pin(whole, whole, whole, whole)
                    .flex_wrap()
                    .gap(8.0)
                    .clip_soft(0.0)
                    .a11y_hidden()
                    .group_opacity(0.0, 1.0)
                    .child(row().grow(1.0).min_w(0.0).h(28.0).center_y().child(name()))
                    .child(row().key("hint").h(28.0).center_y().child(opencode_ui::keycap::chord(p, &keys, opencode_ui::keycap::Size::Md, opencode_ui::keycap::Tone::Selected))),
            ),
    )
}

/// The docked sidebar: its aside's width moves the panel's edge while its contents keep their
/// width, pinned to that edge. Top tabs keep the aside at no width, empty.
///
/// The hover peek is the same contents, slid out over the panel while the aside stays shut
/// (`sidebar-peek.css`): one layer that mounts nothing, so no row flies on its own, and docking
/// from a peek only widens the aside under it.
pub(crate) fn sidebar(s: &App, p: &Pal) -> El {
    let switching = s.switching_layout();
    // The aside reaches into the gap before the panel, taking it back with its end margin so the
    // panel keeps its place: scroll thumbs can run past the sidebar's end inside the aside's clip.
    let aside = el().key("sidebar").role("navigation").h_full().mr(-GAP_ROOM).motion(if switching { GLIDE } else { SIDEBAR_SPRING });
    if !s.shows_sidebar() {
        return aside.w(GAP_ROOM).clip_soft(0.0);
    }
    let dragging = matches!(*s.gestures.sidebar_drag, Resize::Dragging(_));
    let (w, open, peek, k) = (effective_w(s), *s.sidebar_open, s.peek_state(), &s.diag.knobs);
    let peek_shown = peek.shown();
    let reduced = *s.appearance_state.reduced_motion;
    // Past the window's start: closed, or a peek sliding away. Under Reduce Motion a peek fades
    // where it is instead.
    let away = !open && !peek.open();
    // Away past the window's start edge: its left, or its right in a right-to-left window (an
    // offset is physical, so it turns with the direction here).
    let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
    let surface = w + if peek_shown { GAP_ROOM } else { 0.0 };
    let x = if away && !(reduced && peek_shown) { if rtl { surface } else { -surface } } else { 0.0 };
    let slide = match peek {
        SidebarPeekState::Leaving { .. } => Spring::new(k.get(&PEEK_OUT), 0.0),
        _ if peek_shown => Spring::new(k.get(&PEEK_IN), 0.0),
        _ => SIDEBAR_SPRING,
    };
    // Docked collapse/expand dims the sidebar into `p.bg_deep` with a leaf scrim instead of
    // animating `sidebar-inner`'s subtree opacity: fractional subtree opacity under `aside`'s
    // shrinking/growing clip isolates the sidebar into an offscreen `Rgba16Float` layer whose
    // target reallocates across 64 px buckets mid-flight. Blending `p.bg_deep` over a
    // `p.bg_deep`-backed surface produces the same pixels in the main pass with zero extra passes.
    // A peek is solid from its first frame (fading in place over the panel only under Reduce Motion).
    let (inner_opacity, inner_fade): (f32, rune::Anim) = match () {
        _ if peek_shown && reduced => (if away { 0.0 } else { 1.0 }, PEEK_FADE.into()),
        _ if !peek_shown && reduced && !open => (0.0, SIDEBAR_SPRING.into()),
        _ => (1.0, INSTANT),
    };
    let (dim_opacity, dim_fade): (f32, rune::Anim) = match () {
        _ if peek_shown || reduced => (0.0, INSTANT),
        _ if open => (0.0, SIDEBAR_SPRING.into()),
        _ => (1.0 - FADE_FLOOR, SIDEBAR_SPRING.into()),
    };
    let row_h = chrome().row_h;
    let body = contents_region(s, p, chrome().top() - row_h, peek_shown);
    let dim = el()
        .key("sidebar-dim")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(p.bg_deep)
        .opacity(dim_opacity)
        .opacity_motion(dim_fade)
        .a11y_hidden();
    let mut inner = col()
        .key("sidebar-inner")
        .w(surface)
        .pin(Some(0.0), Some(row_h), None, Some(0.0))
        .fill(p.bg_deep)
        .offset(x, 0.0)
        .offset_motion(slide)
        .opacity(inner_opacity)
        .opacity_motion(inner_fade)
        .child(body)
        .child(dim);
    // Lifted off the panel along its end edge while peeking; omit the shadows while docked
    // (`lift == 0.0`) so `VisualRare::shadows` stays unallocated across docked toggles while
    // Rune's staying/retreating shadow tracks fade them in on peek and out on leave/dock.
    let lift = if peek.open() { k.get(&PEEK_SHADOW) } else { 0.0 };
    if lift > 0.0 {
        let tint = |c: Color| c.alpha((c.a * lift).min(1.0));
        let blur = k.get(&PEEK_SHADOW_BLUR);
        inner = inner
            // The shadow falls over the chat, on the side away from the window's edge.
            .box_shadow(Shadow { x: if rtl { -blur / 3.0 } else { blur / 3.0 }, blur, color: tint(p.shadow), ..Shadow::default() })
            .box_shadow(Shadow { x: if rtl { -1.0 } else { 1.0 }, blur: 4.0, color: tint(p.shadow), ..Shadow::default() })
            .box_shadow(Shadow { color: tint(p.floating[2].color), ..p.floating[2] });
    }
    // Out of sight it's out of reach: no Tab stops past the window's edge, nothing a reader
    // reads as on screen (Desktop's `guardClosingFocus` hides the closed panel the same way).
    if away && !peek_shown {
        inner = inner.inert().a11y_hidden();
    }
    let mut aside = aside.w(if open { w } else { 0.0 } + GAP_ROOM);
    if open && dragging {
        let lv = s.kernel.slots.untracked(&SIDEBAR_LIVE);
        lv.aside_w.snap(w + GAP_ROOM);
        lv.inner_w.snap(surface);
        inner = inner.live_width(&lv.inner_w);
        aside = aside.live_width(&lv.aside_w);
    }
    if peek_shown {
        // Over the panel, which comes after it; the aside's clip would hide it.
        aside.child(inner.raise())
    } else {
        aside.clip_soft(0.0).child(inner)
    }
}

/// How far the aside reaches past the sidebar into the gap before the panel (`--shell-inline-inset`).
const GAP_ROOM: f32 = 8.0;

/// Per-window `Live` bindings for dragging the left sidebar divider via `El::live_width` +
/// `Tx::live_only()` with zero `view()` calls or commits on steady 1 px drag frames.
pub(crate) struct SidebarLive {
    /// Untracked drag state machine (`current` updates per pixel without bumping tracked
    /// `sidebar_drag`, which stores only the coarse `Resize` phase and drag-start anchor).
    pub(crate) drag: std::cell::Cell<SplitDragState>,
    /// `sidebar` aside width (`w + GAP_ROOM`).
    pub(crate) aside_w: rune::Live<f32>,
    /// `sidebar-inner` surface width (`w + peek_gap`).
    pub(crate) inner_w: rune::Live<f32>,
    /// `peek-corridor` width (`w + peek_gap + CORRIDOR`).
    pub(crate) corridor_w: rune::Live<f32>,
    /// `sidebar-toggle` horizontal offset relative to `from` when `chrome().sidebar_header()`.
    pub(crate) toggle_offset: rune::Live<[f32; 2]>,
    /// Right-pinned `bottom-dock-wrap` / `server_cover` width (`laid_w - w`) while dragging.
    pub(crate) bottom_dock_w: rune::Live<f32>,
}

impl Default for SidebarLive {
    fn default() -> Self {
        Self {
            drag: std::cell::Cell::new(SplitDragState::Idle),
            aside_w: rune::Live::new(SIDEBAR_W + GAP_ROOM),
            inner_w: rune::Live::new(SIDEBAR_W),
            corridor_w: rune::Live::new(SIDEBAR_W + CORRIDOR),
            toggle_offset: rune::Live::new([0.0, 0.0]),
            bottom_dock_w: rune::Live::new(0.0),
        }
    }
}

/// Kernel slot owning this window's live sidebar resize handles (keeps `App` field count flat).
pub(crate) static SIDEBAR_LIVE: opencode_kernel::Slot<SidebarLive> = opencode_kernel::Slot::new();

/// Effective sidebar width: active interior-mutable drag width while dragging, else `*s.sidebar_w`.
pub(crate) fn effective_w(s: &App) -> f32 {
    let base = *s.sidebar_w;
    if matches!(rune::Tracked::untracked(&s.gestures.sidebar_drag), Resize::Dragging(_))
        && let Some(w) = s.kernel.slots.untracked(&SIDEBAR_LIVE).drag.get().current_value()
    {
        return w;
    }
    base
}

/// A floating mount covers the panel gutter as additional end padding
/// (`shell/shell.tsx`, `sidebar-peek.css`, 9b57cc05cb). Rows stay docked in place.
fn surface_width(s: &App) -> f32 {
    effective_w(s) + if s.peek_state().shown() { GAP_ROOM } else { 0.0 }
}

/// Narrow untracked `SessionInfo` stamp for the active sidebar surface: tab-only modes hash
/// `sessions_lineage_version` plus open tabs (and pins when mounted), and list surfaces hash a
/// cached `(sessions_lineage_version, visible_row_digest)` with relative-age-bucketed `updated`
/// timestamps so same-order streaming ticks on an already-top session never rebuild the sidebar.
fn sidebar_sessions_stamp(s: &App) -> (u8, u64, u64) {
    if !s.shows_sidebar() {
        return (0, 0, 0);
    }
    use crate::tabs::actions::NavSurface;
    match s.nav_surface() {
        NavSurface::Narrow
        | NavSurface::PlainTabs
        | NavSurface::Sections
        | NavSurface::TabGroups => (1, super::tab_strip::open_tabs_sessions_stamp(s, false), 0),
        NavSurface::ConsolidatedTabs
        | NavSurface::ConsolidatedSections
        | NavSurface::NewNavTabs => (2, super::tab_strip::open_tabs_sessions_stamp(s, true), 0),
        surface @ (NavSurface::Inbox
        | NavSurface::Customize
        | NavSurface::Recent
        | NavSurface::ConsolidatedList
        | NavSurface::NewNavSessions) => list_stamp::stamp(s, surface),
    }
}

/// Untracked inputs shared by every sidebar cache boundary. Nested regions propagate
/// Tracked/Cx reads, not input hashes: the outer region must see gutter changes too.
pub(super) fn region_inputs(s: &App, p: &Pal) -> impl std::hash::Hash {
    (
        (p.theme, p.generation, p.dark),
        chrome(),
        opencode_i18n::locale().id(),
        crate::plugin_host::sidebar_surfaces_version(s, chrome().layout != crate::layout_state::TabLayout::Horizontal),
        crate::plugin_host::ui::tooltip::slot_version_any(s, &["slot:sidebar.header:", "slot:sidebar.section:", "titlebar:"]),
        crate::keymap::overrides::version(),
        sidebar_sessions_stamp(s),
        super::inbox::restore_stamp(s),
        (
            crate::servers::version(),
            crate::servers::health::version(),
            crate::servers::runtime::sidecar_stamp(),
            crate::plugin_host::server_sources::version(),
            crate::projects::home::store_version(),
            opencode_kit::model::project_sandboxes_version(),
        ),
        // Native gutters are measured after layout, outside Tracked state. A list must
        // rebuild once when its scrollbar appears/disappears, even if its rows are unchanged.
        ["tab-groups-scroll", "customize-scroll", "recent-scroll", "consolidated-scroll",
            crate::tabs::sections::SCROLL_KEY, "inbox-scroll", "inbox-working-rows"]
            .map(|key| opencode_ui::scroller::gutter(key) > 0.0),
    )
}

/// Isolates the sidebar's contents in their own region so toggling `sidebar_open` or changing
/// hover-peek state reuses the built session list, actions, and controls without rebuilding them.
fn contents_region(s: &App, p: &Pal, top: f32, peek_shown: bool) -> El {
    let inputs = (region_inputs(s, p), peek_shown);
    rune::region_with("sidebar-contents", &inputs, || contents(s, p, top, peek_shown, &inputs))
}

/// What the sidebar holds, `w` wide from `top` down: the header line where the traffic lights
/// share it, Home, Search sessions and New session, then the tabs (or the inbox).
fn contents(s: &App, p: &Pal, top: f32, peek_shown: bool, inputs: impl std::hash::Hash) -> El {
    let chrome = chrome();
    let show_actions = s.nav_surface() != crate::tabs::actions::NavSurface::NewNavSessions;
    let actions_el = show_actions.then(|| {
        let settings_open = s.settings_open();
        let home = s.route == Route::Home && !settings_open;
        let automations_open = *s.route == Route::Automations && !settings_open;
        let nav_proto = s.settings.navigation_prototype();
        let proj_nav = s.project_navigation();
        let actions_inputs = (
            (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
            opencode_i18n::locale().id(),
            session_view::scroller::device_scale().to_bits(),
            crate::keymap::overrides::version(),
            (home, automations_open, settings_open, nav_proto, proj_nav),
        );
        rune::region_with("sidebar-actions", actions_inputs, || {
            col()
                .key("sidebar-actions")
                .w_full()
                .gap(3.0)
                .children(actions(p, home, automations_open, settings_open, nav_proto, proj_nav))
        })
    });
    let header_slots = crate::plugin_host::sidebar_header_slots(s, p);
    let has_native_header = chrome.sidebar_header();
    let header_in_row = has_native_header && !header_slots.is_empty();
    let header_standalone = !has_native_header && !header_slots.is_empty();
    let mut header_slots_iter = Some(header_slots);
    col()
        .key("sidebar-contents")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .pt(top)
        .pl(INSET_START)
        .pr(if peek_shown { INSET_END + GAP_ROOM } else { INSET_END })
        .pb(10.0)
        // Shares the session header's 48px centre line with the traffic lights; drags the window.
        // A titlebar row above holds the toggle instead (`titlebar.tsx` on Windows).
        .children(has_native_header.then(|| {
            row()
                .key("sidebar-header")
                .w_full()
                .h(48.0)
                .mb(2.0)
                .gap(8.0)
                .center_y()
                .window_drag()
                // The lights' end, less the sidebar's start padding.
                .child(el().key("lights").w((chrome.lights_end - INSET_START).max(0.0)).h(28.0))
                // Linux has no titlebar row with side tabs, so its app menu leads this header
                // (official `titlebar.tsx`'s `linux()` branch, opencode#65912): its glyph sits 2
                // further into its slot than the sidebar's icons sit into their rows (`-ms-0.5`).
                .children(cfg!(target_os = "linux").then(|| crate::app_menu::button(s, p).ml(-2.0)))
                .child(spacer())
                .children(header_in_row.then(|| {
                    row()
                        .key("plugin-sidebar-header")
                        .gap(4.0)
                        .center_y()
                        .no_window_drag()
                        .children(header_slots_iter.take().unwrap_or_default())
                }))
                // The toggle floats above (see `sidebar_toggle`); its slot keeps the row's shape.
                .child(el().key("toggle-slot").size(28.0, 28.0))
        }))
        .children(header_standalone.then(|| {
            row()
                .key("plugin-sidebar-header")
                .w_full()
                .min_h(28.0)
                .mb(4.0)
                .gap(4.0)
                .center_y()
                .children(header_slots_iter.take().unwrap_or_default())
        }))
        .children(actions_el)
        .children({
            let sections = crate::plugin_host::sidebar_section_slots(s, p);
            (!sections.is_empty()).then(|| col().key("plugin-sidebar-sections").w_full().mt(10.0).gap(8.0).children(sections))
        })
        .children(show_actions.then(|| {
            if crate::tabs::groups::on(s) { tab_groups::controls(s, p) } else { el().key("tabs-gap").w_full().h(16.0) }
        }))
        // The history header reads sidebar_w to decide which buttons fit. Its resize must
        // not rebuild the session list, whose rows only need the new layout constraints.
        .child(rune::region_with("sidebar-list", inputs, || {
            // A region owns its root key. Keep each surface's key below it so switches
            // crossfade and different scrollers never share a node or scroll offset.
            col().key("sidebar-list").w_full().grow(1.0).shrink().min_h(0.0).child(list(s, p))
        }))
        .children(selection::bar(s, p))
        .children(crate::plugin_host::sidebar_items(s, p))
}

/// Home, Search sessions and New session; Customize trades Home for Settings at the end;
/// Consolidated lists New session, Sessions and Settings (`titlebar.tsx`, #64668).
fn actions(p: &Pal, home: bool, automations_open: bool, settings_open: bool, nav_proto: bool, proj_nav: bool) -> Vec<El> {
    let new = || action_row(p, "new", &ic::EDIT, t!("command.session.new"), crate::keymap::Bind::TabNew.keycaps(), false)
        .matched(super::titlebar::NAV_NEW).matched_crop().motion(GLIDE)
        .preserve_focus_on_press(true)
        .on_press(|s: &mut App, tx: &mut Tx| s.new_session(tx))
        .on_secondary_press(|s: &mut App, press, tx| crate::recently_closed::open(s, press, tx));
    let home_row = || {
        let label = if nav_proto { t!("sidebar.sessions") } else { t!("home.title") };
        action_row(p, "home", &pinned_area::SESSIONS_STACK, label, crate::keymap::Bind::Home.keycaps(), home)
            .matched(super::titlebar::NAV_HOME).matched_crop().motion(GLIDE)
            .on_press(|s: &mut App, tx: &mut Tx| {
                s.toggle_home(tx);
            })
    };
    let search = || {
        action_row(p, "search", &ic::MAGNIFYING_GLASS, t!("command.session.search"), crate::keymap::Bind::SessionSearch.keycaps(), false)
            .matched(super::titlebar::NAV_SEARCH).matched_crop().motion(GLIDE)
            .on_press(|s: &mut App, tx: &mut Tx| {
                s.close_settings();
                s.open_session_search(tx)
            })
    };
    let settings = || {
        action_row(p, "sidebar-settings", &ic::SETTINGS_GEAR, t!("sidebar.settings"), crate::keymap::Bind::Settings.keycaps(), settings_open)
            .on_press(|s: &mut App, tx: &mut Tx| s.toggle_settings(tx))
    };
    // No active count on the Automations sidebar item (`packages/app/src/shell/titlebar/titlebar.tsx:535`, `opencode#67187`).
    let automations = || {
        action_row(p, "vertical-tabs-automations", &crate::automations::CLOCK, t!("automations.title"), vec![], automations_open)
            .matched(super::titlebar::NAV_AUTOMATIONS).matched_crop().motion(GLIDE)
            .on_press(|s: &mut App, tx: &mut Tx| crate::automations::toggle(s, tx))
    };
    let mut out = Vec::with_capacity(4);
    if nav_proto {
        out.push(new());
        out.push(home_row());
        out.push(automations());
        out.push(settings());
    } else if proj_nav {
        out.push(new());
        out.push(search());
        out.push(automations());
        out.push(settings());
    } else {
        out.push(home_row());
        out.push(search());
        out.push(automations());
        out.push(new());
    }
    out
}

/// The sidebar's list: shares `App::nav_surface` with `App::nav_order` so rendered order and
/// keyboard navigation never drift apart.
fn list(s: &App, p: &Pal) -> El {
    use crate::tabs::actions::NavSurface;
    match s.nav_surface() {
        // A switch crossfades the whole list, and the active session's tab flies into its card
        // (`shell-active-{id}`), which landing the list's changes at once would keep from flying.
        NavSurface::Inbox => super::inbox::inbox(s, p, (INSET_START, INSET_END)),
        // Experimental › Organize vertical sidebar: side tabs alone (`titlebar.tsx:814-826`).
        NavSurface::Customize => customized::customized(s, p),
        NavSurface::Recent => recent::recent(s, p),
        NavSurface::ConsolidatedList => recent::recent_consolidated(s, p),
        NavSurface::ConsolidatedSections => sections::list(s, p, pinned_area::vertical(s, p, true)),
        NavSurface::ConsolidatedTabs => pinned_area::side_tabs(s, p),
        NavSurface::TabGroups => tab_groups::list(s, p),
        NavSurface::Sections => sections::list(s, p, None),
        NavSurface::NewNavSessions => crate::shell::navigation::list::view(s, p),
        NavSurface::NewNavTabs => crate::shell::navigation::tabs::vertical(s, p),
        NavSurface::Narrow | NavSurface::PlainTabs => tab_strip(s, p, "tabs", TabOrientation::Vertical, None, None),
    }
}

/// The hover peek's two zones (`sidebar-peek.ts`): resting at the window's start edge slides
/// the closed sidebar out over the panel (see `sidebar`), and straying past the corridor over
/// it and the toggle sends it back. They only read where the pointer is, never taking a press,
/// and stay mounted with the sidebar, open or closed, so neither misses an enter or a leave. The
/// window draws them first, under the sidebar: on top, a right-click on a row found them, not
/// the row, and opened no menu.
pub(crate) fn peek(s: &App) -> Vec<El> {
    if !s.shows_sidebar() {
        return vec![];
    }
    let chrome = chrome();
    let edge = el()
        .key("peek-edge")
        .pin(Some(0.0), Some(chrome.top() + EDGE_TOP), None, Some(0.0))
        .w(s.diag.knobs.get(&PEEK_EDGE))
        .on_hover_change(|s: &mut App, inside, tx: &mut Tx| {
            tx.live_only();
            let can_peek = !*s.sidebar_open && can_peek(s);
            s.queue_peek(PeekEvent::Edge { inside, can_peek, held: held(s) }, tx);
        });
    let corridor_w = surface_width(s) + CORRIDOR;
    let mut corridor = el()
        .key("peek-corridor")
        .pin(Some(0.0), Some(chrome.row_h), None, Some(0.0))
        .w(corridor_w)
        .on_hover_change(|s: &mut App, inside, tx: &mut Tx| {
            tx.live_only();
            s.queue_peek(PeekEvent::Corridor { inside, held: held(s) }, tx);
        });
    if *s.sidebar_open && matches!(*s.gestures.sidebar_drag, Resize::Dragging(_)) {
        let lv = s.kernel.slots.untracked(&SIDEBAR_LIVE);
        lv.corridor_w.snap(corridor_w);
        corridor = corridor.live_width(&lv.corridor_w);
    }
    vec![edge, corridor]
}

/// A menu or a rename holds an open peek.
fn held(s: &App) -> bool {
    s.popup.is_open()
        || s.kernel.slots.get(&crate::session_menu::MENUS).renaming().is_some()
        || crate::tabs::sections::state(s).naming.editing().is_some()
}

/// Nothing holds the pointer elsewhere: no drag, resize or menu.
fn can_peek(s: &App) -> bool {
    !s.popup.is_open()
        && s.gestures.tab_drag.dragging().is_none()
        && !crate::tabs::sections::state(s).drag.is_gesture()
        && matches!(*s.gestures.sidebar_drag, Resize::Idle)
        && s.kernel.slots.get(&crate::session_menu::MENUS).confirming().is_none()
        && !selection::confirming_delete(s)
}

/// Coarse tracked drag phase paired with untracked `SIDEBAR_LIVE.drag: Cell<SplitDragState>`
/// (`packages/ui/src/components/resize-handle-machine.ts`). Fixed-width; no collapse threshold.
#[derive(Clone, Copy, Default, PartialEq)]
pub enum Resize { #[default] Idle, Pressed(f32), Dragging(f32) }

impl Resize {
    const fn from_drag(state: SplitDragState) -> Self {
        match state {
            SplitDragState::Idle => Self::Idle,
            SplitDragState::Pressed { initial_value, .. } => Self::Pressed(initial_value),
            SplitDragState::Dragging { initial_value, .. } => Self::Dragging(initial_value),
        }
    }
}

fn sidebar_direction() -> DragDirection {
    DragDirection::from_reversed(opencode_i18n::direction() == opencode_i18n::Direction::Rtl)
}

fn snap_sidebar_live(s: &App, width: f32, drag_from: Option<f32>) {
    let lv = s.kernel.slots.untracked(&SIDEBAR_LIVE);
    let peek_gap = if s.peek_state().shown() { GAP_ROOM } else { 0.0 };
    lv.aside_w.snap(width + GAP_ROOM);
    lv.inner_w.snap(width + peek_gap);
    lv.corridor_w.snap(width + peek_gap + CORRIDOR);
    let dx = drag_from.map_or(0.0, |from| sidebar_direction().apply(width - from));
    lv.toggle_offset.snap([dx, 0.0]);
    let laid_w = s.kernel.slots.untracked(&crate::panels::SIDE).laid_w.get();
    if laid_w > 0.0 {
        lv.bottom_dock_w.snap((laid_w - width).max(0.0));
    }
}

/// The full 8pt draggable edge, invisible at rest, hovered, and pressed (#64219).
pub(super) fn resize_handle(s: &App, w: f32) -> El {
    // Hold the invisible captured handle at its drag-start `x` while `live_width` drives layout
    // under `Tx::live_only()` so debug `live_only` checks see matching rects; snaps exact on `Up`.
    let anchor_w = match *s.gestures.sidebar_drag {
        Resize::Dragging(from) => from,
        _ => w,
    };
    el().key("sidebar-resize")
        // Below a titlebar row, which moves the window instead.
        .absolute(anchor_w, chrome().row_h)
        .w(8.0)
        .h_full()
        .cursor(Cursor::ResizeColumn)
        .on_drag(|s: &mut App, d: &mut Drag, tx: &mut Tx| {
            let stored_w = *rune::Tracked::untracked(&s.sidebar_w);
            let prev_drag = *rune::Tracked::untracked(&s.gestures.sidebar_drag);
            let prev_state = s.kernel.slots.untracked(&SIDEBAR_LIVE).drag.get();
            // Dragging toward the chat widens it: right, or left in a right-to-left window.
            let cfg = SplitDragConfig::points().direction(sidebar_direction()).epsilon(0.0);
            let event = match d.phase {
                Phase::Down => SplitDragEvent::press(0.0, stored_w, SIDEBAR_MIN, SIDEBAR_MAX),
                Phase::Move => SplitDragEvent::Moved { position: d.dx },
                Phase::Up if d.cancelled() => SplitDragEvent::Cancel,
                Phase::Up => SplitDragEvent::Release,
            };
            let mut next_state = prev_state;
            let effects = split_drag::step(&mut next_state, event, &cfg);
            let next_drag = Resize::from_drag(next_state);
            let drag_changed = next_drag != prev_drag;
            match d.phase {
                Phase::Down => {
                    s.kernel.slots.untracked(&SIDEBAR_LIVE).drag.set(next_state);
                    if !drag_changed {
                        return tx.live_only();
                    }
                    *s.gestures.sidebar_drag = next_drag;
                    tx.instant();
                }
                Phase::Move => {
                    let next_w = effects.live();
                    if !drag_changed && next_w.is_none() {
                        return tx.live_only();
                    }
                    let width = next_w.or_else(|| next_state.current_value()).unwrap_or(stored_w);
                    let drag_from = match next_drag { Resize::Dragging(from) => Some(from), _ => None };
                    let on_session = s.active_session_id().is_some() && !s.settings_open();
                    let side_shown = on_session && s.side_open();
                    let laid_w = s.kernel.slots.untracked(&crate::panels::SIDE).laid_w.get();
                    let prev_side_w = if side_shown { s.side_width(laid_w) } else { 0.0 };
                    s.kernel.slots.untracked(&SIDEBAR_LIVE).drag.set(next_state);
                    snap_sidebar_live(s, width, drag_from);
                    if drag_changed {
                        *s.gestures.sidebar_drag = next_drag;
                        if side_shown {
                            let next_side_w = s.side_width(laid_w);
                            let side = s.kernel.slots.untracked(&crate::panels::SIDE);
                            side.live_size.side_w.snap(next_side_w);
                            side.live_size.side_slot_w.snap(next_side_w + 8.0);
                        }
                        return tx.instant();
                    }
                    let open_shown = *rune::Tracked::untracked(&s.sidebar_open) && s.shows_sidebar();
                    let mut need_commit = !open_shown;
                    if side_shown {
                        let next_side_w = s.side_width(laid_w);
                        let side = s.kernel.slots.untracked(&crate::panels::SIDE);
                        side.live_size.side_w.snap(next_side_w);
                        side.live_size.side_slot_w.snap(next_side_w + 8.0);
                        if prev_side_w.to_bits() != next_side_w.to_bits() {
                            let threshold = prev_side_w < 96.0 || next_side_w < 96.0 || !crate::panels::view::toggle_in_strip(s);
                            let bucket = (crate::plugin_host::ui::panels::needs_drag_bucket_commits(s, crate::panels::SessionPane::Side)
                                || crate::plugin_host::ui::panels::needs_drag_bucket_commits(s, crate::panels::SessionPane::Split))
                                && crate::panels::width::drag_bucket_crossed(&side.body_drag_w, next_side_w);
                            need_commit |= threshold || bucket;
                        }
                    }
                    if !need_commit && !side_shown && crate::plugin_host::ui::panels::has_side_width_dep(s) {
                        let plugins = rune::Tracked::untracked(&s.plugins);
                        let next_side_w = s.side_width(laid_w);
                        need_commit |= crate::panels::width::drag_bucket_crossed(&plugins.drag_side_width, next_side_w);
                    }
                    if !need_commit && on_session && s.bottom_open() && s.bottom_has_candidate() {
                        let compact_bottom = crate::panels::width::active_compact_in_pane(
                            s,
                            crate::panels::SessionPane::Bottom,
                        )
                        .is_some();
                        let side = s.kernel.slots.untracked(&crate::panels::SIDE);
                        let pane_w = laid_w - width - 16.0;
                        need_commit |= compact_bottom
                            || (crate::plugin_host::ui::panels::needs_drag_bucket_commits(
                                s,
                                crate::panels::SessionPane::Bottom,
                            ) && crate::panels::width::drag_bucket_crossed(&side.bottom_drag_w, pane_w));
                    }
                    if need_commit { tx.instant(); } else { tx.live_only(); }
                }
                Phase::Up => {
                    s.kernel.slots.untracked(&SIDEBAR_LIVE).drag.set(next_state);
                    let final_w = match effects.effect {
                        Some(SplitDragEffect::Cancel { restore, .. }) if prev_state.is_dragging() => restore,
                        Some(SplitDragEffect::Commit { value, .. }) if prev_state.is_dragging() => value,
                        _ => stored_w,
                    };
                    let w_changed = final_w.to_bits() != stored_w.to_bits();
                    if !drag_changed && !w_changed {
                        return tx.live_only();
                    }
                    if drag_changed {
                        *s.gestures.sidebar_drag = next_drag;
                    }
                    if w_changed {
                        *s.sidebar_w = final_w;
                    }
                    snap_sidebar_live(s, final_w, None);
                    if s.active_session_id().is_some() && !s.settings_open() && s.side_open() {
                        let laid_w = s.kernel.slots.untracked(&crate::panels::SIDE).laid_w.get();
                        let next_side_w = s.side_width(laid_w);
                        let side = s.kernel.slots.untracked(&crate::panels::SIDE);
                        side.live_size.side_w.snap(next_side_w);
                        side.live_size.side_slot_w.snap(next_side_w + 8.0);
                    }
                    tx.instant();
                }
            }
        })
}

/// The sidebar toggle (`packages/app/src/shell/sidebar-toggle.tsx:121-139` `SidebarToggle`):
/// stationary titlebar toggles (`handoff == false`, `titlebar.tsx:810`, `sidebar-toggle.tsx:130-138`)
/// swap glyphs immediately with a `bg_deep` unread ring so `titlebar` stays static across
/// `SIDEBAR_SPRING` frames; the travelling toggle (`handoff == true`, `sidebar-toggle.tsx:121-128`)
/// crossfades the icons and keeps its `bg_base` unread ring inside the fading outline layer.
pub(super) fn toggle_button(s: &App, p: &Pal, open: bool, handoff: bool) -> El {
    let current = s.current_tab();
    let unread = !open && s.tabs.iter().any(|t| s.tab_visible(t) && Some(t.uid()) != current && matches!(s.tab_status_of(t), Some(TabStatus::Unread | TabStatus::Failed)));
    let ring = 7.0 + 3.0;
    let badge = |x, y, fill| el().key("unread").absolute(x, y).size(ring, ring).radius(ring / 2.0).fill(fill).center().child(el().size(7.0, 7.0).radius(3.5).fill(p.bg_accent));
    let b = el()
        .key("sidebar-toggle")
        .role("button")
        .label(if unread { t!("command.sidebar.toggle.unread") } else { t!("command.sidebar.toggle") })
        .help(t!("command.sidebar.toggle")).help_keys(crate::keymap::Bind::Sidebar.keycaps())
        .size(28.0, 28.0)
        .radius(6.0)
        .focus_inset(p)
        .center()
        .hover(p.hover)
        .press(p.pressed)
        .hover_motion(INSTANT, INSTANT)
        .on_press(|s: &mut App, tx: &mut Tx| {
            s.toggle_sidebar(tx);
        });
    if handoff {
        let outline = el()
            .key("outline")
            .absolute(6.0, 6.0)
            .size(16.0, 16.0)
            .opacity(if open { 0.0 } else { 1.0 })
            .opacity_motion(SIDEBAR_SPRING)
            .child(icon(&ic::LAYOUT_LEFT, 16.0).color(p.icon_muted).mirror_in_rtl())
            .children(unread.then(|| badge(16.0 - ring / 2.0 - 1.0, -ring / 2.0 + 1.0, p.bg_base)));
        b.child(icon(&ic::LAYOUT_LEFT_FULL, 16.0).color(p.icon_muted).mirror_in_rtl().absolute(6.0, 6.0).opacity(if open { 1.0 } else { 0.0 }).opacity_motion(SIDEBAR_SPRING))
            .child(outline)
    } else {
        b.child(icon(if open { &ic::LAYOUT_LEFT_FULL } else { &ic::LAYOUT_LEFT }, 16.0).color(p.icon_muted).mirror_in_rtl().absolute(6.0, 6.0))
            .children(unread.then(|| badge(6.0 + 16.0 - ring / 2.0 - 1.0, 6.0 - ring / 2.0 + 1.0, p.bg_deep).transition(rune::Transition::none())))
    }
}

/// One toggle that reads as the header's and the collapsed one: it rides the sidebar's edge
/// to the collapsed spot past the traffic lights while its glyph turns (`sidebar-toggle.tsx`).
pub(super) fn sidebar_toggle(s: &App, p: &Pal, open: bool, w: f32) -> El {
    let drag = *s.gestures.sidebar_drag;
    let mut toggle = if open && let Resize::Dragging(from) = drag {
        let (x, y) = chrome().toggle_at(open, from);
        let dx = sidebar_direction().apply(w - from);
        let lv = s.kernel.slots.untracked(&SIDEBAR_LIVE);
        lv.toggle_offset.snap([dx, 0.0]);
        toggle_button(s, p, open, true).absolute(x, y).live_offset(&lv.toggle_offset).motion(SIDEBAR_SPRING)
    } else {
        let (x, y) = chrome().toggle_at(open, w);
        toggle_button(s, p, open, true).absolute(x, y).motion(SIDEBAR_SPRING)
    };
    // Above a peek, which is raised over the panel.
    if s.peek_state().shown() { toggle = toggle.raise(); }
    toggle
}

/// Room the session header keeps for the collapsed toggle.
pub(crate) fn collapsed_slot(s: &App) -> El {
    // Only read `sidebar_open` when the header actually reserves space for the toggle
    // (macOS/Linux without a titlebar row). On Windows the toggle sits in the titlebar row, so
    // skipping the tracked read keeps `session-header` and `timeline-fade` cached across toggles.
    let w = if chrome().collapsed_slot() == 0.0 {
        0.0
    } else {
        let open = *s.sidebar_open || !s.shows_sidebar();
        chrome().toggle_space(open)
    };
    el().key("toggle-space").w(w).h(28.0).motion(SIDEBAR_SPRING)
}

/// Desktop's activity spinner, "Soft Radar": a 5×5 dot matrix whose sweep head steps clockwise
/// around each square ring, leaving a fading trail (`spinner-radar.ts`), 14px, icon-muted.
pub(crate) use session_view::style::{activity_ring, activity_ring_sized};
