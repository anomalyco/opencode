//! Single-window `PoseOnly` ownership, fail-closed document certification, and bottom-corner clip
//! policy for plain overflowing Files HTML previews (`R1-W2c` / `C7-3` Phase 1), and for the narrow
//! Files view's wrapped source file (`C9-2` Phase 1). Every owner shares the window's slot 7 (narrow)
//! or `4..=6` (wide panes) with the New Tab launcher's `1..=3`, one owner per window.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use session_view::palette::Pal;

use super::{FILES, data};
use crate::App;

/// Resolves the certified `RetainedLayerId` when `(sid, path)` is this window's single designated
/// `PoseOnly` Files HTML scroll owner (`None` for non-HTML, tables, Find bar open, custom plugin
/// `FileViewer` overrides, active resizes/flights/drags, or secondary `ui.codeView` surfaces).
pub(super) fn html_pose_layer_id(
    app: &App,
    p: &Pal,
    sid: &str,
    path: &str,
) -> Option<rune::present::RetainedLayerId> {
    let (owner_slot, doc_rev, page) = designated_html_pose_slot(app, sid, path)?;
    if let Some(plugin) = crate::plugin_host::cx::rendering() {
        if plugin.as_ref() != "file" || app.narrow() {
            return None;
        }
        let pane_name = match owner_slot {
            4 => "side",
            5 => "split",
            6 => "bottom",
            _ => return None,
        };
        // Matches `panel:main:{sid}:{pane_name}` piecewise instead of `format!`-ing the expected
        // key on every Files render.
        let surface = crate::plugin_host::ui::tooltip::current_surface();
        let pane = surface.strip_prefix("panel:main:").and_then(|r| r.strip_prefix(sid)).and_then(|r| r.strip_prefix(':'));
        if pane != Some(pane_name) {
            return None;
        }
    }
    let window_id = app.kernel.slots.untracked(&crate::panels::SIDE).window_id();
    let scale = opencode_ui::scroller::device_scale();
    Some(crate::files::html::pose_layer_id(
        window_id, owner_slot, sid, path, doc_rev, &page, p, scale,
    ))
}

fn is_html_path(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm"))
}

fn has_custom_file_viewer(app: &App, path: &str) -> bool {
    let Some(ext) = std::path::Path::new(path).extension().and_then(std::ffi::OsStr::to_str) else {
        return false;
    };
    rune::Tracked::untracked(&app.plugins)
        .listed()
        .any(|(_, p)| {
            p.half.contribs.borrow().file_viewers.iter().any(|c| {
                c.spec.extensions.iter().any(|e| e.trim_start_matches('.').eq_ignore_ascii_case(ext))
            })
        })
}

fn has_custom_html_viewer(app: &App) -> bool {
    rune::Tracked::untracked(&app.plugins)
        .listed()
        .any(|(_, p)| {
            p.half.contribs.borrow().file_viewers.iter().any(|c| {
                c.spec.extensions.iter().any(|ext| {
                    let t = ext.trim_start_matches('.');
                    t.eq_ignore_ascii_case("html") || t.eq_ignore_ascii_case("htm")
                })
            })
        })
}

fn certified_html_page(
    app: &App,
    sid: &str,
    path: &str,
) -> Option<(u64, Arc<crate::files::html::Page>)> {
    if !is_html_path(path) || app.settings_open() || app.fixture_run.stage.is_some() {
        return None;
    }
    if rune::Tracked::untracked(&app.workspace_panes.panel_sidebar).is_dragging()
        || has_custom_html_viewer(app)
        || super::html_preview::has_entry(app, sid, path)
    {
        return None;
    }
    let files = app.kernel.slots.untracked(&FILES);
    let ws = files.sessions.get(sid)?;
    let page = ws.shown_html(path)?;
    if !page.is_pose_scroll_certified() {
        return None;
    }
    let doc = ws.docs.get(path);
    if doc.is_some_and(opencode_code_view::CodeDocState::find_open) {
        return None;
    }
    Some((doc.map_or(0, |d| d.rev), Arc::clone(page)))
}

/// Bottom-corner clip radii `[bottom_right, bottom_left]` for a certified `PoseOnly` Files HTML
/// tab in `session_id` at width `pane_w`, or `None` when not eligible.
pub(crate) fn pane_pose_bottom_corners(app: &App, session_id: &str, tab_key: &str, pane_w: f32) -> Option<[f32; 2]> {
    super::split::ready_module(app).and_then(|m| (m.pose_bottom_corners)(app, session_id, tab_key, pane_w))
}

pub(crate) fn pane_pose_bottom_corners_impl(
    app: &App,
    session_id: &str,
    tab_key: &str,
    pane_w: f32,
) -> Option<[f32; 2]> {
    if crate::view::pose::timeline_owns_pose(app).is_some() {
        return None;
    }
    let path = tab_key.strip_prefix("file:").and_then(data::file_tab_path)?;
    let _ = certified_html_page(app, session_id, &path)?;
    let ps = rune::Tracked::untracked(&app.workspace_panes.panel_sidebar);
    let single_pane = crate::plugin_host::native::sidebar::PanelSidebar::is_single_pane(pane_w);
    let opened = ps.is_opened(crate::plugin_host::native::sidebar::Tree::Files, pane_w);
    if single_pane && opened {
        return None;
    }
    if !opened {
        return Some([0.0, 0.0]);
    }
    let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
    let sidebar_on_left = (ps.side == crate::plugin_host::native::sidebar::Side::Start) != rtl;
    Some(if sidebar_on_left { [0.0, 10.0] } else { [10.0, 0.0] })
}

/// Narrow untracked stamp (`0` when no `.html`/`.htm` tab is open) keeping `side-body` and
/// `bottom-body` clip corners synchronized with Files HTML `PoseOnly` certification and sidebar edge,
/// keyed strictly on the displayed session (`reg.view_session`).
pub(crate) fn pose_chrome_stamp(app: &App) -> u64 {
    super::split::ready_module(app).map_or(0, |m| (m.pose_chrome_stamp)(app))
}

pub(crate) fn pose_chrome_stamp_impl(app: &App) -> u64 {
    let side = app.kernel.slots.untracked(&crate::panels::SIDE);
    let Some(reg) = crate::panels::peek_resolved_side_region(side) else {
        return 0;
    };
    let Some(st) = side.sessions.get(&reg.session_id) else {
        return 0;
    };
    let view_sid = reg.view_session.as_str();
    let tabs = &st.tab_state.tabs.all;
    let has_any_html = tabs.iter().any(|k| {
        k.strip_prefix("file:")
            .and_then(data::file_tab_path)
            .is_some_and(|p| is_html_path(&p))
    });
    if !has_any_html {
        return 0;
    }
    let ps = rune::Tracked::untracked(&app.workspace_panes.panel_sidebar);
    let mut h = DefaultHasher::new();
    (
        view_sid,
        crate::view::pose::timeline_owns_pose(app).is_some(),
        app.effective_zoom_untracked().to_bits(),
        opencode_i18n::direction() == opencode_i18n::Direction::Rtl,
        ps.files_tree_shown,
        ps.side,
        ps.narrow_pane,
        ps.width.map(f32::to_bits),
        ps.is_dragging(),
        has_custom_html_viewer(app),
        side.active_pane_focus as u8,
    )
        .hash(&mut h);
    for key in tabs {
        if let Some(path) = key.strip_prefix("file:").and_then(data::file_tab_path)
            && is_html_path(&path)
        {
            (
                &path,
                certified_html_page(app, view_sid, &path)
                    .map(|(rev, p)| (rev, Arc::as_ptr(&p).addr())),
            )
                .hash(&mut h);
        }
    }
    h.finish().max(1)
}

/// Compact `Dep::FilesDoc` ownership stamp (`0` for non-HTML or non-owner docs, `4..=7` for the
/// window's single designated Files HTML `PoseOnly` owner).
pub(crate) fn html_pose_doc_stamp(app: &App, sid: &str, path: &str) -> u8 {
    designated_html_pose_slot(app, sid, path).map_or(0, |(slot, _, _)| slot)
}

fn designated_html_pose_slot(
    app: &App,
    sid: &str,
    path: &str,
) -> Option<(u8, u64, Arc<crate::files::html::Page>)> {
    if crate::view::pose::timeline_owns_pose(app).is_some() {
        return None;
    }
    let (doc_rev, page) = certified_html_page(app, sid, path)?;
    let side = app.kernel.slots.untracked(&crate::panels::SIDE);
    let reg = crate::panels::peek_resolved_side_region(side)?;
    if reg.view_session != sid {
        return None;
    }
    if app.narrow() {
        let selected = narrow_files_selected(app, sid)?;
        return (selected == path).then_some((7, doc_rev, page));
    }

    let laid_w = side.laid_w.get();
    let side_w = app.side_width(laid_w);
    let bottom_w = (laid_w - app.sidebar_shown_w() - 16.0).max(0.0);
    let side_geom =
        (app.side_open() || app.fixture_run.stage.is_some()) && side_w.is_finite() && side_w > 0.0;
    let bottom_geom = app.bottom_open() && bottom_w.is_finite() && bottom_w > 0.0;
    let geom_known = laid_w.is_finite() && laid_w > 0.0 && (side_geom || bottom_geom);
    if !geom_known {
        return None;
    }
    let (owner_pane, crate::panels::PosePaneTarget::Panel { .. }) =
        crate::panels::designated_pose_pane(app, &reg, side_w, bottom_w, true)?
    else {
        return None;
    };
    let empty_tabs = crate::panels::SessionTabs::default();
    let stored = side
        .sessions
        .get(&reg.session_id)
        .map_or(&empty_tabs, |st| &st.tab_state.tabs);
    let active_key = reg.pane_active(owner_pane, stored)?;
    let active_path = active_key
        .strip_prefix("file:")
        .and_then(data::file_tab_path)?;
    (active_path == path).then_some((4 + owner_pane as u8, doc_rev, page))
}

/// The narrow Files view's selected concrete file in `sid` (its file route, never Browse), as
/// `features/files/src/narrow.rs` picks it: the active `file:` tab, else the first one.
fn narrow_files_selected(app: &App, sid: &str) -> Option<String> {
    if !app.narrow() || !app.narrow_view().starts_with("file") {
        return None;
    }
    let side = app.kernel.slots.untracked(&crate::panels::SIDE);
    let reg = crate::panels::peek_resolved_side_region(side)?;
    if reg.view_session != sid {
        return None;
    }
    let files = app.kernel.slots.untracked(&FILES);
    if files
        .sessions
        .get(sid)
        .is_some_and(|w| w.narrow == crate::files::narrow::NarrowFiles::Browse)
    {
        return None;
    }
    let tabs = &side.sessions.get(&reg.session_id)?.tab_state.tabs;
    let is_concrete = |k: &str| k.strip_prefix("file:").and_then(data::file_tab_path);
    tabs.active
        .as_deref()
        .filter(|a| is_concrete(a).is_some() && tabs.all.iter().any(|t| t == a))
        .and_then(is_concrete)
        .or_else(|| tabs.all.iter().find_map(|k| is_concrete(k)))
}

/// The pose key of the narrow Files view's selected file `path` in `sid`, drawn as source (not
/// HTML) by a document `CodeDocState::pose_scroll_candidate` certifies, with quiet line comments,
/// in a left-to-right window, outside Settings and fixtures (`None` otherwise). The
/// viewer adds the measured overflow after its build commits it. O(1) in documents and highlight
/// chunks.
///
/// Reads `LINE_COMMENTS` tracked: the narrow view caches on `Dep::Files` only, so a comment,
/// selection, focus or mode change must rebuild it (dropping the layer) through this stamp.
fn certified_narrow_code(app: &App, sid: &str, path: &str) -> Option<u64> {
    if app.settings_open()
        || app.fixture_run.stage.is_some()
        || opencode_i18n::direction() == opencode_i18n::Direction::Rtl
    {
        return None;
    }
    let files = app.kernel.slots.untracked(&FILES);
    let ws = files.sessions.get(sid)?;
    if !ws.shows_source(path) || has_custom_file_viewer(app, path) {
        return None;
    }
    let doc = ws.docs.get(path)?;
    if !doc.pose_scroll_candidate() {
        return None;
    }
    let server = app.comment_server_for_session(sid);
    let lc = app.kernel.slots.get(&crate::line_comments::LINE_COMMENTS);
    let surface = crate::line_comments::Surface::Files;
    crate::line_comments::host::pose_quiet_matching(
        lc, &server, sid, surface, path, crate::servers::runtime::same_peer_key,
    )
    .then(|| doc.pose_scroll_key())
}

/// Resolves the slot 7 `RetainedLayerId` for the narrow Files view's source file `(sid, path)`
/// (`C9-2` Phase 1), only inside the built-in `file` plugin's narrow (`:mobile`) panel render:
/// docked tabs and other plugins' `ui.codeView` surfaces stay on the baseline path.
pub(super) fn code_pose_layer_id(
    app: &App,
    p: &Pal,
    sid: &str,
    path: &str,
) -> Option<rune::present::RetainedLayerId> {
    let plugin = crate::plugin_host::cx::rendering()?;
    if plugin.as_ref() != "file"
        || !rune::Tracked::untracked(&app.plugins).is_builtin_plugin("file")
    {
        return None;
    }
    let surface = crate::plugin_host::ui::tooltip::current_surface();
    let narrow_surface = surface
        .strip_prefix("panel:main:")
        .and_then(|r| r.strip_prefix(sid))
        .and_then(|r| r.strip_prefix(':'))
        .is_some_and(|r| r.ends_with(":mobile"));
    if !narrow_surface {
        return None;
    }
    if narrow_files_selected(app, sid)? != path {
        return None;
    }
    let key = certified_narrow_code(app, sid, path)?;
    let window_id = app.kernel.slots.untracked(&crate::panels::SIDE).window_id();
    let scale = opencode_ui::scroller::device_scale();
    let mut h = DefaultHasher::new();
    (
        "code",
        sid,
        path,
        key,
        (p.theme, p.generation, p.dark),
        opencode_i18n::locale().id(),
        scale.to_bits(),
    )
        .hash(&mut h);
    let raw = h.finish();
    // The same `(owner32 << 32) | gen32` layout as `crate::files::html::pose_layer_id`, on slot 7.
    let gen32 = ((raw as u32) ^ ((raw >> 32) as u32)).max(1);
    let owner32 = ((window_id.max(1) & 0x1FFF_FFFF) << 3) | 7;
    Some(rune::present::RetainedLayerId(
        (u64::from(owner32) << 32) | u64::from(gen32),
    ))
}

/// Whether the narrow Files view currently owns this window's slot 7 `PoseOnly` scroll layer.
/// Narrow Files renders inside the built-in `file` plugin (where `html_pose_layer_id` declines
/// narrow plugin renders), so only the wrapped source-code pilot (`code_pose_layer_id`) can own
/// slot 7.
pub(crate) fn narrow_owns_pose(app: &App) -> bool {
    super::split::ready_module(app).is_some_and(|m| (m.pose_narrow_owns)(app))
}

pub(crate) fn narrow_owns_pose_impl(app: &App) -> bool {
    if !app.narrow() || app.settings_open() || !app.narrow_view().starts_with("file") {
        return false;
    }
    if !rune::Tracked::untracked(&app.plugins).is_builtin_plugin("file") {
        return false;
    }
    let side = app.kernel.slots.untracked(&crate::panels::SIDE);
    let Some(reg) = crate::panels::peek_resolved_side_region(side) else {
        return false;
    };
    let sid = reg.view_session.as_str();
    let Some(path) = narrow_files_selected(app, sid) else {
        return false;
    };
    certified_narrow_code(app, sid, &path).is_some()
}

/// Narrow `Dep::Files` stamp (`0` unless the narrow Files view's selected source file in `sid` is
/// the certified slot 7 owner), so a change of owner or of its pose key rebuilds the view before a
/// stale layer could replay.
pub(crate) fn code_pose_stamp(app: &App, sid: &str) -> u64 {
    let Some(path) = narrow_files_selected(app, sid) else {
        return 0;
    };
    let Some(key) = certified_narrow_code(app, sid, &path) else {
        return 0;
    };
    // DPI and locale rotate the layer's `gen32` too (`code_pose_layer_id`).
    let mut h = DefaultHasher::new();
    (
        key,
        opencode_ui::scroller::device_scale().to_bits(),
        opencode_i18n::locale().id(),
    )
        .hash(&mut h);
    h.finish().max(1)
}
