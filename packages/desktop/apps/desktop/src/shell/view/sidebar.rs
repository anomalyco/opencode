use rune::Shadow;
use rune_kit::headless::split_drag::{
    self, DragDirection, SplitDragConfig, SplitDragEffect, SplitDragEvent, SplitDragState,
};
use rune_kit::shell::TabOrientation;

use super::*;
use crate::layout_state::SidebarPeekState;
use opencode_i18n::t;

mod dock;
pub(crate) mod list_stamp;
mod peek_chrome;
pub(crate) mod pinned_area;
pub(crate) mod pins;
pub(crate) mod project_head;
pub(crate) mod row_motion;
pub(crate) mod rows;
pub(crate) mod section_head;
pub(crate) mod sections;
pub(crate) mod selection;

pub(crate) use dock::{dock_arming, docked_flight, end_poll, toggle_dock};
pub use peek_chrome::{PEEK_DELAY, PEEK_IN, PEEK_OUT, PEEK_SHADOW, PEEK_SHADOW_BLUR};
pub(crate) use peek_chrome::{collapsed_slot, peek, peek_held, track_peek};
pub(super) use peek_chrome::{collapsed_width, sidebar_toggle, toggle_button};

// ---------------------------------------------------------------------------------------------
// Sidebar: Desktop's vertical tabs (`shell.tsx`, `titlebar.tsx`, `tab-strip.tsx`). Top tabs have
// none: the aside narrows to nothing and its tabs fly to the titlebar.

/// Default, minimum and maximum widths (`shell.tsx`'s `tabsWidth` and its ResizeHandle).
pub const SIDEBAR_W: f32 = 240.0;
pub const SIDEBAR_MIN: f32 = 136.0;
pub const SIDEBAR_MAX: f32 = 640.0;
/// The sidebar's start and end padding (`--sidebar-inset-start`, `--sidebar-inset-end`).
pub(crate) const INSET_START: f32 = 11.0;
pub(crate) const INSET_END: f32 = 3.0;
/// The sidebars' shared spring, "smooth" (`panel-motion.ts`).
pub(super) const SIDEBAR_SPRING: Spring = crate::panels::view::SIDE_SPRING;
/// Under Reduce Motion a peek fades in place (`0.15s`).
const PEEK_FADE: Spring = Spring::new(0.15, 0.0);
/// How far a closed panel's contents dim at the end of the flight.
pub(super) const FADE_FLOOR: f32 = 0.5;

/// Sidebar navigation actions (`data-titlebar-tab-action`): 28pt rows, `px-2 gap-2`,
/// faint until hovered or pressed, their keys as keycap chips at the row's end on hover or
/// keyboard focus (`titlebar.tsx` SidebarAction, `recently-closed-tabs-menu.tsx`).
pub(super) fn action_row(p: &Pal, key: &str, glyph: &'static Icon, label: &str, keys: Vec<String>, pressed: bool) -> El {
    let ink = if pressed { p.text } else { p.faint };
    // `text-[13px] leading-[var(--line-height-compact)]` (no negative tracking), fading out where it doesn't fit.
    let font = TextStyle::new(13.0, 440.0).lh(16.0);
    let name = || section_head::fade(text(label).font(font).color(ink).group_color(p.text), font);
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
    let sw = opencode_ui::style::settled_software();
    // The aside reaches into the gap before the panel, taking it back with its end margin so the
    // panel keeps its place: scroll thumbs can run past the sidebar's end inside the aside's clip.
    // Snap springs and live resize to whole device pixels so docked tabs stay on `PaintKeep::shift`.
    let aside_spring = if sw { Spring::NONE } else if switching { GLIDE } else { SIDEBAR_SPRING };
    let aside = el().key("sidebar").role("navigation").label_static(t!("rune.a11y.sidebar")).h_full().mr(-GAP_ROOM).motion(aside_spring).motion_snaps();
    let lv = s.kernel.slots.untracked(&SIDEBAR_LIVE);
    if !s.shows_sidebar() {
        lv.dock.cancel();
        return aside.w(GAP_ROOM).clip_soft(0.0).a11y_hidden();
    }
    let dragging = matches!(*s.gestures.sidebar_drag, Resize::Dragging(_));
    let (w, open, peek) = (effective_w(s), *s.sidebar_open, s.peek_state());
    let peek_shown = peek.shown();
    let reduced = *s.appearance_state.reduced_motion || sw;
    // Past the window's start: closed, or a peek sliding away. Under Reduce Motion a peek fades
    // where it is instead.
    let away = !open && !peek.open();
    let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
    let surface = w + if peek_shown { GAP_ROOM } else { 0.0 };
    // Keep the dock's trailing edge on the split, including mid-reversal. A peek instead
    // pins to the window's start and stays there as the dock opens underneath it.
    let start = peek_shown.then_some(if away && !reduced { -surface } else { 0.0 });
    let slide = if sw {
        Spring::NONE
    } else {
        match peek {
            SidebarPeekState::Leaving { .. } => Spring::new(PEEK_OUT, 0.0),
            _ if peek_shown => Spring::new(PEEK_IN, 0.0),
            _ => SIDEBAR_SPRING,
        }
    };
    // Docked collapse/expand dims the sidebar into `p.bg_deep` with a leaf scrim instead of
    // animating `sidebar-inner`'s subtree opacity: fractional subtree opacity under `aside`'s
    // shrinking/growing clip isolates the sidebar into an offscreen `Rgba16Float` layer whose
    // target reallocates across 64 px buckets mid-flight. Blending `p.bg_deep` over a
    // `p.bg_deep`-backed surface produces the same pixels in the main pass with zero extra passes.
    // A peek is solid from its first frame (fading in place over the panel only under Reduce Motion).
    let (inner_opacity, inner_fade): (f32, rune::Anim) = match () {
        _ if peek_shown && reduced => (if away { 0.0 } else { 1.0 }, if sw { INSTANT } else { PEEK_FADE.into() }),
        _ if !peek_shown && reduced && !open => (0.0, if sw { INSTANT } else { SIDEBAR_SPRING.into() }),
        _ => (1.0, INSTANT),
    };
    let (dim_opacity, dim_fade): (f32, rune::Anim) = if peek_shown || reduced {
        (0.0, INSTANT)
    } else {
        (if open { 0.0 } else { 1.0 - FADE_FLOOR }, rune::Anim::new(rune::Curve::tween(0.22, rune::Easing::EASE_OUT)))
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
        .pin(start, Some(row_h), (!peek_shown).then_some(GAP_ROOM), Some(0.0))
        .fill(p.bg_deep)
        .frame_motion(slide)
        .motion_snaps()
        .opacity(inner_opacity)
        .opacity_motion(inner_fade)
        .child(body)
        .child(dim);
    // Lifted off the panel along its end edge while peeking; omit the shadows while docked
    // (`lift == 0.0`) so `VisualRare::shadows` stays unallocated across docked toggles while
    // Rune's staying/retreating shadow tracks fade them in on peek and out on leave/dock.
    let lift = if peek.open() { PEEK_SHADOW } else { 0.0 };
    if lift > 0.0 {
        let tint = |c: Color| c.alpha((c.a * lift).min(1.0));
        let blur = PEEK_SHADOW_BLUR;
        inner = inner
            // The shadow falls over the chat, on the side away from the window's edge.
            .box_shadow(Shadow { x: if rtl { -blur / 3.0 } else { blur / 3.0 }, blur, color: tint(p.shadow), ..Shadow::default() })
            .box_shadow(Shadow { x: if rtl { -1.0 } else { 1.0 }, blur: 4.0, color: tint(p.shadow), ..Shadow::default() })
            .box_shadow(Shadow { color: tint(p.floating[2].color), ..p.floating[2] });
    }
    // Out of sight it's out of reach: no Tab stops past the window's edge and nothing in
    // `A11yTree` (matching Desktop's `guardClosingFocus`). On a docked close (`away && !peek_shown`),
    // apply `.inert().a11y_hidden()` together on Frame 0 so `sidebar-inner` prunes at a single root
    // node instead of flipping `inert` across every descendant node. A leaving peek
    // (`away && peek_shown`) is still visibly sliding out over the panel, so keep pointer shielding
    // intact and apply only `.a11y_hidden()` rather than `.inert()`.
    // `contents_region` stays mounted inside `sidebar-inner` while closed so Rune preserves
    // sidebar scrollers' `ScrollState` across close/reopen, `SIDEBAR_SPRING` close slides never
    // clip, and hover-peek slides out the single cached layer without remounting rows.
    if away {
        inner = if !peek_shown {
            inner.inert().a11y_hidden()
        } else {
            inner.a11y_hidden()
        };
    }
    let mut aside = dock::width(s, aside, w, open);
    // Wait for closing dock flights and leaving peeks to settle before hiding the landmark.
    if away && !peek_shown && !docked_flight(s) {
        aside = aside.a11y_hidden();
    }
    if open && dragging {
        lv.inner_w.snap(surface);
        inner = inner.live_width(&lv.inner_w);
    }
    let inner = crate::plugin_host::services::shaders::apply(s, opencode_plugin_spec::ShaderTarget::Sidebar, inner);
    if peek_shown {
        // Over the panel, which comes after it; the aside's clip would hide it.
        aside.child(inner.raise())
    } else {
        aside.clip_soft(0.0).child(inner)
    }
}

/// How far the aside reaches past the sidebar into the gap before the panel (`--shell-inline-inset`).
pub(crate) const GAP_ROOM: f32 = 8.0;

/// Per-window layout bindings for the docked spring and 1:1 sidebar resize.
pub(crate) struct SidebarLive {
    dock: dock::Dock,
    /// Untracked drag state machine (`current` updates per pixel without bumping tracked
    /// `sidebar_drag`, which stores only the coarse `Resize` phase and drag-start anchor).
    pub(crate) drag: std::cell::Cell<SplitDragState>,
    /// `sidebar` aside width (`w + GAP_ROOM`).
    pub(crate) aside_w: rune::Live<f32>,
    /// `sidebar-inner` surface width (`w + peek_gap`).
    pub(crate) inner_w: rune::Live<f32>,
    /// Space the header reserves for the toggle at the collapsed end of the flight.
    space_w: rune::Live<f32>,
    /// Physical displacement from the collapsed position, or from the drag anchor.
    pub(crate) toggle_offset: rune::Live<[f32; 2]>,
    /// Right-pinned `bottom-dock-wrap` / `server_cover` width (`laid_w - w`).
    pub(crate) bottom_dock_w: rune::Live<f32>,
}

impl Default for SidebarLive {
    fn default() -> Self {
        Self {
            dock: dock::Dock::default(),
            drag: std::cell::Cell::new(SplitDragState::Idle),
            aside_w: rune::Live::new(SIDEBAR_W + GAP_ROOM),
            inner_w: rune::Live::new(SIDEBAR_W),
            space_w: rune::Live::new(0.0),
            toggle_offset: rune::Live::new([0.0, 0.0]),
            bottom_dock_w: rune::Live::new(0.0),
        }
    }
}

/// Kernel slot owning this window's live sidebar resize handles (keeps `App` field count flat).
pub(crate) static SIDEBAR_LIVE: opencode_kernel::Slot<SidebarLive> = opencode_kernel::Slot::new();

/// Effective sidebar width without subscribing to `s.sidebar_w`.
fn effective_w_untracked(s: &App) -> f32 {
    let base = *rune::Tracked::untracked(&s.sidebar_w);
    if matches!(rune::Tracked::untracked(&s.gestures.sidebar_drag), Resize::Dragging(_))
        && let Some(w) = s.kernel.slots.untracked(&SIDEBAR_LIVE).drag.get().current_value()
    {
        return w;
    }
    base
}

/// Effective sidebar width: active interior-mutable drag width while dragging, else `*s.sidebar_w`.
pub(crate) fn effective_w(s: &App) -> f32 {
    let _ = *s.sidebar_w;
    effective_w_untracked(s)
}

/// Narrow untracked `SessionInfo` stamp for the active sidebar surface: Tabs hashes
/// `sessions_lineage_version` plus open tabs and pins, and the Sidebar's list hashes a
/// cached `(sessions_lineage_version, visible_row_digest)` with relative-age-bucketed `updated`
/// timestamps so same-order streaming ticks on an already-top session never rebuild the sidebar.
fn sidebar_sessions_stamp(s: &App) -> (u8, u64, u64) {
    if !s.shows_sidebar() {
        return (0, 0, 0);
    }
    use crate::tabs::actions::NavSurface;
    match s.nav_surface() {
        NavSurface::Narrow => (1, super::tab_strip::open_tabs_sessions_stamp(s, false), 0),
        NavSurface::Tabs => (2, super::tab_strip::open_tabs_sessions_stamp(s, true), 0),
        NavSurface::Sessions => list_stamp::stamp(s),
    }
}

/// Untracked inputs shared by every sidebar cache boundary. Nested regions propagate
/// Tracked/Cx reads, not input hashes: the outer region must see gutter changes too.
pub(super) fn region_inputs(s: &App, p: &Pal) -> impl std::hash::Hash {
    let hover_none = opencode_ui::style::hover_none();
    let touch_buckets = (hover_none
        && s.shows_sidebar()
        && s.nav_surface() == crate::tabs::actions::NavSurface::Tabs)
        .then(|| {
            sections::touch_action_buckets(
                effective_w_untracked(s),
                opencode_ui::scroller::gutter(crate::tabs::sections::SCROLL_KEY),
                rune::Tracked::untracked(&s.settings).new_navigation.row_actions.len(),
            )
        });
    (
        (
            p.theme,
            p.generation,
            p.dark,
            opencode_ui::style::settled_software(),
            hover_none,
            touch_buckets,
        ),
        chrome(),
        opencode_i18n::locale().id(),
        crate::plugin_host::sidebar_surfaces_version(s, chrome().layout != crate::layout_state::TabLayout::Horizontal),
        crate::plugin_host::ui::tooltip::slot_version_any(s, &["slot:sidebar.header:", "slot:sidebar.section:", "slot:sidebar.footer:", "titlebar:"]),
        crate::keymap::overrides::version(),
        (sidebar_sessions_stamp(s), if s.shows_sidebar() { list_stamp::working_jobs_sidebar_digest(s) } else { 0 }),
        s.browser_heard_stamp(),
        if s.shows_sidebar() { crate::shell::navigation::drafts::drafts_restore_stamp(s) } else { 0 },
        (
            crate::servers::runtime::servers_semantic_digest(),
            crate::servers::runtime::snaps_digest(s),
            crate::servers::health::version(),
            crate::servers::runtime::sidecar_stamp(),
            crate::plugin_host::server_sources::version(),
            crate::projects::home::store_version(),
            opencode_kit::model::project_sandboxes_version(),
        ),
        // Action-row active states read untracked so `sidebar-contents` avoids a direct `&*s.route`
        // subscription across Session A -> Session B switches while still updating on Automations.
        (
            matches!(rune::Tracked::untracked(&s.route), Route::Automations),
            matches!(rune::Tracked::untracked(&s.route), Route::Home) && *rune::Tracked::untracked(&s.gestures.home_open),
        ),
        // Native gutters are measured after layout, outside Tracked state. A list must
        // rebuild once when its scrollbar appears/disappears, even if its rows are unchanged.
        [crate::shell::navigation::list::SCROLL_KEY, crate::tabs::sections::SCROLL_KEY, "plugin-sidebar-footer-scroll"]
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
/// share it, navigation actions, then the tabs (or the inbox).
fn contents(s: &App, p: &Pal, top: f32, peek_shown: bool, inputs: impl std::hash::Hash) -> El {
    let chrome = chrome();
    let show_actions = s.nav_surface() != crate::tabs::actions::NavSurface::Sessions;
    let actions_el = show_actions.then(|| {
        let settings_open = s.settings_open();
        let route = rune::Tracked::untracked(&s.route);
        let automations_open = *route == Route::Automations && !settings_open;
        let home = *route == Route::Home && *rune::Tracked::untracked(&s.gestures.home_open) && !settings_open;
        let actions_inputs = (
            (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
            opencode_i18n::locale().id(),
            session_view::scroller::device_scale().to_bits(),
            crate::keymap::overrides::version(),
            (home, automations_open, settings_open),
            s.search_label(),
        );
        rune::region_with("sidebar-actions", actions_inputs, || {
            col()
                .key("sidebar-actions")
                .w_full()
                .gap(3.0)
                .children(actions(p, home, automations_open, s.search_label()))
        })
    });
    let header_slots = crate::plugin_host::sidebar_header_slots(s, p);
    let has_native_header = chrome.sidebar_header();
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
        .children(has_native_header.then(|| native_header(s, p, chrome.lights_end, header_slots_iter.take().unwrap_or_default())))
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
        .children(show_actions.then(|| plugin_sections(s, p)).flatten())
        .children(show_actions.then(|| el().key("tabs-gap").w_full().h(section_head::NAV_GAP)))
        // The history header reads sidebar_w to decide which buttons fit. Its resize must
        // not rebuild the session list, whose rows only need the new layout constraints.
        .child(rune::region_with("sidebar-list", inputs, || {
            // A region owns its root key. Keep each surface's key below it so switches
            // crossfade and different scrollers never share a node or scroll offset.
            col().key("sidebar-list").w_full().grow(1.0).shrink().min_h(0.0).child(list(s, p))
        }))
        .children(selection::bar(s, p))
        .children({
            let footers = crate::plugin_host::sidebar_footer_slots(s, p);
            (!footers.is_empty()).then(|| {
                let inner = col().key("content").w_full().gap(8.0).children(footers);
                let scroll = session_view::scroller::scroller("plugin-sidebar-footer-scroll")
                    .build::<App>(p, col().w_full().shrink().min_h(0.0).overscroll_behavior(rune::OverscrollBehavior::None), inner);
                col().key("plugin-sidebar-footer").w_full().mt(10.0).max_h(240.0).shrink().min_h(0.0).child(scroll)
            })
        })
        .children(crate::plugin_host::sidebar_items(s, p))
}

/// Plugin `sidebar.section` slots, placed below the navigation actions and above `NAV_GAP` in
/// both Manual (`contents`) and Recent (`navigation::list::view`) sidebar layouts.
pub(crate) fn plugin_sections(s: &App, p: &Pal) -> Option<El> {
    let sections = crate::plugin_host::sidebar_section_slots(s, p);
    (!sections.is_empty()).then(|| col().key("plugin-sidebar-sections").w_full().mt(10.0).gap(8.0).children(sections))
}

/// Native sidebar header row (macOS/Linux side tabs), isolated in its own `"sidebar-header"`
/// region when no dynamic plugin header slots are mounted so tab switches reuse it whole.
fn native_header(
    #[cfg_attr(target_arch = "wasm32", allow(unused_variables))] s: &App,
    p: &Pal,
    lights_end: f32,
    header_slots: Vec<El>,
) -> El {
    let build_row = |slots: Option<Vec<El>>| {
        let bar = row().w_full().h(48.0).mb(2.0).gap(8.0).center_y().window_drag_thresholded()
            .child(el().key("lights").w((lights_end - INSET_START).max(0.0)).h(28.0));
        #[cfg(not(target_arch = "wasm32"))]
        let bar = bar.children(cfg!(target_os = "linux").then(|| crate::app_menu::button(s, p).ml(-2.0)));
        bar.child(spacer())
            .children(slots.map(|items| row().key("plugin-sidebar-header").gap(4.0).center_y().no_window_drag().children(items)))
            .child(el().key("toggle-slot").size(28.0, 28.0))
    };
    if !header_slots.is_empty() {
        return build_row(Some(header_slots)).key("sidebar-header");
    }
    let inputs = (
        (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
        opencode_i18n::locale().id(), lights_end.to_bits(), session_view::scroller::device_scale().to_bits(),
    );
    rune::region_with("sidebar-header", inputs, || build_row(None))
}

fn actions(p: &Pal, home: bool, automations_open: bool, search_label: &'static str) -> Vec<El> {
    let new = action_row(p, "new", &ic::EDIT, t!("command.session.new"), crate::keymap::Bind::TabNew.keycaps(), false)
        .matched(super::titlebar::NAV_NEW).matched_crop().motion(GLIDE)
        .preserve_focus_on_press(true)
        .on_press(|s: &mut App, tx: &mut Tx| s.new_session(tx))
        .on_secondary_press(|s: &mut App, press, tx| crate::recently_closed::open(s, press, tx));
    let home = action_row(p, "home", &pinned_area::SESSIONS_STACK, t!("home.title"), crate::keymap::Bind::Home.keycaps(), home)
        .matched(super::titlebar::NAV_HOME).matched_crop().motion(GLIDE)
        .on_press(|s: &mut App, tx: &mut Tx| {
            s.toggle_home(tx);
        });
    let search = action_row(p, "search", &ic::MAGNIFYING_GLASS, search_label, crate::keymap::Bind::SessionSearch.keycaps(), false)
        .matched(super::titlebar::NAV_SEARCH).matched_crop().motion(GLIDE)
        .on_press(|s: &mut App, tx: &mut Tx| {
            s.close_settings();
            s.open_session_search(tx)
        });
    // No active count on the Automations sidebar item (`packages/app/src/shell/titlebar/titlebar.tsx:535`, `opencode#67187`).
    let automations = action_row(p, "vertical-tabs-automations", &crate::automations::CLOCK, t!("automations.title"), vec![], automations_open)
        .matched(super::titlebar::NAV_AUTOMATIONS).matched_crop().motion(GLIDE)
        .on_press(|s: &mut App, tx: &mut Tx| crate::automations::toggle(s, tx));
    vec![new, home, search, automations]
}

/// The sidebar's list: shares `App::nav_surface` with `App::nav_order` so rendered order and
/// keyboard navigation never drift apart.
fn list(s: &App, p: &Pal) -> El {
    use crate::tabs::actions::NavSurface;
    match s.nav_surface() {
        NavSurface::Sessions => crate::shell::navigation::list::view(s, p),
        NavSurface::Tabs => crate::shell::navigation::tabs::vertical(s, p),
        NavSurface::Narrow => tab_strip(s, p, "tabs", TabOrientation::Vertical, None, None),
    }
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

pub(super) fn sidebar_direction() -> DragDirection {
    DragDirection::from_reversed(opencode_i18n::direction() == opencode_i18n::Direction::Rtl)
}

fn snap_sidebar_live(s: &App, width: f32, drag_from: Option<f32>) {
    let lv = s.kernel.slots.untracked(&SIDEBAR_LIVE);
    let peek_gap = if s.peek_state().shown() { GAP_ROOM } else { 0.0 };
    lv.aside_w.snap(width + GAP_ROOM);
    lv.inner_w.snap(width + peek_gap);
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
                    if !drag_changed { return tx.live_only(); }
                    *s.gestures.sidebar_drag = next_drag;
                }
                Phase::Move => {
                    let next_w = effects.live();
                    if !drag_changed && next_w.is_none() {
                        return tx.live_only();
                    }
                    let prev_w = prev_state.current_value().unwrap_or(stored_w);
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
                            side.live_size.side_slot_w.snap(crate::panels::width::side_slot_width(next_side_w));
                        }
                        return tx.instant();
                    }
                    let open_shown = *rune::Tracked::untracked(&s.sidebar_open) && s.shows_sidebar();
                    let mut need_commit = !open_shown;
                    if side_shown {
                        let next_side_w = s.side_width(laid_w);
                        let side = s.kernel.slots.untracked(&crate::panels::SIDE);
                        side.live_size.side_w.snap(next_side_w);
                        side.live_size.side_slot_w.snap(crate::panels::width::side_slot_width(next_side_w));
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
                    if !need_commit
                        && open_shown
                        && opencode_ui::style::hover_none()
                        && s.nav_surface() == crate::tabs::actions::NavSurface::Tabs
                    {
                        let max_actions =
                            rune::Tracked::untracked(&s.settings).new_navigation.row_actions.len();
                        if max_actions > 0 {
                            let gutter_w =
                                opencode_ui::scroller::gutter(crate::tabs::sections::SCROLL_KEY);
                            need_commit |= sections::touch_action_buckets(prev_w, gutter_w, max_actions)
                                != sections::touch_action_buckets(width, gutter_w, max_actions);
                        }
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
                    // A press and release without a drag never took ownership of
                    // the live widths. Leave an in-progress dock spring alone.
                    if !prev_state.is_dragging() { return; }
                    if w_changed {
                        *s.sidebar_w = final_w;
                    }
                    snap_sidebar_live(s, final_w, None);
                    if s.active_session_id().is_some() && !s.settings_open() && s.side_open() {
                        let laid_w = s.kernel.slots.untracked(&crate::panels::SIDE).laid_w.get();
                        let next_side_w = s.side_width(laid_w);
                        let side = s.kernel.slots.untracked(&crate::panels::SIDE);
                        side.live_size.side_w.snap(next_side_w);
                        side.live_size.side_slot_w.snap(crate::panels::width::side_slot_width(next_side_w));
                    }
                    tx.instant();
                }
            }
        })
}



/// Desktop's activity spinner, "Soft Radar": a 5×5 dot matrix whose sweep head steps clockwise
/// around each square ring, leaving a fading trail (`spinner-radar.ts`), 14px, icon-muted.
pub(crate) use session_view::style::{activity_ring, activity_ring_sized};
