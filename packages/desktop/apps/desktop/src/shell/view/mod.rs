//! Views: the shell (sidebar + panel), session pages and settings. Values follow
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
mod narrow;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod narrow_story;
mod palette_sync;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod peek_story;
mod regions;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod rhythm_stories;
mod safe_area;
mod session;
pub(crate) mod splits;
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
use regions::{
    active_main_tab_key, automations_region, draft_region, home_region, pin_to_main,
    project_servers_stamp, server_cover_frame, settings_region, shell_region_stamp, sidebar_region,
};
pub(crate) use settings_window::window_title as settings_window_title;
pub(crate) use tab_strip::tab_strip;
pub(super) use window_slots::resolve_window_slots;
pub use composer::*;
pub(crate) use draft::*;
pub(crate) use header::*;
pub(crate) use home::{home, home_modifiers};
#[cfg(feature = "stories")]
pub(crate) use home::session_row;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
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
    s.bump_view_runs(); crate::plugin_host::ui::panel_scroll::note_media_scroll_commit(s);
    crate::text_rendering::note_renderer(s, cx.renderer_kind(), cx.render_tier());
    rune::Tracked::untracked(&s.plugins).shared.images.borrow().sync_frame(s.view_runs());
    let a11y_active = cx.a11y_active();
    crate::terminal::split::set_a11y_active(s, a11y_active);
    let full_screen = cx.is_full_screen();
    if let Some(m) = crate::files::split::ready_module(s) { (m.observe_window_full_screen)(s, full_screen); }
    let text_scale = sanitize_system_text_scale(cx.system_text_scale());
    SYSTEM_TEXT_SCALE.with(|slot| slot.set(text_scale));
    let zoom = effective_zoom(*s.zoom, text_scale);
    cx.zoom(zoom);
    let system_reduced = cx.system_reduced_motion();
    s.appearance_state.motion.note_system(system_reduced);
    let reduced = s.effective_reduced_motion(system_reduced);
    crate::appearance::note_reduced_motion(reduced); if !rune::is_headless() { opencode_i18n::date::set_24_hour(cx.system_hour_cycle().is_24_hour()); }
    let p = &sync_window_palette(s, cx);
    session_view::knobs::sync_tables(&s.diag.knobs);
    // Pages draw in the app's scheme; use `Pixels` on unsettled CPU frames and software OSR when settled.
    let browser_host = &rune::Tracked::untracked(&s.workspace_panes.browser).host;
    browser_host.set_color_scheme(s.dark(cx));
    browser_host.set_render_tier(cx.render_tier(), cx.renderer_kind().is_cpu());
    // Sync pointer state before measuring narrow mode so touch detection reflects this frame.
    let touch = cx.touch_controls() && !opencode_ui::style::any_pointer_fine();
    session_view::style::set_pointer(cx.hover_none(), touch);
    // Desktop's `(max-width: 767px)`: desktop reads only `"zoom"` width clamped at 768 pt (zero
    // height subscription so short desktop windows never rebuild per pixel). Web touch viewports
    // read Rune's pre-keyboard `unoccluded_viewport_size()` (already in zoomed view points) so
    // rotated phones (`932×430`) stay narrow; native desktop omits the height check because
    // Windows leaves `unoccluded_viewport_size()` equal to the live window size, so a docked touch
    // keyboard shrinking height below 500 pt must not collapse Sidebar layout into narrow mode.
    let was_narrow = s.layout.narrow.is_narrow();
    let measured = if cfg!(target_arch = "wasm32") && touch {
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
        composer::note_editor_scroll_narrow_flip(s); crate::plugin_host::ui::panel_scroll::note_media_scroll_narrow_flip(s);
        let reading = narrow.then(|| s.active_session_id()).flatten()
            .filter(|id| !s.timeline_fx.ends.due(id) && s.displayed_session(id) == Some(*id) && !s.settings_open())
            .and_then(|id| s.timeline_fx.ends.recall.place(id).map(|(key, y)| (id.to_owned(), key, y)));
        *s.layout.narrow.reading.borrow_mut() = reading;
    }
    // A narrow window keeps top tabs' titlebar row in every layout, its tabs in a drawer.
    let layout = if narrow { crate::layout_state::TabLayout::Horizontal } else { s.tab_layout() };
    // A phone's notch, status bar and home indicator (a browser's safe area; zero natively),
    // plus any overlay soft keyboard inset (both raw logical points before `zoom`). Drop bottom
    // safe area while the keyboard resizes the layout viewport (paired with `packages/app/src/runtime/platform/keyboard.ts:17-24`'s visual/layout viewport height check).
    let kb_resizes = cx.keyboard_resizes_viewport();
    let mut safe = cx.safe_area().map(|inset| inset / zoom);
    if kb_resizes {
        safe[2] = 0.0;
    }
    session_view::style::set_safe_area(safe);
    opencode_ui::style::set_keyboard_inset(cx.keyboard_inset() / zoom);
    opencode_ui::style::set_keyboard_resizes_viewport(kb_resizes);
    let reserve_row = crate::plugin_host::ui::slots::pills::has_persistent_titlebar_items(s);
    set_chrome(cx.chrome_insets(), zoom, cx.env().scale, layout, narrow, s.settings.mobile_titlebar == crate::settings::TitlebarPosition::Bottom, safe[0] > 0.0, reserve_row);
    if crate::plugin_host::has_running_slot(s, opencode_plugin_spec::SlotName::WindowTop)
        && let Some([_, h]) = cx.layout_size("plugin-window-top")
    {
        chrome::set_top_slot_h(h.round().max(0.0));
    }
    session_view::style::set_narrow(narrow);
    // Timeline width sets the session column for everything this frame builds.
    session_view::style::set_content_w(session_view::TimelineHost::content_width(s));
    // The caption buttons line up with the titlebar row at every zoom; on macOS the traffic
    // lights move to the layout's titlebar (or the 42 pt Settings window bar, `opencode#67759`).
    if cfg!(target_os = "macos") {
        cx.set_titlebar(if s.window.is_settings() {
            settings_mac_titlebar()
        } else {
            mac_titlebar(chrome().row_h > 0.0, zoom, chrome().bottom)
        });
    } else {
        cx.titlebar_height(layout_titlebar_height(layout, zoom));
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
    crate::files::split::prepare_link_tip(s);
    cx.reduced_motion(reduced);
    let mut inner = match *s.fixture_run.stage {
        Some(st) => {
            cx.time_scale(crate::knobs::time_scale(s));
            crate::stories::page(s, p, st)
        }
        None if s.window.is_settings() => { clear_rendered_dock(s); settings_window::shell(s, cx) }
        None if crate::servers::connect_screen::should_show(s) => { clear_rendered_dock(s); crate::servers::connect_screen::view(s, p, cx) }
        None => {
            let perf_spans = crate::shell::perf::active_span_handle(s);
            crate::shell::perf::spans::record_opt(
                perf_spans.as_ref(),
                crate::shell::perf::spans::VIEW_SHELL,
                None,
                || shell(s, p, cx, zoom),
            )
        }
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
            let mut changed = crate::tabs::navigation::before_key(s, ev, tx) | crate::panels::sync_main_focus(s);
            if !matches!(ev.key, rune::Key::Modifier { .. }) && !crate::keymap::Bind::TabClose.matches_tx(ev, tx) {
                changed |= crate::panels::disarm_close_guard(s);
            }
            crate::shell::navigation::note_key_preview(s, ev, tx);
            if !changed { tx.live_only(); }
            false
        })
        .on_any_press(|s: &mut App, _, at, tx| {
            crate::tabs::navigation::cancel(s);
            let changed = crate::panels::on_window_press(s, [at.window_x, at.window_y])
                | crate::key_sequence::disarm_leader(s, tx)
                | crate::background::cancel_row_handoff(s, tx);
            *crate::shell::navigation::state(s).deferred_focus.borrow_mut() = crate::shell::navigation::DeferredFocus::Idle;
            s.preview_pointer_pressed(tx);
            if !changed { tx.live_only(); }
        })
        .on_key_up(|s: &mut App, ev, tx| crate::dictation::key_up(s, ev, tx))
        .on_paste_content(|s: &mut App, content, tx| {
            if !crate::terminal::paste_focused_terminal(s, content, tx) { crate::type_to_compose::paste_content(s, content, tx); }
        })
        .on_window_focus(|s: &mut App, focused, tx| {
            let epoch_before = rune::tracked::current_mutation_epoch();
            let plugin_before = crate::plugin_host::epoch();
            let was_blurred = rune::Tracked::untracked(&s.plugins).window_blurred.replace(!focused);
            let mut changed = false;
            if focused {
                crate::rune_mcp::on_active(s);
            } else {
                #[cfg(not(target_arch = "wasm32"))]
                crate::dictation::window_left(s, false, tx);
                changed |= crate::key_sequence::disarm_on_blur(s, tx) | crate::panels::disarm_close_guard(s);
                crate::tabs::navigation::cancel(s);
                crate::terminal::split::clear_held_keys(s);
                *crate::shell::navigation::state(s).deferred_focus.borrow_mut() = crate::shell::navigation::DeferredFocus::Idle;
                #[cfg(not(target_arch = "wasm32"))]
                if {
                    let host = &rune::Tracked::untracked(&s.workspace_panes.browser).host;
                    host.extension_popup().is_some()
                        || host.popup_focused()
                        || host.popup_needs_focus()
                        || (host.engine_extensions() && !host.extension_actions().is_empty())
                } {
                    s.workspace_panes.browser.host.close_extension_popup_without_engine_focus();
                }
                s.clear_app_link_reviews();
                s.clear_preview(tx);
                s.clear_hover_prefetch(tx);
                crate::view::home::list::clear_home_hover(s, tx);
                crate::tab_hints::window_left(s, tx);
                crate::tabs::sections::window_left(s, tx);
                if s.kernel.slots.untracked(&crate::panels::SIDE).width_holds.iter().any(|h| !matches!(h, crate::panels::state::StripWidthHold::Released)) {
                    crate::panels::release_strip_width_holds(s);
                }
            }
            if focused {
                crate::launch::network_available(s, tx);
                if was_blurred {
                    crate::type_to_compose::restore_focus_on_window_return(s, tx);
                    #[cfg(not(target_arch = "wasm32"))]
                    if tx.focused() == Some("browser-surface")
                        && let Some(id) = s.active_browser_tab_id()
                    {
                        crate::surfaces::browser::extensions::restore_popup_owner_focus_if_pane_focused(s, id, tx.focused());
                    }
                }
            }
            // The coordinator's `tip` opens on the window's `focus`.
            changed |= crate::tips::on_focus(s, focused);
            changed |= crate::plugin_host::ui::titlebar_pill::on_window_focus(s, focused, tx);
            if !changed && rune::tracked::current_mutation_epoch() == epoch_before && crate::plugin_host::epoch() == plugin_before {
                tx.live_only();
                // A live-only focus change skips the usual poll. Ready has no timer of its own.
                if focused && was_blurred && crate::dictation::is_active(s) {
                    tx.request_poll();
                }
            }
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
    let root = if s.settings.pinch_zoom { root.on_magnify(|s: &mut App, ev, tx| s.pinch(ev, tx)) } else { root };
    let zoomed = if root_document_active(s) {
        let doc = if crate::servers::connect_screen::should_show(s) { el().key("app-document").w_full().h_full().child(inner) } else { inner }.role("root_web_area").label_static(opencode_i18n::t!("desktop.menu.app"));
        el().key("zoomed").role("pane").w_full().h_full().child(doc)
    } else { el().key("zoomed").w_full().h_full().child(inner) };
    root
        // A text field's menu shows and flips Settings › General › Spellcheck (`spellcheck.ts`), and picks dictionaries off macOS.
        .on_spellcheck(s.settings.spellcheck, |s: &mut App, on, _| s.change_settings(|x| x.spellcheck = on))
        .on_spellcheck_languages(|s: &mut App, tags, _| {
            let empty = tags.is_empty();
            s.change_settings(|x| x.spellcheck_languages = tags);
            if empty { crate::language::apply_spellcheck_languages(&[]); }
        })
        .w_full().h_full().center()
        // Hovers land and leave at once, like Desktop.
        .hover_motion_within(INSTANT, INSTANT)
        .child(crate::glitch::wrap(s, zoomed)).children(splits::drop::ghost(s, p))
        // Stays outside `OverlayDispatcher` and `glitch::wrap(zoomed(inner))`: the developer knobs
        // panel must draw above the paused glitch scrubber and outside the zoomed shell subtree.
        .child(crate::knobs::layer(s, p.dark))
}

/// Updates the host window size via `Tracked::untracked` (`Cell`), taking `DerefMut` on
/// `Tracked<BrowserPane>` only when the resize must close an open extension popup.
#[cfg(not(target_arch = "wasm32"))]
fn observe_browser_window_size(s: &mut App, w: f32, h: f32) -> bool {
    if !rune::Tracked::untracked(&s.workspace_panes.browser).host.record_window_size(w, h) {
        return false;
    }
    s.workspace_panes.browser.host.observe_window_size(w, h)
}

/// Whether this native window wraps app content in `pane` -> `root_web_area` for assistive tech.
pub(crate) fn root_document_active(s: &App) -> bool {
    cfg!(not(target_arch = "wasm32")) && rune::Tracked::untracked(&s.fixture_run.stage).is_none() && crate::speech::listening(s)
}

/// Whether the routed session's conversation timeline is currently drawn in [`shell`] (not
/// occluded by inline Settings at `:381`, a standalone Settings window, a narrow mobile panel tab,
/// or a held tab transition).
pub(crate) fn session_timeline_visible(s: &App) -> bool {
    if s.window.is_settings() || s.settings_open() || crate::shell::focus_mode::is_active_untracked(s) {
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

fn clear_rendered_dock(s: &App) {
    composer::note_editor_scroll_commit(s);
    if let Some(d) = s.kernel.slots.try_untracked(&crate::question::QUESTION) { d.clear_rendered(); }
}

fn shell(s: &App, p: &Pal, cx: &mut Cx<App>, zoom: f32) -> El {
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
    let cover = (!s.settings_open()).then(|| crate::plugin_host::server_cover(s, p)).flatten();
    let covered = cover.is_some();
    // Measure only width against `window-main` (fallback `zoom`) so vertical resizes never
    // rebuild `shell()`, and skip the read for a closed, settled bottom dock outside sidebar
    // flight/drag while keeping `bottom_candidate` intact so hidden bottom terminals stay mounted
    // at h = 0. `bottom_dock_active` covers open, open/close spring flight, and active resize drag.
    // Keep `narrow` in `app()` on `zoom` so opening `window.right` near the breakpoint never oscillates.
    let bottom_needs_w = bottom_candidate && (crate::panels::view::bottom_dock_active(s) || sidebar::docked_flight(s));
    let side_mounted = s.side_mounted();
    // Reuse the cached `window-main` width during a pure chat-divider drag (no sidebar drag,
    // server cover, or right-edge slot) to avoid registering an unquantized `window-main` layout read.
    let chat_drag_cached = (side_mounted
        && !sidebar_dragging
        && !covered
        && s.kernel.slots.get(&crate::panels::SIDE).chat_resize.dragging()
        && !window_slots::has_right_edge(s))
    .then(|| s.kernel.slots.untracked(&crate::panels::SIDE).laid_w.get())
    .filter(|cached| cached.is_finite() && *cached > 0.0);
    let measured_w = if let Some(cached) = chat_drag_cached {
        cached
    } else if side_mounted || bottom_needs_w || covered || sidebar_dragging || window_slots::has_right_edge(s) {
        let measured = cx
            .layout_with("window-main", |r| r[2])
            .or_else(|| cx.layout_with("zoom", |r| r[2]))
            .unwrap_or(0.0);
        if measured.is_finite() && measured > 0.0 {
            s.kernel.slots.untracked(&crate::panels::SIDE).laid_w.set(measured);
        }
        measured
    } else {
        0.0
    };
    let win_w = if side_mounted { measured_w } else { 0.0 };
    let home_needs_panel = s.home_shown();
    let split = splits::shown(s);
    let need_panel_sz = home_needs_panel || split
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
    let right_top = if mac_rtl_lights { TITLEBAR_H + chrome().top_slot_h } else if win_bottom_caption { chrome().row_h + 1.0 + chrome().top_slot_h } else { chrome().top() };
    let (bottom, right) = resolve_window_slots(s, p, cx, true, right_top, chrome().foot(), 0.0);
    // On a phone the shell's surfaces run under the side and bottom insets to the screen's edge
    // and keep their content clear of them, as the window's colour does under the status bar.
    // With a sidebar, a side region, a bottom pane, or a window edge slot out, the shell stays inside them.
    let bleed = cfg!(target_arch = "wasm32") && s.sidebar_shown_w() == 0.0 && win_w == 0.0 && dock.is_none() && !bottom.visible && !right.visible;
    let kb = opencode_ui::style::keyboard_inset();
    let kb_resizes = opencode_ui::style::keyboard_resizes_viewport();
    let area = safe_area::Insets::new(session_view::style::safe_area(), cx.safe_area(), bleed, kb, zoom);
    let touch_bar = composer::touch::bar(s, p).map(|bar| {
        bar.pl(8.0 + area.inset_l).pr(8.0 + area.inset_r).min_h(57.0 + area.bar_inset_b).h(57.0 + area.bar_inset_b).pb(area.bar_inset_b)
    });
    let sb = area.layout(s, inset, touch_bar.is_some(), bottom.visible, chrome());
    // A layout switch moves the panel, the sidebar and every tab on GLIDE, with the panel on top:
    // the tabs slide under its edges between the titlebar and the sidebar rather than over the
    // page. The titlebar row comes and goes at once, and below the panel while it does.
    let switching = s.switching_layout();
    let band = titlebar::band::titlebar_band(s, p, cx, area.inset_l, area.inset_r);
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
    let sw = opencode_ui::style::settled_software();
    let surface = |frame: El| {
        let frame = frame.transition(rune::Transition::none()).grow(1.0).shrink().min_w(0.0).min_h(0.0).ml(sb.panel_inset_x).mt(chrome().top()).mr(sb.panel_inset_x).mb(sb.panel_mb)
            .fill(p.bg_base).elevate(p.raised);
        let frame = if sb.narrow_bleed_x { frame.corners([10.0, 10.0, 0.0, 0.0]) } else { frame.radius(10.0) };
        if sw {
            let frame = frame.motion(Spring::NONE).motion_snaps();
            if switching { frame.raise() } else { frame }
        } else if switching { frame.motion(GLIDE).raise() } else { frame.motion(crate::panels::view::SIDE_SPRING).motion_snaps() }
    };
    let top_r = if !s.narrow() && !s.settings_open() && session::pose::timeline_owns_pose(s).is_some() { 0.0 } else { 10.0 };
    let bottom_switcher_shown = chrome().bottom && kb <= 0.0 && !kb_resizes;
    let drop_bot_r = if sb.narrow_bleed_x { 0.0 } else { 10.0 };
    let bot_r = if sb.narrow_bleed_x || (!bottom_switcher_shown && crate::surfaces::files::narrow_owns_pose(s)) { 0.0 } else { 10.0 };
    // On wide desktop `Route::Session` with no bottom panel/dock or debug bar touching the outer
    // 10 pt bottom corners, the centered composer dock sits inset on `p.bg_base` inside `surface`'s
    // rounded frame; using axis-aligned `clip_soft(0.0)` avoids a full-panel rounded-clip render pass.
    let panel_soft_clip = !s.narrow()
        && !s.settings_open()
        && top_r == 0.0
        && dock.is_none()
        && bottom_reserve <= 0.0
        && !*s.diag.debug;
    let panel_body = col()
        .key("panel-body")
        .transition(rune::Transition::none())
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0);
    let panel_body = if let Some(tab_key) = active_main_tab_key(s) {
        panel_body.role("tabpanel").labelled_by(tab_key)
    } else {
        panel_body
    };
    let focused_pane = crate::shell::focus_mode::is_active_for_shell(s, p);
    let (mount_main, hold_w) = crate::panels::main_focus_view(s, win_w, sidebar_dragging, focused_pane, sb.panel_inset_x);
    let main_content = if !mount_main {
        col().key("main-content").transition(rune::Transition::none()).grow(1.0).shrink().min_w(0.0).h_full().clip_soft(0.0).inert().a11y_hidden()
    } else {
        let panel_body = if panel_soft_clip {
            panel_body.clip_soft(0.0)
        } else {
            panel_body.clip_corners([top_r, top_r, bot_r, bot_r])
        };
        if s.settings_open() || !matches!(*s.route, Route::Session { .. }) {
            clear_rendered_dock(s);
        }
        let panel_body = draft_handoff(s, panel_body)
            .child(if s.settings_open() { settings_region(s, p, settings_sz) } else { match &*s.route {
                Route::Home if home_needs_panel => home_region(
                    s,
                    p,
                    [panel_sz.0, panel_sz.1],
                    cx.layout_with("window-main", |r| home::quantize_window([r[2], r[3]]))
                        .or_else(|| cx.layout_with("zoom", |r| home::quantize_window([r[2], r[3]])))
                        .unwrap_or([0.0, 0.0]),
                ),
                Route::Home => home::connection(s, p),
                Route::Automations => automations_region(s, p, [panel_sz.0, panel_sz.1]),
                Route::Session { .. } | Route::Draft(_) => splits::page(s, p, panel_sz, covered, cx),
            } });
        let drop_overlay = (!focused_pane && !split).then(|| crate::dropzone::overlay(s, p, panel_sz).clip_corners([10.0, 10.0, drop_bot_r, drop_bot_r]));
        let page = col()
            .key("panel")
            .role("main")
            .on_background_press(|s: &mut App| {
                let side = s.kernel.slots.get_mut(&crate::panels::SIDE);
                side.focus.blur();
                side.menu.close();
            })
            .child(panel_body)
            .children(drop_overlay)
            .child(splits::drop::overlay(s, p));
        #[cfg(not(target_arch = "wasm32"))]
        let page = if split { page } else { crate::dropzone::page(page) };
        let panel = if area.inset_l + area.inset_r + area.inset_b > 0.0 || sb.narrow_bleed_x {
            surface(col().key("panel-frame").pl(area.inset_l).pr(area.inset_r).pb(sb.panel_pb)).child(page.grow(1.0).w_full().min_h(0.0))
        } else {
            surface(page)
        };
        let panel = match hold_w { Some(hw) => panel.w(hw), None => panel };
        let mut bottom_spacer = el().key("main-bottom-spacer").w_full().h(bottom_reserve);
        if bottom_reserve > 0.0 && s.kernel.slots.get(&crate::panels::SIDE).bottom_resize.dragging() {
            let side = s.kernel.slots.untracked(&crate::panels::SIDE);
            side.live_size.bottom_reserve_h.snap(bottom_reserve);
            bottom_spacer = bottom_spacer.live_height(&side.live_size.bottom_reserve_h);
        }
        let mc = col().key("main-content").transition(rune::Transition::none()).grow(1.0).shrink().min_w(0.0).h_full().paint_contained(main);
        let mc = if hold_w.is_some() { mc.items_end().clip_soft(0.0) } else { mc };
        let mc = if focused_pane { mc.inert().a11y_hidden() } else { mc };
        mc.child(panel).child(bottom_spacer)
    };
    // Ground comes from `zoom`, leaving `root` transparent at `0..chrome().row_h` so the
    // full-width `titlebar-band` and `drag-inset` pinned on `window-body` stay visible above both
    // `window-main` and `plugin-window-right` (keeping native caption buttons on the true top-right
    // edge without reserving dead space mid-window).
    let root = if root_document_active(s) { row().key("window") } else { row().key("window").role("window") }.w_full().h_full();
    let root = crate::shell::focus_mode::watch_tray_pointer(s, root);
    let leaving_w = (!focused_pane).then(|| crate::panels::leaving_panel_w(s)).flatten();
    let allow_bar_hover = leaving_w.is_none() && !s.kernel.slots.untracked(&crate::panels::SIDE).is_side_flying();
    let hide_covered = |node: El| if covered { node.opacity(0.0).inert().a11y_hidden() } else { node };
    let mut root = root
        // The hover peek's zones only listen for the pointer, which reaches them under anything:
        // under the sidebar and the page, a right-click lands on the row under the pointer
        // rather than on them, and its menu opens.
        .children(sidebar::peek(s))
        .child(sidebar_region(s, p))
        .child(hide_covered(main_content))
        // Toggle review is pinned at the header's trailing edge and painted via `paint_order(1)`;
        // placing it after `main-content` keeps it out of Tab order ahead of left-side header
        // controls while leaving layout, stacking, and scroll-bar hover targeting unchanged.
        .children((!covered && (!split || focused_pane || crate::panels::view::toggle_in_strip(s))).then(|| crate::panels::view::side_toggle(s, p)).flatten().map(|toggle| {
            let btn = match s.active_session_id() {
                Some(id) if !crate::panels::view::toggle_in_strip(s) && allow_bar_hover => {
                    rune_kit::ScrollBar::scroll_bar_hover(toggle.el, &format!("scroll-{id}"))
                }
                _ => toggle.el,
            };
            crate::shell::focus_mode::wrap_side_toggle(s, p, cx, btn, toggle.top, toggle.right, toggle.resizing)
                .paint_order(1)
                .paint_contained([0.0, main[1]])
        }))
        .child(hide_covered(crate::panels::view::side_region(s, p, win_w, bottom_reserve, main, cx)));
    if focused_pane || leaving_w.is_some() {
        root = root.children(crate::shell::focus_mode::floating_layer(s, p, cx, main_x, measured_w, bottom_reserve, leaving_w).into_iter().map(hide_covered));
    }
    let live_main_w = open && sidebar_dragging && measured_w > 0.0;
    if let Some(dock) = dock {
        // Keep pin/motion/paint_contained on a thin wrapper so `bottom-dock`'s `region_with`
        // placeholder stays unmodified for Rune's `same_root_el` flattened-node reuse.
        let wrap_spring = if sw {
            Spring::NONE
        } else {
            crate::panels::view::SIDE_SPRING
        };
        let wrap = col()
            .key("bottom-dock-wrap")
            .motion(wrap_spring)
            .paint_contained(main)
            .child(dock);
        root = root.child(hide_covered(pin_to_main(s, wrap, live_main_w, measured_w, w, None, 0.0)));
    }
    // A plugin's cover over a tab whose server isn't ready (`PluginServerCover`): framed as the
    // main card across the main area, with the page and its panels kept mounted and hidden under it.
    if let Some(cover) = cover {
        let wrap = server_cover_frame(p, cover, sb, area);
        let wrap = pin_to_main(s, wrap, live_main_w, measured_w, w, Some(chrome().top()), sb.panel_mb);
        root = root.child(wrap.paint_contained(main));
    }
    if open {
        root = root.child(resize_handle(s, w));
    }
    if !covered && let Some(handle) = crate::panels::view::resize_handle(s, p, win_w) {
        root = root.child(handle);
    }
    // Without a titlebar row, the toggle rides the sidebar header's line (`sidebar-toggle.tsx`).
    if side_tabs && chrome().sidebar_header() {
        root = root.child(sidebar_toggle(s, p, *s.sidebar_open, w));
    }
    let foot_clear = safe_area::shell_foot_clear(sb.foot_clear, kb, chrome(), cx);
    // Full-width row hosting `window-main` + optional `window.right` below the pinned titlebar band.
    // `window-main` MUST omit `.w_full()`: in Taffy an explicit `width: 100%` inside a flex row
    // pushes `plugin-window-right` off-screen.
    let mut body = sidebar::track_peek(s, row().key("window-body").w_full().grow(1.0).min_h(0.0));
    // Desktop keeps its route history in memory (`titlebar.tsx:206-213`, UP-116 #65129); mouse
    // Back/Forward side buttons step it on button-down via `on_button` (Rune exposes no release
    // handler for extra buttons, and `on_button` avoids exposing a no-op `AXPress`/`Invoke`
    // action). wasm32 lets the host browser traverse its own.
    #[cfg(not(target_arch = "wasm32"))]
    {
        body = body.on_button(|s: &mut App, button, tx| match button {
            rune::PointerButton::Back => s.navigate(false, tx),
            rune::PointerButton::Forward => s.navigate(true, tx),
            _ => false,
        });
    }
    body = body
        .children(band_below)
        // The empty inset above the panels moves the window, as the titlebar does; on Windows
        // it's the titlebar row itself. Keep it `.unmirrored()` and reserve both physical chrome
        // edges so LTR right-edge and RTL mirrored left-edge controls are never overlapped.
        .child({
            let (left, right) = chrome().physical_chrome_insets();
            el().key("drag-inset").pin(Some(left), Some(0.0), Some(right), None).h(chrome().chrome_top()).window_drag_thresholded().unmirrored()
        })
        // The titlebar row before the page, as in Desktop's DOM, so Tab reaches it first.
        .children(band)
        .child(crate::plugin_host::services::shaders::apply(s, opencode_plugin_spec::ShaderTarget::Content, el().key("window-main").grow(1.0).shrink().min_w(0.0).h_full().child(root)))
        .children(right.elements);
    let top_slot = window_slots::resolve_window_top(s, p, cx, true);
    if !top_slot.elements.is_empty() {
        let ch = chrome();
        let at_window_top = ch.bottom || ch.row_h <= 0.0;
        let top_y = if at_window_top { 0.0 } else { ch.row_h };
        let (mut left_excl, mut right_excl) = if at_window_top { ch.physical_chrome_insets() } else { (0.0, 0.0) };
        if at_window_top && ch.sidebar_header() && !ch.bottom {
            let toggle_w = 36.0;
            if ui_direction() == rune::Direction::Rtl {
                right_excl += toggle_w;
            } else {
                left_excl += toggle_w;
            }
        }
        body = body.child(
            col()
                .key("plugin-window-top-pin")
                .pin(Some(left_excl), Some(top_y), Some(right_excl), None)
                .unmirrored()
                .no_window_drag()
                .children(top_slot.elements),
        );
    }
    // One unconditional shape whether `window.right` / `window.bottom` hold anything or not: a
    // plugin filling its slot mustn't move `window-main` under a new path and reset scroll views.
    let window = col().key("window-column").w_full().h_full().child(body).children(bottom.elements).children(touch_bar).pb(foot_clear);
    // The subagent activity list and its full-window dismiss layer mount on this column,
    // outside the page. It also owns the side and bottom panes, so drops there reach the prompt.
    // Split panes own their drops. Full panel hides them, so drops reach its floating composer.
    let window = crate::dropzone::screen(window, covered || (split && !focused_pane));
    let window = if p.bg_deep.a < 1.0 { window.fill(p.bg_deep) } else { window };
    crate::plugin_host::services::shaders::sync_statuses(s, cx);
    let window = crate::plugin_host::services::shaders::apply(s, opencode_plugin_spec::ShaderTarget::Window, window);
    // The web app's `#root` is `p-px` (`packages/app/index.html`; Desktop's renderer isn't): the
    // whole shell sits 1 pt in from the page's edges, and the panels' shadows end there, as `<main>`'s
    // overflow clips them. Sheets and menus, fixed to the page, don't.
    if !cfg!(target_arch = "wasm32") {
        return window;
    }
    let web_pad = sb.web_pad;
    let web_shell = el().key("web-shell").clip_soft(0.0).child(window);
    // Inside the safe area, or out under its side and bottom insets (flush on bleeding edges).
    let web_shell = if area.inset_l + area.inset_r + area.inset_b > 0.0 { web_shell.pin(Some(web_pad - area.inset_l), Some(1.0), Some(web_pad - area.inset_r), Some(web_pad - area.inset_b)) } else { web_shell.w_full().h_full() };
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
    if opencode_kit::path::is_scratch(dir) {
        return opencode_i18n::t!("navigation.section.noProject").to_owned();
    }
    project.map(|p| p.name.clone()).unwrap_or_else(|| opencode_kit::path::basename(dir).to_owned())
}
