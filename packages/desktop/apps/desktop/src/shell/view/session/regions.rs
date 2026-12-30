//! Sibling [`RetainedRegion`] owners for the pinned session header overlay and bottom jump/pill
//! controls, stored in [`opencode_kernel::StateSlots`] so `struct App` gains zero fields.
//!
//! Both regions sit outside `"session-content-{target}"` as absolutely positioned siblings
//! (`session-header-overlay` on `timeline-stack`, `session-jump-controls` on
//! `session-body-{target}`), so neither propagates `has_retained` onto the cached timeline region.
//! Keeping `session-header-{target}` and `session-pills-{id}` as inner `rune::region_with` scopes
//! avoids nested retained regions while letting `session.usage.updated` ticks, capsule count
//! updates (with unchanged `has_pills`), and `jump-latest` visibility flips splice via
//! `CommitKind::Retained` without running root `view::app()`.

use std::cell::Cell;
use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kernel::Slot;
use opencode_kit::model::{SessionInfo, SharedStr, intern_directory};
use rune::{Cx, El, RetainedRegion, Tx, col, el};

use super::super::chrome::{WindowChrome, chrome, replace_chrome};
use super::super::header::{self, plugins as header_plugins};
use crate::palette::Pal;
use crate::{App, Route};

/// Per-window [`RetainedRegion`] handles and last-mounted `has_pills` / displayed-session guard
/// for the session page's pinned header and bottom jump/pill overlays.
#[derive(Default)]
pub(crate) struct SessionOverlayRegions {
    header: RetainedRegion,
    jump_controls: RetainedRegion,
    last_has_pills: Cell<bool>,
    last_jump_shown_hash: Cell<u64>,
    /// One-shot `(session_id_hash, pill_tip_ver, plugin_pills_hash)` computed by `probe_pills`
    /// during a full `session_body` build and consumed by `jump_controls` on expansion so
    /// `session_composer_pills_semantic_hash` runs once per full build without caching across
    /// later isolated `CommitKind::Retained` splices.
    pending_plugin_pills: Cell<Option<(u64, u64, u64)>>,
}

/// Static slot registering per-window [`SessionOverlayRegions`] in `kernel::build`.
pub(crate) static SESSION_OVERLAY_REGIONS: Slot<SessionOverlayRegions> = Slot::new();

/// Per-window thread-local view frame state captured on full `session_body` builds and restored
/// around isolated `CommitKind::Retained` splices so multi-window runs never leak another window's
/// chrome, content width, narrow flag, or pointer capability.
#[derive(Clone, Copy)]
pub(super) struct RetainedFrameEnv {
    pub(super) chrome: WindowChrome,
    pub(super) content_w: f32,
    pub(super) narrow: bool,
    pub(super) hover_none: bool,
    pub(super) touch_controls: bool,
}

#[must_use]
struct RetainedFrameGuard {
    prev_chrome: WindowChrome,
    prev_content_w: f32,
    prev_narrow: bool,
    prev_hover_none: bool,
    prev_touch_controls: bool,
}

impl RetainedFrameEnv {
    fn enter(self) -> RetainedFrameGuard {
        let prev_chrome = replace_chrome(self.chrome);
        let prev_content_w = session_view::style::content_w();
        let prev_narrow = session_view::style::narrow();
        let prev_hover_none = session_view::style::hover_none();
        let prev_touch_controls = session_view::style::touch_controls();
        session_view::style::set_content_w(self.content_w);
        session_view::style::set_narrow(self.narrow);
        session_view::style::set_pointer(self.hover_none, self.touch_controls);
        RetainedFrameGuard {
            prev_chrome,
            prev_content_w,
            prev_narrow,
            prev_hover_none,
            prev_touch_controls,
        }
    }
}

impl Drop for RetainedFrameGuard {
    fn drop(&mut self) {
        replace_chrome(self.prev_chrome);
        session_view::style::set_content_w(self.prev_content_w);
        session_view::style::set_narrow(self.prev_narrow);
        session_view::style::set_pointer(self.prev_hover_none, self.prev_touch_controls);
    }
}

/// Snapshot passed from `session_body` when mounting the pinned `session-header-overlay`.
#[derive(Clone, Copy)]
pub(super) struct HeaderMount<'a> {
    pub(super) parked: bool,
    pub(super) target: &'a str,
    pub(super) loading: bool,
    pub(super) toggle_in_strip: bool,
    pub(super) animate_side_slot: bool,
    pub(super) env: RetainedFrameEnv,
}

/// Snapshot passed from `session_body` when mounting the pinned `session-jump-controls` overlay.
#[derive(Clone, Copy)]
pub(super) struct JumpMount<'a> {
    pub(super) parked: bool,
    pub(super) id: &'a str,
    pub(super) shown: &'a str,
    pub(super) child: bool,
    pub(super) location_missing: bool,
    pub(super) has_pills: bool,
    pub(super) plugin_pills: Option<(u64, u64)>,
    pub(super) env: RetainedFrameEnv,
}

#[inline]
fn shown_hash(shown: &str) -> u64 {
    let mut h = DefaultHasher::new();
    shown.hash(&mut h);
    h.finish().max(1)
}

#[inline]
fn route_session_id_untracked(s: &App) -> Option<&str> {
    match rune::Tracked::untracked(&s.route) {
        Route::Session { id, .. } => Some(id.as_str()),
        _ => None,
    }
}

#[inline]
fn active_route_session_id(s: &App) -> Option<&str> {
    match rune::Tracked::untracked(&s.route) {
        Route::Session { id, server }
            if crate::servers::runtime::same_peer_key(
                server,
                crate::servers::runtime::active(s),
            ) =>
        {
            Some(id.as_str())
        }
        _ => None,
    }
}

/// Captures the current window's thread-local view frame state for `session_body`'s retained
/// overlay builders.
#[inline]
pub(super) fn capture_env(content_w: f32, hover_none: bool) -> RetainedFrameEnv {
    RetainedFrameEnv {
        chrome: chrome(),
        content_w,
        narrow: session_view::style::narrow(),
        hover_none,
        touch_controls: session_view::style::touch_controls(),
    }
}

/// Clears latched jump-control mount metadata when the active session has no displayed transcript.
#[inline]
pub(super) fn clear_jump_state(s: &App) {
    if let Some(slot) = s.kernel.slots.try_untracked(&SESSION_OVERLAY_REGIONS) {
        slot.last_has_pills.set(false);
        slot.last_jump_shown_hash.set(0);
        slot.pending_plugin_pills.set(None);
    }
}

/// Returns `(has_pills, cached_plugin_pills)` for session `id` without subscribing the enclosing
/// `session_body` scope to coarse `Tracked` cells (`SHELLS`, `PILL_MENU`, `running`, `settings`,
/// `reduced_motion`, `knobs`, or `source`). When neither the capsule nor todo pill is active,
/// returns `Some((pill_tip_ver, hash))` so `build_pills` reuses the semantic hash on expansion.
pub(super) fn probe_pills(s: &App, id: &str, eligible: bool) -> (bool, Option<(u64, u64)>) {
    if !eligible {
        return (false, None);
    }
    let _paused = rune::tracked::Paused::new();
    let bg_enabled = rune::Tracked::untracked(&s.settings).background_activity
        != crate::settings::BackgroundActivity::Off;
    if bg_enabled && crate::subagents::has_capsule(s, id) {
        return (true, None);
    }
    if super::todo_pill_stamp(s, id).is_some() {
        return (true, None);
    }
    let tip_ver = crate::plugin_host::ui::tooltip::slot_version_any(s, &["pill:"]);
    let hash = crate::plugin_host::surfaces::session_composer_pills_semantic_hash(s, id, tip_ver);
    (hash != 0, Some((tip_ver, hash)))
}

fn build_header_bar(
    s: &App,
    p: &Pal,
    header_target: &str,
    loading: bool,
    toggle_in_strip: bool,
    animate_side_slot: bool,
) -> El {
    let t = rune::Tracked::untracked(&s.transcripts)
        .get(header_target)
        .filter(|_| !loading);
    // A session its server hasn't listed yet (a launch offline) is named by what its tab saved.
    let saved = s
        .session_untracked(header_target)
        .is_none()
        .then(|| {
            rune::Tracked::untracked(&s.tabs).iter().find(|tab| {
                tab.id == header_target
                    && tab.kind == crate::tabs::TabKind::Session
                    && !tab.title.is_empty()
            })
        })
        .flatten()
        .map(|tab| SessionInfo {
            id: SharedStr::from(tab.id.as_str()),
            title: Box::from(tab.title.as_str()),
            directory: intern_directory(&tab.directory),
            ..Default::default()
        });
    let header_ctx = header_plugins::context_snapshot(s, header_target, t);
    header::header_with_context(
        s,
        p,
        s.session_untracked(header_target).or(saved.as_ref()),
        t,
        toggle_in_strip,
        animate_side_slot,
        Some(header_ctx),
    )
}

/// Mounts the session identity header bar under `host` (`session-header-overlay`) inside a
/// clean `session-header-retained` [`RetainedRegion`] child (keeping `scroll_bar_hover`'s
/// `on_path` binding, pinning, paint order, fill, and `inert` on `host` so `plan_splice` never
/// rejects the retained container with `RetainedFallbackReason::UnsupportedSubtree`). Falls back
/// to an inline child when `SESSION_OVERLAY_REGIONS` is not registered (minimal unit-test hosts).
pub(super) fn mount_header(s: &App, p: &Pal, host: El, mount: HeaderMount<'_>) -> El {
    // Retained overlays follow the active route. Other panes render their own session inline.
    let Some(slot) = s.kernel.slots.try_untracked(&SESSION_OVERLAY_REGIONS).filter(|_| !mount.parked) else {
        return host.child(build_header_bar(
            s,
            p,
            mount.target,
            mount.loading,
            mount.toggle_in_strip,
            mount.animate_side_slot,
        ));
    };
    let toggle_in_strip = mount.toggle_in_strip;
    let animate_side_slot = mount.animate_side_slot;
    let env = mount.env;
    let retained = col()
        .key("session-header-retained")
        .w_full()
        .h(session_view::style::HEADER_H)
        .retained(&slot.header, move |s: &App, cx: &mut Cx<App>| {
            let pal = crate::view::WindowPalette::sync_retained(s, cx);
            let p: &Pal = &pal;
            let _env = env.enter();
            let Some(id) = route_session_id_untracked(s) else {
                return col()
                    .key("session-header-empty")
                    .w_full()
                    .h(session_view::style::HEADER_H);
            };
            let (displayed, loading) = {
                let _paused = rune::tracked::Paused::new();
                (s.displayed_session(id), s.loading_session(id))
            };
            let header_target = displayed.unwrap_or(id);
            build_header_bar(s, p, header_target, loading, toggle_in_strip, animate_side_slot)
        });
    host.child(retained)
}

fn build_pills(
    s: &App,
    p: &Pal,
    id: &str,
    child: bool,
    location_missing: bool,
    cached_plugin_pills: Option<(u64, u64)>,
) -> (usize, Vec<El>) {
    if child || location_missing {
        return (0, Vec::new());
    }
    // Pills sit outside `"session-content-{target}"` and inside their own `"session-pills-{id}"`
    // region keyed on narrow per-session stamps (no raw `SHELLS` / `running` / `settings`
    // versions) so unrelated sessions, follow-output churn, and non-todo tool calls keep
    // `session-pills-{id}` warm. Hidden when the session folder is gone (`region.tsx`).
    let palette_key = (
        p.theme,
        p.generation,
        p.dark,
        p.forced,
        p.readable,
        opencode_ui::readability::stamp(),
    );
    let locale_id = opencode_i18n::locale().id();
    let device_scale = session_view::scroller::device_scale().to_bits();
    let hover_none = session_view::style::hover_none();
    let settled_software = session_view::style::settled_software();
    let pill_tip_ver = crate::plugin_host::ui::tooltip::slot_version_any(s, &["pill:"]);
    let knobs_ref = rune::Tracked::untracked(&s.diag.knobs);
    let capsule_knobs = [
        knobs_ref
            .get(&session_view::knobs::CAPSULE_RADIUS)
            .to_bits(),
        knobs_ref.get(&session_view::knobs::CAPSULE_FILL).to_bits(),
        knobs_ref.get(&session_view::knobs::CAPSULE_RING).to_bits(),
    ];
    let bg_enabled = rune::Tracked::untracked(&s.settings).background_activity
        != crate::settings::BackgroundActivity::Off;
    let reduced_motion = *rune::Tracked::untracked(&s.appearance_state.reduced_motion);
    let sw_quiet = {
        let _paused = rune::tracked::Paused::new();
        session_view::TimelineHost::software_decorative_reduced(s)
    };
    let capsule_stamp = bg_enabled
        .then(|| super::capsule_pill_stamp(s, id))
        .flatten();
    let todo_stamp = super::todo_pill_stamp(s, id);
    let plugin_pills_hash = cached_plugin_pills
        .filter(|&(cached_tip, _)| cached_tip == pill_tip_ver)
        .map_or_else(
            || {
                crate::plugin_host::surfaces::session_composer_pills_semantic_hash(
                    s,
                    id,
                    pill_tip_ver,
                )
            },
            |(_, hash)| hash,
        );
    let native_pills_inputs = (
        (
            id,
            palette_key,
            locale_id,
            hover_none,
            settled_software,
            device_scale,
        ),
        (
            s.narrow(),
            s.layout.narrow.sm(),
            reduced_motion,
            sw_quiet,
            capsule_knobs,
        ),
        (capsule_stamp, todo_stamp),
    );
    super::pills_region(s, p, id, (native_pills_inputs, plugin_pills_hash))
}

fn build_jump_inner(
    s: &App,
    p: &Pal,
    id: &str,
    shown: &str,
    child: bool,
    location_missing: bool,
    cached_plugin_pills: Option<(u64, u64)>,
) -> El {
    let (pill_count, pill_list) =
        build_pills(s, p, id, child, location_missing, cached_plugin_pills);
    let (jump_lane, jump_overlay) =
        session_view::jump::controls_counted(s, p, shown, pill_count, pill_list);
    col()
        .key("session-jump-controls-inner")
        .w_full()
        .h_full()
        .child(jump_lane)
        .children(jump_overlay)
}

/// Mounts the transparent pinned `"session-jump-controls"` sibling wrapper (hosting
/// `"jump-lane"` with `"session-pills-{id}"` and any `"jump-centre"` / `"jump-dock-tab"` overlay)
/// inside its dedicated [`RetainedRegion`]. Because the wrapper carries no fill, clip, or hit
/// handlers, empty space passes pointer events straight through to the timeline underneath.
pub(super) fn mount_jump_controls(s: &App, p: &Pal, mount: JumpMount<'_>) -> El {
    let host = col()
        .key("session-jump-controls")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0));
    let Some(slot) = s.kernel.slots.try_untracked(&SESSION_OVERLAY_REGIONS).filter(|_| !mount.parked) else {
        return host.child(build_jump_inner(
            s,
            p,
            mount.id,
            mount.shown,
            mount.child,
            mount.location_missing,
            mount.plugin_pills,
        ));
    };
    slot.last_has_pills.set(mount.has_pills);
    slot.last_jump_shown_hash.set(shown_hash(mount.shown));
    slot.pending_plugin_pills.set(
        mount
            .plugin_pills
            .map(|(tip, hash)| (shown_hash(mount.id), tip, hash)),
    );
    let child = mount.child;
    let location_missing = mount.location_missing;
    let env = mount.env;
    host.retained(&slot.jump_controls, move |s: &App, cx: &mut Cx<App>| {
        let pending = s
            .kernel
            .slots
            .try_untracked(&SESSION_OVERLAY_REGIONS)
            .and_then(|slot| slot.pending_plugin_pills.take());
        let pal = crate::view::WindowPalette::sync_retained(s, cx);
        let p: &Pal = &pal;
        let _env = env.enter();
        let Some(id) = route_session_id_untracked(s) else {
            return col().key("session-jump-controls-inner").w_full().h_full();
        };
        let displayed = {
            let _paused = rune::tracked::Paused::new();
            s.displayed_session(id)
        };
        let Some(shown) = displayed else {
            return col().key("session-jump-controls-inner").w_full().h_full();
        };
        let cached_plugin_pills = pending
            .filter(|&(cached_id, _, _)| cached_id == shown_hash(id))
            .map(|(_, tip, hash)| (tip, hash));
        build_jump_inner(
            s,
            p,
            id,
            shown,
            child,
            location_missing,
            cached_plugin_pills,
        )
    })
}

/// Routes a usage-only refresh (such as `session.usage.updated`) through the mounted
/// `session-header-overlay` [`RetainedRegion`] when the active wide `Route::Session` owns it and
/// neither native header popover (`context` / `details`) is open. Returns `true` when the caller
/// can skip a full root `view::app()` rebuild (`CommitKind::Retained`).
pub(crate) fn invalidate_session_header(s: &App, tx: &mut Tx) -> bool {
    let Some(slot) = s.kernel.slots.try_untracked(&SESSION_OVERLAY_REGIONS) else {
        return false;
    };
    if !slot.header.is_mounted()
        || s.settings_open()
        || crate::plugin_host::aux_windows::has_open(s)
        || active_route_session_id(s).is_none()
    {
        return false;
    }
    let plugins = rune::Tracked::untracked(&s.plugins);
    if plugins.overlay.popover_open("context", "usage")
        || plugins.overlay.popover_open("details", "main")
    {
        return false;
    }
    tx.invalidate_region(slot.header.token());
    true
}

/// Routes a pill-only refresh (such as steady `subagents.shells` capsule count updates while the
/// activity popover is closed) through the mounted `session-jump-controls` [`RetainedRegion`].
///
/// Returns `false` whenever `has_pills` flips (`false <-> true`), the region is unmounted, or the
/// displayed session changed, so the caller falls back to a full rebuild and updates
/// `session-content-{target}`'s `jump::lane(has_pills)` bottom clearance.
pub(crate) fn invalidate_session_jump_controls(s: &App, tx: &mut Tx) -> bool {
    let Some(slot) = s.kernel.slots.try_untracked(&SESSION_OVERLAY_REGIONS) else {
        return false;
    };
    if !slot.jump_controls.is_mounted() || s.settings_open() {
        return false;
    }
    let Some(id) = active_route_session_id(s) else {
        return false;
    };
    let (displayed, child, location_missing) = {
        let _paused = rune::tracked::Paused::new();
        (
            s.displayed_session(id),
            s.session_untracked(id).is_some_and(|i| i.parent.is_some()),
            crate::location_missing::replaces_composer(s),
        )
    };
    let Some(shown) = displayed else {
        return false;
    };
    if slot.last_jump_shown_hash.get() != shown_hash(shown) {
        return false;
    }
    if child || location_missing || probe_pills(s, id, true).0 != slot.last_has_pills.get() {
        return false;
    }
    tx.invalidate_region(slot.jump_controls.token());
    true
}

/// Routes a `jump-latest` visibility flip (without `at_end` or outer timeline changes) for
/// displayed session `shown` directly into the mounted `session-jump-controls` [`RetainedRegion`]
/// from scroll observers that do not carry a [`Tx`].
pub(crate) fn invalidate_session_jump_controls_for(s: &App, shown: &str) -> bool {
    let Some(slot) = s.kernel.slots.try_untracked(&SESSION_OVERLAY_REGIONS) else {
        return false;
    };
    if !slot.jump_controls.is_mounted()
        || s.settings_open()
        || slot.last_jump_shown_hash.get() != shown_hash(shown)
    {
        return false;
    }
    slot.jump_controls.invalidate()
}

/// Holds the dock's height while the composer floats over the full panel.
pub(super) fn composer_flight_gap() -> El {
    let gap_h = rune::memo::layout_with("composer-dock", |r| r[3].max(0.0))
        .filter(|h| h.is_finite())
        .unwrap_or(0.0);
    el().key("composer-flight-gap")
        .transition(rune::Transition::none())
        .w_full()
        .h(gap_h)
        .inert()
        .a11y_hidden()
}
