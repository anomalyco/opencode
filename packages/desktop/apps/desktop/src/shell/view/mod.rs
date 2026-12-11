//! Views: the shell (sidebar + panel), the home page and the session page. Values follow
//! OpenCode Desktop's v2 styles (`packages/app`, `packages/session-ui`, `packages/ui` tokens).

use crate::pickers::PickerHost as _;

use rune::{
    Color, Cursor, Cx, Drag, El, Icon, Key, Phase,
    Align, Side, Spring, TextStyle, Tx, col, el, icon, row, spacer, text,
};

use rune_theme_opencode::icons as ic;
use opencode_ui::focus::FocusExt;
use opencode_ui::tab::TabExt;
use opencode_kit::model::{self, SessionInfo, Transcript};
use crate::palette::{Elevate as _, Pal, pal};
use crate::{App, Route, TabStatus};
use crate::pickers::Kind;

mod chrome;
mod composer;
mod draft;
pub(crate) mod draft_location;
mod header;
mod header_fit;
pub(crate) mod home;
pub(crate) mod location;
pub(crate) mod location_card;
pub(crate) mod move_recovery;
pub(crate) mod inbox;
mod narrow;
mod narrow_story;
mod palette_sync;
mod peek_story;
mod rhythm_stories;
mod session;
mod settings_window;
pub(crate) mod server_unavailable;
pub(crate) mod sidebar;
pub(crate) mod splash;
pub(crate) mod tab_strip;
pub(crate) mod tab_preview;
mod titlebar;
mod window_slots;

pub(crate) use chrome::*;
pub(crate) use palette_sync::{WindowPalette, sync_window_palette};
pub(crate) use settings_window::window_title as settings_window_title;
pub(crate) use tab_strip::tab_strip;
pub(super) use window_slots::resolve_window_slots;
pub use composer::*;
pub(crate) use draft::*;
pub(crate) use header::*;
pub(crate) use home::{home, home_modifiers};
#[cfg(feature = "stories")]
pub(crate) use home::session_row;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use home::list::Hold as HomeHold;
pub(crate) use home::list::is_automation;
pub(crate) use session::*;
pub use sidebar::*;

pub(crate) use session_view::composer::PROMPT;
pub(crate) use session_view::style::{CODE, DOCK_SIDE, H2, INSTANT, UI, UI_MED, UI_SMALL};

/// What a layout switch flies its tabs and controls on (`layouts-design.md`'s GLIDE).
pub(crate) const GLIDE: Spring = rune::tok::motion::GLIDE;

/// Clamps OS accessibility text scaling (Windows `TextScaleFactor` 1.0..=2.25, GNOME
/// `text-scaling-factor`) to a safe range where `1.0` is an exact no-op.
const SYSTEM_TEXT_SCALE_MIN: f32 = 0.5;
const SYSTEM_TEXT_SCALE_MAX: f32 = 3.0;
/// Bounds on composited `user_zoom * system_text_scale` so combined UI zoom and OS accessibility
/// scaling stay usable across chrome and surfaces.
const EFFECTIVE_ZOOM_MIN: f32 = 0.25;
const EFFECTIVE_ZOOM_MAX: f32 = 4.0;

thread_local! {
    /// Most recently observed sanitized OS accessibility text scale (`Cx::system_text_scale`),
    /// defaulting to `1.0` so unscaled environments and pre-view calls remain exact no-ops.
    static SYSTEM_TEXT_SCALE: std::cell::Cell<f32> = const { std::cell::Cell::new(1.0) };
}

/// Sanitizes and clamps the OS accessibility text scale (`Cx::system_text_scale`).
/// Non-finite, zero, or negative values fall back to `1.0`.
pub(crate) fn sanitize_system_text_scale(raw: f32) -> f32 {
    if raw.is_finite() && raw > 0.0 {
        raw.clamp(SYSTEM_TEXT_SCALE_MIN, SYSTEM_TEXT_SCALE_MAX)
    } else {
        1.0
    }
}

/// Composites the user's interface zoom (`App::zoom`) and OS text scale (`Cx::system_text_scale`).
/// When `system_text_scale` is `1.0` (unscaled OS), returns `user_zoom` untouched. Official Desktop
/// (`packages/app/src/settings/model.tsx`) stores `appearance.fontSize` passively without applying
/// it to UI zoom.
pub(crate) fn effective_zoom(user_zoom: f32, system_text_scale: f32) -> f32 {
    let text_scale = sanitize_system_text_scale(system_text_scale);
    if (text_scale - 1.0).abs() < 1e-4 {
        return user_zoom;
    }
    (user_zoom * text_scale).clamp(EFFECTIVE_ZOOM_MIN, EFFECTIVE_ZOOM_MAX)
}

/// Effective UI zoom for `user_zoom` using the latest observed OS text scale.
pub(crate) fn active_zoom(user_zoom: f32) -> f32 {
    effective_zoom(user_zoom, SYSTEM_TEXT_SCALE.with(std::cell::Cell::get))
}

/// The window, at the app's zoom (Desktop's `setZoomFactor`) composited with the OS
/// accessibility text scale (`Cx::system_text_scale`): Rune lays the view out in the window's
/// points over the zoom at its scale times the zoom (`Cx::zoom`), as Chromium folds a page zoom
/// into the device scale, so every size, border, icon and motion is the zoomed one.
pub fn app(s: &App, cx: &mut Cx<App>) -> El {
    s.bump_view_runs();
    s.set_active_renderer(cx.renderer_kind());
    s.set_render_tier(cx.render_tier());
    rune::Tracked::untracked(&s.plugins).shared.images.borrow().sync_frame(s.view_runs());
    let a11y_active = cx.a11y_active();
    if let Some(term) = s.kernel.slots.try_untracked(&crate::terminal::TERMINAL) {
        term.a11y_active.set(a11y_active);
    }
    let text_scale = sanitize_system_text_scale(cx.system_text_scale());
    SYSTEM_TEXT_SCALE.with(|slot| slot.set(text_scale));
    let zoom = effective_zoom(*s.zoom, text_scale);
    cx.zoom(zoom);
    let system_reduced = cx.system_reduced_motion();
    s.appearance_state.motion.note_system(system_reduced);
    let reduced = s.effective_reduced_motion(system_reduced);
    crate::appearance::note_reduced_motion(reduced);
    let p = &sync_window_palette(s, cx);
    session_view::knobs::sync_tables(&s.diag.knobs);
    // Pages draw in the app's scheme and negotiate software OSR when the window settled on CPU/software.
    let browser_host = &rune::Tracked::untracked(&s.workspace_panes.browser).host;
    browser_host.set_color_scheme(s.dark(cx));
    browser_host.set_render_tier(cx.render_tier());
    // Sync pointer state before measuring narrow mode so touch detection reflects this frame.
    let touch = cx.touch_controls();
    session_view::style::set_pointer(cx.hover_none(), touch);
    // Desktop's `(max-width: 767px)`: desktop reads only `"zoom"` width clamped at 768 pt (zero
    // height subscription so short desktop windows never rebuild per pixel). Touch viewports read
    // Rune's pre-keyboard `unoccluded_viewport_size()` (already in zoomed view points) so phones
    // rotated to landscape (`932×430`) stay narrow at full width and `resizes-content` tablet
    // keyboards never flip wide -> narrow mid-typing.
    let was_narrow = s.layout.narrow.is_narrow();
    let measured = if touch {
        let (uw, uh) = cx.unoccluded_viewport_size();
        if uw.is_finite() && uw > 0.0 { s.layout.narrow.measure_viewport(uw, uh, true) } else { was_narrow }
    } else {
        let width = cx.layout_with("zoom", move |r| r[2].min(crate::narrow::machine::BREAKPOINT));
        #[cfg(target_arch = "wasm32")]
        let desktop_narrow = width.map_or(was_narrow, |w| s.layout.narrow.measure_viewport(w, 0.0, false));
        #[cfg(not(target_arch = "wasm32"))]
        let desktop_narrow = width.is_some_and(|w| s.layout.narrow.measure_viewport(w, 0.0, false));
        desktop_narrow
    };
    let narrow = measured && s.fixture_run.stage.is_none();
    if was_narrow != narrow {
        let reading = narrow.then(|| s.active_session_id()).flatten()
            .filter(|id| !s.timeline_fx.ends.due(id) && s.displayed_session(id) == Some(*id) && !s.settings_open())
            .and_then(|id| s.timeline_fx.ends.recall.place(id).map(|(key, y)| (id.to_owned(), key, y)));
        *s.layout.narrow.reading.borrow_mut() = reading;
    }
    // A narrow window keeps top tabs' titlebar row in every layout, its tabs in a drawer.
    let layout = if narrow { crate::layout_state::TabLayout::Horizontal } else { s.tab_layout() };
    // A phone's notch, status bar and home indicator (a browser's safe area; zero natively),
    // plus any overlay soft keyboard inset (both raw logical points before `zoom`).
    let safe = cx.safe_area().map(|inset| inset / zoom);
    session_view::style::set_safe_area(safe);
    opencode_ui::style::set_keyboard_inset(cx.keyboard_inset() / zoom);
    opencode_ui::style::set_keyboard_resizes_viewport(cx.keyboard_resizes_viewport());
    set_chrome(cx.chrome_insets(), zoom, cx.env().scale, layout, narrow, s.settings.mobile_titlebar == crate::settings::TitlebarPosition::Bottom, safe[0] > 0.0);
    session_view::style::set_narrow(narrow);
    // Timeline width sets the session column for everything this frame builds.
    session_view::style::set_content_w(session_view::TimelineHost::content_width(s));
    // The caption buttons line up with the titlebar row at every zoom; on macOS the traffic
    // lights move to the layout's titlebar (or the 42 pt Settings window bar, `opencode#67759`).
    if cfg!(target_os = "macos") {
        cx.set_titlebar(if s.window.is_settings() {
            settings_mac_titlebar()
        } else {
            mac_titlebar(layout, zoom, chrome().bottom)
        });
    } else {
        cx.titlebar_height(titlebar_height(zoom));
    }
    // A system contrast theme draws them in its text colour, as Desktop's `window-text` (opencode#65324).
    cx.caption_color(if p.forced { p.text } else { caption_color(p.bg_deep) });
    // Text and fields left uncoloured take the theme's text, and focusable controls without a
    // ring of their own draw the shared one (`opencode_ui::focus`, base.css `:focus-visible`).
    cx.foreground(p.text);
    cx.focus_ring(opencode_ui::focus::WIDTH, opencode_ui::focus::OFFSET, opencode_ui::focus::color(p));
    // Every button, link and tab is a Tab stop in document order, and dialogs open focused, as
    // in Desktop's DOM.
    cx.web_focus();
    // The debug bar's FOCUS: every control shows its focus ring.
    if rune::Tracked::untracked(&s.plugins).force_focus {
        cx.force_focus_rings();
    }
    // Tooltips are Desktop's compact `Tooltip` (`tooltip.css`, `opencode#66789`), placed and timed
    // as its Kobalte: 4px 6px padding and `--line-height-compact` (16px) line-height.
    let tip = rune_kit::TooltipStyle::from_kit(&crate::palette::kit(p), rune_kit::TooltipAppearance::Compact);
    let tip_font = opencode_ui::tooltip::compact_text_style(tip.text_style());
    let tip_key_font = rune::TextStyle { family: tip_font.family, ..opencode_ui::keycap::LABEL_SM };
    let (tip_px, tip_py) = opencode_ui::tooltip::COMPACT_PADDING;
    cx.help_look(
        tip.padding(tip_px, tip_py)
            .font(tip_font)
            .help_look()
            .keycaps(opencode_ui::keycap::fill(p, opencode_ui::keycap::Tone::Row), p.muted, tip_key_font, true)
            .keycap_shape(15.0, 4.0, 3.5, 2.5, 6.0),
    );
    // A quote's source stays lit in the timeline while its comment is written.
    cx.mark_texts(crate::quote::marks(s));
    crate::icons::prepare(s, cx);
    crate::diagram::prepare(s);
    crate::files::link_tip::prepare(s);
    cx.reduced_motion(reduced);
    let mut inner = match *s.fixture_run.stage {
        Some(st) => {
            cx.time_scale(crate::knobs::time_scale(s));
            crate::stories::page(s, p, st)
        }
        None if s.window.is_settings() => settings_window::shell(s, cx),
        None => shell(s, cx),
    };
    inner = inner
        .children(s.kernel.overlay_dispatcher.render_all(s, cx))
        .children(crate::overlays::target::host_layers())
        .children(splash::view(s, p, cx, safe, reduced));
    // Every `view::app()` window is opaque (transparent aux windows use their own view in
    // `plugin_host/aux_windows/host.rs`), so filling `zoom` (`app_root()`) with opaque `p.bg_deep`
    // aligns `RuntimeCore::clear_color()` with `instances[0]` and lets `cleared_ground_range` skip
    // the full-screen ground quad. Translucent plugin themes (`bg_deep.a < 1.0`) stay on inner
    // ground nodes so they keep blending over black rather than over solid RGB.
    let [top, right, bottom, left] = safe;
    let has_safe = top + right + bottom + left > 0.0;
    let root = el().key("zoom");
    let root = if has_safe { root.pt(top).pr(right).pb(bottom).pl(left) } else { root };
    let root = if p.bg_deep.a >= 1.0 || has_safe { root.fill(p.bg_deep) } else { root };
    // Arabic, Hebrew, Persian, Urdu… mirror the whole window, as Desktop's `dir` on the
    // document root does (`language.tsx:397`); the caption buttons Rune draws stay put.
    let root = root
        .dir(ui_direction())
        .on_key_preview(|s: &mut App, ev, tx| {
            let changed = crate::tabs::navigation::before_key(s, ev, tx) | crate::panels::sync_main_focus(s);
            s.inbox_focus.note_key(ev);
            crate::shell::navigation::note_key_preview(s, ev, tx);
            if !changed { tx.live_only(); }
            false
        })
        .on_any_press(|s: &mut App, _, _, tx| {
            crate::tabs::navigation::cancel(s);
            let changed = crate::panels::sync_main_focus(s) | crate::key_sequence::disarm_leader(s, tx);
            s.inbox_focus.note_pointer();
            *crate::shell::navigation::state(s).deferred_focus.borrow_mut() = crate::shell::navigation::DeferredFocus::Idle;
            s.preview_pointer_pressed(tx);
            if !changed { tx.live_only(); }
        })
        .on_key_up(|s: &mut App, ev, tx| crate::dictation::key_up(s, ev, tx))
        .on_window_focus(|s: &mut App, focused, tx| {
            let was_blurred = s.plugins.window_blurred.replace(!focused);
            if !focused {
                crate::key_sequence::disarm_leader(s, tx);
                crate::tabs::navigation::cancel(s);
                *crate::shell::navigation::state(s).deferred_focus.borrow_mut() = crate::shell::navigation::DeferredFocus::Idle;
                #[cfg(not(target_arch = "wasm32"))]
                s.workspace_panes.browser.host.close_extension_popup_without_engine_focus();
                s.clear_app_link_reviews();
                s.clear_preview(tx);
                s.clear_hover_prefetch(tx);
                crate::view::home::list::clear_home_hover(s, tx);
                crate::tab_hints::window_left(s, tx);
                crate::tabs::sections::window_left(s, tx);
                crate::panels::release_strip_width_holds(s);
            }
            if focused {
                crate::launch::network_available(s, tx);
                if was_blurred {
                    crate::type_to_compose::restore_focus_on_window_return(s, tx);
                    #[cfg(not(target_arch = "wasm32"))]
                    if tx.focused() == Some("browser-surface")
                        && let Some(id) = s.active_browser_tab_id()
                    {
                        crate::surfaces::browser::extensions::restore_popup_owner_focus_if_pane_focused(
                            s,
                            id,
                            tx.focused(),
                        );
                    }
                }
            }
            // The coordinator's `tip` opens on the window's `focus`.
            crate::tips::on_focus(s, focused);
            crate::plugin_host::ui::titlebar_pill::on_window_focus(s, focused, tx);
        })
        // A resize across the breakpoint reaches the drawers in the frame it lands.
        .on_layout_tx(|s: &mut App, rect, tx: &mut Tx| {
            #[cfg(not(target_arch = "wasm32"))]
            let closed_popup = observe_browser_window_size(s, rect[2], rect[3]);
            #[cfg(target_arch = "wasm32")]
            let closed_popup = false;
            let flipped = s.observe_app_link_window_rect(rect, tx);
            if !crate::narrow::settle(s, tx) && !flipped && !closed_popup { tx.live_only(); }
        });
    // Only attach root magnify when pinch-to-zoom is enabled so Ctrl + scroll (e.g. a Ctrl+Opt
    // push-to-talk hotkey) is not routed into pinch_wheel and swallowed before scrolling.
    let root = if s.settings.pinch_zoom {
        root.on_magnify(|s: &mut App, ev, tx| s.pinch(ev, tx))
    } else {
        root
    };
    root
        // A text field's menu shows and flips Settings › General › Spellcheck, as Desktop's
        // context menu does (`spellcheck.ts`).
        .on_spellcheck(s.settings.spellcheck, |s: &mut App, on, _| s.change_settings(|x| x.spellcheck = on))
        // Off macOS it also picks the dictionaries (Spellcheck Languages).
        .on_spellcheck_languages(|s: &mut App, tags, _| s.change_settings(|x| x.spellcheck_languages = tags))
        .w_full()
        .h_full()
        .center()
        // Hovers land and leave at once, like Desktop.
        .hover_motion_within(INSTANT, INSTANT)
        .child(crate::glitch::wrap(s, el().key("zoomed").w_full().h_full().child(inner)))
        // Stays outside `OverlayDispatcher` and `glitch::wrap(zoomed(inner))`: the developer knobs
        // panel must draw above the paused glitch scrubber and outside the zoomed shell subtree.
        .child(crate::knobs::layer(s, p.dark))
}

/// Skips `DerefMut` on `Tracked<BrowserPane>` when the root window size is invalid or unchanged.
/// Keyed by `(Tracked::id, host_ptr)` so concurrent windows on the same thread and replaced panes never collide.
#[cfg(not(target_arch = "wasm32"))]
fn observe_browser_window_size(s: &mut App, w: f32, h: f32) -> bool {
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return false;
    }
    const CAP: usize = 32;
    thread_local! {
        static LAST: std::cell::RefCell<Vec<((u64, usize), (u32, u32))>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let key = {
        let b = rune::Tracked::untracked(&s.workspace_panes.browser);
        (rune::Tracked::id(&s.workspace_panes.browser), std::ptr::from_ref(&b.host) as usize)
    };
    let bits = (w.to_bits(), h.to_bits());
    if LAST.with_borrow(|entries| entries.iter().any(|(k, v)| *k == key && *v == bits)) {
        return false;
    }
    let closed = s.workspace_panes.browser.host.observe_window_size(w, h);
    LAST.with_borrow_mut(|entries| {
        if let Some((_, v)) = entries.iter_mut().find(|(k, _)| *k == key) {
            *v = bits;
        } else {
            if entries.len() >= CAP {
                entries.remove(0);
            }
            entries.push((key, bits));
        }
    });
    closed
}

/// Whether the routed session's conversation timeline is currently drawn in [`shell`] (not
/// occluded by inline Settings at `:381`, a standalone Settings window, a narrow mobile panel tab,
/// or a held tab transition).
pub(crate) fn session_timeline_visible(s: &App) -> bool {
    if s.window.is_settings() || s.settings_open() {
        return false;
    }
    let Route::Session { id, .. } = &*s.route else {
        return false;
    };
    if s.narrow() && s.fixture_run.stage.is_none() && crate::narrow::narrow_view(s) != crate::narrow::machine::CONVERSATION {
        return false;
    }
    !s.loading_session(id) && s.displayed_session(id) == Some(id.as_str())
}

fn shell(s: &App, cx: &mut Cx<App>) -> El {
    let p = &pal(s.dark(cx));
    cx.time_scale(crate::knobs::time_scale(s));
    let w = sidebar::effective_w(s);
    let sidebar_drag = *s.gestures.sidebar_drag;
    let sidebar_dragging = matches!(sidebar_drag, sidebar::Resize::Dragging(_));
    let side_tabs = s.shows_sidebar();
    // A narrow window's panel runs edge to edge, 1 pt clear for its outline (`--shell-inline-inset`).
    let inset = if s.narrow() { 1.0 } else { 8.0 };
    let open = *s.sidebar_open && side_tabs;
    // The side region's width comes from the row's while it's open or sliding shut (it keeps the
    // last as the far end of a close's travel); shut, nothing reads it, so a resize runs no view.
    // Opening reads it fresh, in the frame it opens.
    let bottom_candidate = !s.settings_open() && s.bottom_has_candidate();
    // Measure against `window-main` (fallback `zoom`) so side_region, bottom_dock, side_toggle,
    // and resize_handle automatically subtract any open `window.right` slot width. Keep `narrow`
    // in `app()` on `zoom` so opening `window.right` near the breakpoint never oscillates.
    let measured_w = if s.side_mounted() || bottom_candidate || sidebar_dragging {
        cx.layout_size("window-main")
            .or_else(|| cx.layout_size("zoom"))
            .map_or(0.0, |[w, _]| w)
    } else {
        0.0
    };
    if measured_w > 0.0 {
        s.kernel.slots.get(&crate::panels::SIDE).laid_w.set(measured_w);
    }
    let win_w = if s.side_mounted() { measured_w } else { 0.0 };
    let home_needs_panel = !s.settings_open() && *s.route == Route::Home && !s.project_navigation();
    let need_panel_sz = home_needs_panel
        || (!s.settings_open() && matches!(*s.route, Route::Draft(_) | Route::Automations))
        || s.composer_ext.attach.drop.present();
    let panel_sz = if need_panel_sz {
        cx.layout_size("panel").map_or((0.0, 0.0), |[w, h]| (w, h))
    } else {
        (0.0, 0.0)
    };
    let settings_sz = if s.settings_open() { cx.layout_size("panel").map_or((0.0, 0.0), |[w, h]| (w, h)) } else { (0.0, 0.0) };
    // The bottom pane's reserve and the pane itself read the side region's tabs, which ask every
    // panel's plugin: once per view.
    let side_reg = bottom_candidate.then(|| s.resolve_side_region()).flatten();
    let bottom_reserve = crate::panels::view::bottom_reserve_height(s, side_reg.as_deref());
    let dock = crate::panels::view::bottom_dock(s, side_reg.as_deref(), p, cx);
    // Resolve global plugin edge slots (`window.bottom` and `window.right`) as top-level
    // `RetainedRegion` siblings so isolated telemetry refreshes skip root `view::app()`, and
    // commit `shell::perf` display demand once their builders expand.
    let rtl = ui_direction() == rune::Direction::Rtl;
    let mac_rtl_lights =
        cfg!(target_os = "macos") && rtl && chrome().sidebar_header() && chrome().lights_end > 0.0;
    let win_bottom_caption = chrome().bottom && chrome().caption_w > 0.0 && !rtl;
    let right_top = if mac_rtl_lights { TITLEBAR_H } else if win_bottom_caption { chrome().row_h + 1.0 } else { chrome().top() };
    let (bottom, right) = resolve_window_slots(s, p, cx, true, right_top, chrome().foot(), 0.0);
    // On a phone the shell's surfaces run under the side and bottom insets to the screen's edge
    // and keep their content clear of them, as the window's colour does under the status bar.
    // With a sidebar, a side region, a bottom pane, or a window edge slot out, the shell stays inside them.
    let bleed = cfg!(target_arch = "wasm32") && s.sidebar_shown_w() == 0.0 && win_w == 0.0 && dock.is_none() && !bottom.visible && !right.visible;
    let safe = session_view::style::safe_area();
    let [_, inset_r, inset_b, inset_l] = if bleed { safe } else { [0.0; 4] };
    // Its own ground runs under the insets; its controls stay clear of them. While an on-screen
    // keyboard covers the bottom, collapse home-indicator bleed and lift the shell flush above it.
    let kb = opencode_ui::style::keyboard_inset();
    let bar_inset_b = (inset_b - kb).max(0.0);
    let kb_clear = (kb - (safe[2] - inset_b)).max(0.0);
    let touch_bar = composer::touch::bar(s, p).map(|bar| {
        bar.pl(8.0 + inset_l).pr(8.0 + inset_r).min_h(57.0 + bar_inset_b).h(57.0 + bar_inset_b).pb(bar_inset_b)
    });
    let panel_bleed_bottom = bleed && s.narrow() && touch_bar.is_none() && !bottom.visible && !chrome().bottom && inset_b > 0.0;
    let (panel_inset_x, panel_mb, panel_pb) = if panel_bleed_bottom { (0.0, 0.0, bar_inset_b) } else { (inset, 8.0 + chrome().foot(), 0.0) };
    // A layout switch moves the panel, the sidebar and every tab on GLIDE, with the panel on top:
    // the tabs slide under its edges between the titlebar and the sidebar rather than over the
    // page. The titlebar row comes and goes at once, and below the panel while it does.
    let switching = s.switching_layout();
    // The titlebar rebuilds only when what it shows changed: the `Tracked` state it reads (the
    // tabs, the route, the sessions behind them, menus, the drag), and what isn't tracked, as
    // inputs: the palette, the chrome, the locale, the zoom and whether a tab can be torn out.
    let chrome_now = chrome();
    let band = (chrome_now.row_h > 0.0)
        .then(|| {
            let insets = cx.chrome_insets();
            let top = chrome_now.layout == crate::layout_state::TabLayout::Horizontal;
            let include_pins = top
                && !chrome_now.narrow
                && (s.settings.navigation_prototype() || s.settings.new_navigation_enabled());
            let bar_inputs = (
                (p.theme, p.generation, p.dark),
                chrome_now,
                [insets.leading.to_bits(), insets.trailing.to_bits(), insets.height.to_bits(), insets.top.to_bits()],
                opencode_i18n::locale().id(),
                s.effective_zoom_for(cx.system_text_scale()).to_bits(),
                *s.sidebar_open,
                s.can_tear(),
                crate::tab_hints::shown(s),
                (top || chrome_now.narrow || !*s.sidebar_open)
                    .then(|| tab_strip::open_tabs_sessions_stamp(s, include_pins)),
                crate::plugin_host::titlebar_surfaces_version(s, top),
                crate::plugin_host::ui::tooltip::slot_version_any(s, &["titlebar:"]),
            );
            rune::region_with("titlebar", bar_inputs, || titlebar::titlebar(s, p, cx).unwrap_or_else(el))
        })
        .map(|bar| {
            // Settings › Bottom navigation moves a narrow window's row to its foot (`order-last`).
            let band = el().key("titlebar-band").role("banner").h(chrome().row_h).pl(inset_l).pr(inset_r).transition(rune::Transition::none()).child(bar);
            if chrome().bottom { band.pin(Some(0.0), None, Some(0.0), Some(0.0)) } else { band.pin(Some(0.0), Some(0.0), Some(0.0), None) }
        });
    let (band_below, band) = if switching { (band, None) } else { (None, band) };
    // Desktop's `<main>` has `contain: content` (`shell.tsx`), so Chromium rounds its origin to a
    // device pixel on its own and everything in it against that: at 1.875x, 44 pt is 82.5 px and
    // its content sits on the pixel below where its own position would round. What Desktop puts
    // in `<main>` snaps against it here too.
    let main_x = match sidebar_drag {
        sidebar::Resize::Dragging(from) if open => from,
        _ => s.sidebar_shown_w(),
    };
    let main = [main_x, chrome().main_top()];
    // `session/screen.tsx`'s frame: bg-base, 10 pt corners, `--v2-elevation-raised`. Its edge rides
    // the side region's flight by layout in Desktop too, on whole device pixels. Under a phone's
    // side insets the frame reaches the screen's edge and the page (`panel`) sits inside them.
    let surface = |frame: El| {
        let frame = frame.grow(1.0).shrink().min_w(0.0).min_h(0.0).ml(panel_inset_x).mt(chrome().top()).mr(panel_inset_x).mb(panel_mb)
            .fill(p.bg_base).elevate(p.raised).clip_soft(0.0);
        let frame = if panel_bleed_bottom { frame.corners([10.0, 10.0, 0.0, 0.0]) } else { frame.radius(10.0) };
        if switching { frame.motion(GLIDE).raise() } else { frame.motion(crate::panels::view::SIDE_SPRING).motion_snaps() }
    };
    let page = scope_draft_exit(s, col()
        .key("panel")
        .role("main")
        .on_background_press(|s: &mut App| {
            let side = s.kernel.slots.get_mut(&crate::panels::SIDE);
            side.focus.blur();
            side.menu.close();
        })
        // Files dropped anywhere on the page attach, as in Desktop; a timeline image
        // dragged out of the page attaches only on the composer.
        .on_drop_files(crate::dropzone::drop)
        .accepts_files(|path| !session_view::images::drag::is_own(path))
        .on_drop_hover(crate::dropzone::hover)
        .child(if s.settings_open() { settings_region(s, p, settings_sz) } else { match &*s.route {
            Route::Home => home_region(
                s,
                p,
                [panel_sz.0, panel_sz.1],
                if home_needs_panel {
                    cx.layout_with("window-main", |r| home::quantize_window([r[2], r[3]]))
                        .or_else(|| cx.layout_with("zoom", |r| home::quantize_window([r[2], r[3]])))
                        .unwrap_or([0.0, 0.0])
                } else {
                    [0.0, 0.0]
                },
            ),
            Route::Automations => automations_region(s, p, [panel_sz.0, panel_sz.1]),
            Route::Session { id, .. } => session_page(s, p, id),
            Route::Draft(_) => draft_region(s, p, panel_sz),
        } })
        .child(crate::dropzone::overlay(s, p, panel_sz)));
    let panel = if inset_l + inset_r + inset_b > 0.0 {
        surface(col().key("panel-frame").pl(inset_l).pr(inset_r).pb(panel_pb)).child(page.grow(1.0).w_full().min_h(0.0))
    } else {
        surface(page)
    };
    // Ground comes from `zoom`, leaving `root` transparent at `0..chrome().row_h` so the
    // full-width `titlebar-band` and `drag-inset` pinned on `window-body` stay visible above both
    // `window-main` and `plugin-window-right` (keeping native caption buttons on the true top-right
    // edge without reserving dead space mid-window).
    let root = row().key("window").role("window").w_full().h_full();
    // Catch a single external `.runecap` dropped over sibling chrome or the composer dock (which
    // rejects external files in favor of `page`/`window`), keeping mixed/multiple drops untouched.
    #[cfg(not(target_arch = "wasm32"))]
    let root = root.on_drop_files(crate::dropzone::drop).accepts_drag(crate::diag_viewer::is_single_external_runecap_for);
    let mut root = root
        // The hover peek's zones only listen for the pointer, which reaches them under anything:
        // under the sidebar and the page, a right-click lands on the row under the pointer
        // rather than on them, and its menu opens.
        .children(sidebar::peek(s))
        .child(sidebar_region(s, p))
        // Toggle review comes next, before the page (`screen.tsx`: its `z-30` row ahead of the
        // chat panel), and paints over the page and the panels after it.
        // It is drawn at the window's level over the session header's slot, and Desktop's is inside the
        // header (`message-timeline.tsx:644`), inside the timeline's scroll bar hover target: the
        // pointer on it shows the timeline's thumb, as the pointer on the header does.
        .children(crate::panels::view::side_toggle(s, p).map(|toggle| {
            let toggle = match s.active_session_id() {
                Some(id) if !crate::panels::view::toggle_in_strip(s) => {
                    rune_kit::ScrollBar::scroll_bar_hover(toggle, &format!("scroll-{id}"))
                }
                _ => toggle,
            };
            toggle.paint_order(1).paint_contained(main)
        }))
        // `paint_contained` establishes its children's pixel grid. The painted frame is
        // itself inside <main> (shell.tsx:304), not the element establishing containment.
        // Keep its ring, shadow and clip on the same grid as the content they surround.
        .child({
            let mut bottom_spacer = el().key("main-bottom-spacer").w_full().h(bottom_reserve);
            if bottom_reserve > 0.0 && s.kernel.slots.get(&crate::panels::SIDE).bottom_resize.dragging() {
                let side = s.kernel.slots.untracked(&crate::panels::SIDE);
                side.live_size.bottom_reserve_h.snap(bottom_reserve);
                bottom_spacer = bottom_spacer.live_height(&side.live_size.bottom_reserve_h);
            }
            col().key("main-content").grow(1.0).min_w(0.0).h_full().paint_contained(main).child(panel).child(bottom_spacer)
        })
        .child(crate::panels::view::side_region(s, p, win_w, bottom_reserve, main, cx));
    let live_main_w = open && sidebar_dragging && measured_w > 0.0;
    if let Some(dock) = dock {
        // Keep pin/motion/paint_contained on a thin wrapper so `bottom-dock`'s `region_with`
        // placeholder stays unmodified for Rune's `same_root_el` flattened-node reuse.
        let wrap = col().key("bottom-dock-wrap").motion(crate::panels::view::SIDE_SPRING).paint_contained(main).child(dock);
        root = root.child(pin_to_main(s, wrap, live_main_w, measured_w, w, None, 0.0));
    }
    // A plugin's cover over a tab whose server isn't ready (`PluginServerCover`): the whole main
    // area from under the titlebar row (`<main>`, not the panels' inset in it), the page and its
    // panels mounted under it.
    if let Some(cover) = (!s.settings_open()).then(|| crate::plugin_host::server_cover(s, p)).flatten() {
        let cover = pin_to_main(s, cover, live_main_w, measured_w, w, Some(chrome().main_top()), chrome().foot());
        root = root.child(cover.paint_contained(main));
    }
    if open {
        root = root.child(resize_handle(s, w));
    }
    if let Some(handle) = crate::panels::view::resize_handle(s, p, win_w) {
        root = root.child(handle);
    }
    // Without a titlebar row, the toggle rides the sidebar header's line (`sidebar-toggle.tsx`).
    if side_tabs && chrome().sidebar_header() {
        root = root.child(sidebar_toggle(s, p, *s.sidebar_open, w));
    }
    let foot_clear = if touch_bar.is_none() && !panel_bleed_bottom { inset_b.max(kb_clear) } else { kb_clear };
    // Full-width row hosting `window-main` + optional `window.right` below the pinned titlebar band.
    // `window-main` MUST omit `.w_full()`: in Taffy an explicit `width: 100%` inside a flex row
    // pushes `plugin-window-right` off-screen.
    let mut body = row().key("window-body").w_full().grow(1.0).min_h(0.0);
    // Desktop keeps its route history in memory (`titlebar.tsx:206-213`, UP-116 #65129), so mouse
    // Back/Forward side buttons step it on release; wasm32 lets the host browser traverse its own.
    #[cfg(not(target_arch = "wasm32"))]
    {
        body = body
            .pointer_buttons([rune::PointerButton::Back, rune::PointerButton::Forward])
            .on_background_press(|s: &mut App, tx: &mut Tx| match tx.button() {
                rune::PointerButton::Back => { s.navigate(false, tx); }
                rune::PointerButton::Forward => { s.navigate(true, tx); }
                _ => {}
            });
    }
    body = body
        .children(band_below)
        // The empty inset above the panels moves the window, as the titlebar does; on Windows
        // it's the titlebar row itself. Keep it `.unmirrored()` and reserve both physical chrome
        // edges so LTR right-edge and RTL mirrored left-edge controls are never overlapped.
        .child({
            let (left, right) = chrome().physical_chrome_insets();
            el().key("drag-inset").pin(Some(left), Some(0.0), Some(right), None).h(chrome().top()).window_drag().unmirrored()
        })
        // The titlebar row before the page, as in Desktop's DOM, so Tab reaches it first.
        .children(band)
        .child(el().key("window-main").grow(1.0).shrink().min_w(0.0).h_full().child(root))
        .children(right.elements);
    // One unconditional shape whether `window.right` / `window.bottom` hold anything or not: a
    // plugin filling its slot mustn't move `window-main` under a new path and reset scroll views.
    let window = col().key("window-column").w_full().h_full().child(body).children(bottom.elements).children(touch_bar).pb(foot_clear);
    let window = if p.bg_deep.a < 1.0 { window.fill(p.bg_deep) } else { window };
    // The web app's `#root` is `p-px` (`packages/app/index.html`; Desktop's renderer isn't): the
    // whole shell sits 1 pt in from the page's edges, and the panels' shadows end there, as `<main>`'s
    // overflow clips them. Sheets and menus, fixed to the page, don't.
    if !cfg!(target_arch = "wasm32") {
        return window;
    }
    let web_pad = if panel_bleed_bottom { 0.0 } else { 1.0 };
    let web_shell = el().key("web-shell").clip_soft(0.0).child(window);
    // Inside the safe area, or out under its side and bottom insets (flush on bleeding edges).
    let web_shell = if inset_l + inset_r + inset_b > 0.0 { web_shell.pin(Some(web_pad - inset_l), Some(1.0), Some(web_pad - inset_r), Some(web_pad - inset_b)) } else { web_shell.w_full().h_full() };
    let web_root = el().key("web-root").w_full().h_full().pt(1.0).pr(web_pad).pb(web_pad).pl(web_pad).child(web_shell);
    if p.bg_deep.a < 1.0 { web_root.fill(p.bg_deep) } else { web_root }
}


// ---------------------------------------------------------------------------------------------
// Pieces

/// CSS `text-left` in a right-to-left window: the left edge, which a right-to-left text's
/// `End` is. `Start` left to right.
pub(crate) fn text_left() -> Align {
    match opencode_i18n::direction() {
        opencode_i18n::Direction::Ltr => Align::Start,
        opencode_i18n::Direction::Rtl => Align::End,
    }
}

/// The window's layout direction: the language's (`language.direction()`).
pub(crate) fn ui_direction() -> rune::Direction {
    match opencode_i18n::direction() {
        opencode_i18n::Direction::Ltr => rune::Direction::Ltr,
        opencode_i18n::Direction::Rtl => rune::Direction::Rtl,
    }
}

pub(crate) fn title_of(s: &SessionInfo) -> String {
    opencode_ui::style::single_line_title(&s.title, opencode_i18n::t!("rune.session.untitled")).into_owned()
}

pub(crate) fn project_or_dir(project: Option<&model::Project>, dir: &str) -> String {
    project.map(|p| p.name.clone()).unwrap_or_else(|| opencode_kit::path::basename(dir).to_owned())
}

/// The sidebar as a region: a keystroke elsewhere builds none of it. Everything it shows is
/// `Tracked` state it reads, but the palette, the chrome, the language (its direction) and the
/// plugins' sidebar items and measured scrollbar gutters, which are shared with its inner regions.
fn sidebar_region(s: &App, p: &Pal) -> El {
    let inputs = sidebar::region_inputs(s, p);
    rune::region_with("sidebar", inputs, || sidebar(s, p))
}

fn pin_to_main(s: &App, node: El, live_resize: bool, measured_w: f32, sidebar_w: f32, top: Option<f32>, bottom: f32) -> El {
    if live_resize {
        let dock_w = (measured_w - sidebar_w).max(0.0);
        let lv = s.kernel.slots.untracked(&sidebar::SIDEBAR_LIVE);
        lv.bottom_dock_w.snap(dock_w);
        node.pin(None, top, Some(0.0), Some(bottom)).w(dock_w).live_width(&lv.bottom_dock_w)
    } else {
        node.pin(Some(s.sidebar_shown_w()), top, Some(0.0), Some(bottom))
    }
}

/// Untracked inputs shared across top-level shell panel cached regions.
fn shell_region_stamp(p: &Pal) -> impl std::hash::Hash {
    (
        (p.theme, p.generation, p.dark, p.readable, opencode_ui::readability::stamp()),
        opencode_i18n::locale().id(),
        chrome(),
        (session_view::scroller::device_scale().to_bits(), session_view::style::hover_none(), session_view::style::touch_controls()),
        crate::keymap::overrides::version(),
        (
            crate::servers::version(),
            crate::servers::runtime::version(),
            crate::servers::health::version(),
            crate::servers::runtime::sidecar_stamp(),
        ),
    )
}

fn project_servers_stamp() -> impl std::hash::Hash {
    (crate::plugin_host::server_sources::version(), opencode_kit::model::project_sandboxes_version())
}

/// Top-level `Route::Home` cached region (tracks all `Tracked` / `StateSlots` reads automatically).
fn home_region(s: &App, p: &Pal, panel_sz: [f32; 2], win_sz: [f32; 2]) -> El {
    let inputs = (
        home::shared_stamp(s, p),
        [panel_sz[0].to_bits(), panel_sz[1].to_bits(), win_sz[0].to_bits(), win_sz[1].to_bits()],
        s.effective_zoom().to_bits(),
        session_view::scroller::gutter("home") > 0.0,
    );
    rune::region_with("home-region", inputs, || {
        col().key("home-region").grow(1.0).w_full().min_h(0.0).child(home(s, p, panel_sz, win_sz))
    })
}

/// Top-level `Route::Draft` cached region.
fn draft_region(s: &App, p: &Pal, panel_sz: (f32, f32)) -> El {
    let inputs = (
        draft::composer_stamp(s, p),
        [panel_sz.0.to_bits(), panel_sz.1.to_bits()],
        crate::plugin_host::ui::slots::slot_surfaces_version(s, opencode_plugin_spec::SlotName::NewSessionComposerAfter),
    );
    let page = rune::region_with("draft", inputs, || draft_page(s, p, panel_sz));
    if *s.diag.debug {
        draft::apply_draft_root_transition(s, col().key("draft-debug-wrap"))
            .grow(1.0)
            .w_full()
            .min_h(0.0)
            .child(page)
            .child(status_bar(s, p, None))
    } else {
        page
    }
}

/// Top-level `Route::Automations` cached region.
fn automations_region(s: &App, p: &Pal, panel_sz: [f32; 2]) -> El {
    let inputs = (
        shell_region_stamp(p),
        [panel_sz[0].to_bits(), panel_sz[1].to_bits()],
        ["automations-list-scroll", "automations-detail-scroll", "auto-failure-output"]
            .map(|k| session_view::scroller::gutter(k) > 0.0),
    );
    rune::region_with("automations-panel", inputs, || crate::automations::view::page(s, p, panel_sz))
}

/// Inline `Route::Settings` and popped-out Settings window cached region.
pub(super) fn settings_region(s: &App, p: &Pal, settings_sz: (f32, f32)) -> El {
    // Sync thread-local `ROWS_WRAP` / `COMPACT` before checking the cache so multi-window hits
    // (main vs. popped-out Settings) always keep this window's own panel layout width.
    let narrow = settings_sz.0 > 0.0 && settings_sz.0 < 800.0;
    crate::settings::note_panel_width(if narrow { settings_sz.0 - 8.0 } else { 0.0 }, s.layout.narrow.sm());
    let pages = s.kernel.slots.untracked(&crate::settings::SETTINGS_PAGES);
    let active_page = &pages.page;
    // Only General (Updates fallback, including Secrets when env_secrets is disabled) and About
    // (display version / GitHub contributors) read updater revision or contributor counts; gating
    // here keeps background updater ticks from invalidating heavy native pages like Models or Shortcuts.
    let secrets_falls_back_to_general = *active_page == crate::settings::pages::Page::Secrets
        && crate::session::meta::flags::server_flag_state(s, &pages.server.key, "env_secrets") == Some(false);
    let updater_rev = (matches!(
        active_page,
        crate::settings::pages::Page::General | crate::settings::pages::Page::About
    ) || secrets_falls_back_to_general)
        // Settings › Updates also says how far a check someone waits on is.
        .then(|| (crate::updater::revision_untracked(s), crate::updater::progress_revision_untracked(s)));
    let about_others = matches!(active_page, crate::settings::pages::Page::About)
        .then(crate::settings::about_others);
    let shortcuts_ver = matches!(active_page, crate::settings::pages::Page::Shortcuts)
        .then(crate::plugin_host::contrib::epoch);
    let active_renderer = matches!(active_page, crate::settings::pages::Page::Appearance)
        .then(|| s.active_renderer());
    let inputs = (
        shell_region_stamp(p),
        [settings_sz.0.to_bits(), settings_sz.1.to_bits()],
        crate::speech::listening(s),
        (updater_rev, about_others, shortcuts_ver, active_renderer, project_servers_stamp()),
        crate::plugin_host::ui::view::settings_surfaces_version(s),
        ["settings", "settings-nav-groups", "settings-about-notices", "settings-theme-picker-scroll", "settings-results-scroll"]
            .map(|k| opencode_ui::scroller::gutter(k) > 0.0),
    );
    rune::region_with("settings-page", inputs, || crate::settings::page(s, p, settings_sz))
}