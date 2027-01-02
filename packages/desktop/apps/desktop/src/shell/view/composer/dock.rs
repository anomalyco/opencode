//! Cached `"composer-dock"` region and `"composer-body"` memo extracted from
//! `shell/view/composer.rs`.
//!
//! Keeps `&*s.route` reads out of `region_with("composer-dock", ...)` by feeding all visible
//! per-session composer dependencies (including routed server/session/draft identity and any
//! active dock request identity) into `composer_dock_hash` and `composer_body_hash`.

use std::cell::Cell;
use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kernel::Slot;
use opencode_ui::virtual_key::{with_prefixed_key, with_stack_key_parts};
use rune::{El, RetainedRegion, Transition, col};

/// Per-window isolated [`RetainedRegion`] handles for the session composer, draft composer, and
/// active sidebar draft row (so first-line draft edits splice both composer and sidebar).
#[derive(Default)]
pub(crate) struct ComposerEditorRegion {
    pub(crate) region: RetainedRegion,
    pub(crate) submit_region: RetainedRegion,
    pub(crate) last_chrome_stamp: Cell<Option<u64>>,
    pub(crate) last_submit_flags: Cell<Option<(bool, bool)>>,
    pub(crate) last_multiline_fade: Cell<bool>,
    pub(crate) draft_region: RetainedRegion,
    pub(crate) draft_submit_region: RetainedRegion,
    pub(crate) last_draft_chrome_stamp: Cell<Option<u64>>,
    pub(crate) last_draft_submit_flags: Cell<Option<(bool, bool)>>,
    pub(crate) last_draft_multiline_fade: Cell<bool>,
    pub(crate) last_draft_title_hash: Cell<Option<u64>>,
    pub(crate) sidebar_draft_region: RetainedRegion,
}

pub(crate) static COMPOSER_EDITOR_REGION: Slot<ComposerEditorRegion> = Slot::new();
use session_view::composer::ComposerHost as _;

use crate::palette::Pal;
use crate::pickers::PickerHost as _;
use crate::{App, Route};

/// Narrow stamp for untracked `SessionInfo` reads performed by `DockHost` (`dock_parent`,
/// `dock_session_label`, and `pending_for` family lineage) while permission/question requests
/// are pending. Returns `0` immediately when no pending requests exist, replacing coarse
/// `sessions_structural_version` across all loaded sessions.
fn pending_requests_stamp(s: &App) -> u64 {
    let pending = rune::Tracked::untracked(&s.pending);
    let requests = rune::Tracked::untracked(&s.requests);
    if pending.is_empty() && requests.is_empty() {
        return 0;
    }
    let perm_sent = s
        .kernel
        .slots
        .untracked(&crate::permission::PERMISSION_SENT)
        .for_server(s.checkout.active_untracked());
    let mut h = DefaultHasher::new();
    (
        1u8,
        rune::Tracked::id(&s.pending),
        rune::Tracked::version(&s.pending),
        rune::Tracked::id(&s.requests),
        rune::Tracked::version(&s.requests),
        s.kernel.slots.cell_id(&crate::permission::PERMISSION_SENT),
        s.kernel.slots.version(&crate::permission::PERMISSION_SENT),
        crate::session_cost::sessions_lineage_version(s),
        s.auto_accepting(),
    )
        .hash(&mut h);
    for p in pending {
        let sid = p.session();
        let pid = p.id();
        let info = s.session_untracked(sid);
        (
            pid,
            sid,
            s.auto_accepts(sid),
            perm_sent.busy(pid),
            info.and_then(|i| i.parent.as_deref()),
            info.map(|i| &*i.title),
            info.map(|i| i.agent.as_str()),
        )
            .hash(&mut h);
        match p {
            opencode_kit::model::Pending::Permission {
                action,
                resources,
                message,
                input,
                can_save,
                required,
                ..
            } => {
                (
                    0u8,
                    action.as_str(),
                    resources.as_slice(),
                    message.as_str(),
                    input,
                    *can_save,
                    *required,
                )
                    .hash(&mut h);
            }
            opencode_kit::model::Pending::Form {
                directory,
                title,
                fields,
                ..
            } => {
                (
                    1u8,
                    directory.as_deref(),
                    title.as_str(),
                    fields.len(),
                )
                    .hash(&mut h);
            }
        }
    }
    if !requests.is_empty() {
        let mut req_sum = 0u64;
        for (sid, _) in requests {
            let mut rh = DefaultHasher::new();
            let info = s.session_untracked(sid);
            (
                sid.as_str(),
                info.and_then(|i| i.parent.as_deref()),
                info.map(|i| &*i.title),
                info.map(|i| i.agent.as_str()),
            )
                .hash(&mut rh);
            req_sum = req_sum.wrapping_add(rh.finish());
        }
        req_sum.hash(&mut h);
    }
    h.finish()
}

/// Compact untracked badge stamp `(free, budget_left_bits)` for `(provider, model_id)` via
/// binary-search `SharedModels::find_key` and stack-buffered `with_colon_key`, avoiding per-frame
/// linear catalog scans and translated badge `String` formatting.
fn model_badge_stamp_for(
    s: &App,
    provider: &str,
    model_id: &str,
) -> Option<(bool, Option<u64>)> {
    if model_id.is_empty() {
        return None;
    }
    super::super::header::plugins::with_colon_key(provider, model_id, |key| {
        let model = s.composer_ext.pickers.catalog_untracked().models.find_key(key)?;
        let left = (!model.free())
            .then(|| s.model_budget_left(key).map(f64::to_bits))
            .flatten();
        Some((model.free(), left))
    })
}

/// Compact untracked stamp `(model_key_hash, budget_left_bits, free)` for the currently selected
/// model so `composer-dock`, `session`, and `draft` stay live on budget badge changes without
/// subscribing to coarse `Tracked<PluginHost>` or formatting translated badge strings per frame.
pub(in crate::shell::view) fn selected_model_badge(s: &App) -> Option<(u64, Option<u64>, bool)> {
    if s.picker_model_presets() {
        return None;
    }
    s.with_selection(|_, provider, id, _| {
        if id.is_empty() {
            return None;
        }
        super::super::header::plugins::with_colon_key(provider, id, |key| {
            let free = s.composer_ext.pickers.catalog_untracked().models.find_key(key)?.free();
            let left = (!free).then(|| s.model_budget_left(key).map(f64::to_bits)).flatten();
            let mut h = DefaultHasher::new();
            key.hash(&mut h);
            Some((h.finish(), left, free))
        })
    })
}

/// Zero-allocation lookup of the active draft-to-session launch token for `draft_region` and
/// `composer_dock_hash`, returning `Some(draft_id)` only on `Route::Draft(draft_id)` or a
/// `Route::Session` promoted directly from `Route::Draft(draft_id)` on this window (and
/// skipping `Direction::Rtl` where `matched_crop` anchors cropped children to physical `x = 0`).
pub(in crate::shell::view) fn composer_launch_token(s: &App) -> Option<&str> {
    if !session_view::TimelineHost::smooth_timeline(s)
        || opencode_i18n::direction() == opencode_i18n::Direction::Rtl
    {
        return None;
    }
    match rune::Tracked::untracked(&s.route) {
        Route::Draft(draft) => Some(draft.as_str()),
        Route::Session { id, server } if server == crate::servers::runtime::active(s) => {
            rune::Tracked::untracked(&s.queue.starts).launch_token(id)
        }
        _ => None,
    }
}

/// Allocation-free hash of the draft title (`crate::tabs::draft_title` / `inbox::drafts`) derived
/// from `s.composer`'s first non-empty line, so `composer_on_change` invalidates the visible
/// sidebar draft region (or falls back to a full rebuild when unmounted) whenever the title changes.
pub(in crate::shell::view) fn draft_title_hash(s: &App) -> u64 {
    let text = rune::Tracked::untracked(&s.composer).text.as_str();
    let first = text
        .split(opencode_ui::style::is_line_break)
        .map(str::trim)
        .find(|l| !l.is_empty());
    let mut h = DefaultHasher::new();
    first.is_some().hash(&mut h);
    if let Some(line) = first {
        for word in line.split_whitespace() {
            word.hash(&mut h);
        }
    }
    h.finish()
}

/// Records `draft_title_hash(s)` when the active draft's retained sidebar row renders, so
/// `composer_on_change` catches edits that revert to an earlier title (such as backspace) while
/// skipping redundant sidebar invalidations when the collapsed first line is unchanged.
pub(crate) fn note_draft_title_rendered(s: &App, draft_id: &str) {
    if matches!(rune::Tracked::untracked(&s.route), Route::Draft(id) if id == draft_id)
        && let Some(slot) = s.kernel.slots.try_untracked(&COMPOSER_EDITOR_REGION)
    {
        slot.last_draft_title_hash.set(Some(draft_title_hash(s)));
    }
}

/// Outer structural chrome stamp for `s.composer`: tracks only flags that affect outer chrome
/// (`composing`, `focused`, `has_pills`, `has_newline`). Submit readiness (`empty`, `blank`) is
/// tracked separately so idle `submit-host` flips splice without rebuilding `"composer-body"`.
pub(in crate::shell::view) fn composer_chrome_stamp_hash(s: &App) -> u64 {
    let id = rune::Tracked::id(&s.composer);
    let e = rune::Tracked::untracked(&s.composer);
    let (composing, focused) = (e.is_composing(), e.focused);
    let (has_pills, has_newline) = (e.pills().next().is_some(), e.text.contains('\n'));
    let mut h = DefaultHasher::new();
    (id, composing, focused, has_pills, has_newline).hash(&mut h);
    h.finish()
}

/// O(1)-when-empty stamp for composer attachments, uploads, quotes, and context selections.
/// Returns `0` when all are empty so clean tabs hash identically.
fn composer_attachments_stamp(s: &App) -> u64 {
    let queue_cell = s.composer_ext.attach.queue_tracked();
    let attach = rune::Tracked::untracked(queue_cell);
    let server = s.checkout.active_untracked();
    let draft = match rune::Tracked::untracked(&s.route) {
        Route::Session { id, .. } | Route::Draft(id) => Some(id.as_str()),
        Route::Home | Route::Automations => None,
    };
    let mut scoped_uploads = attach.upload_cards_for(server, draft).peekable();
    let has_own_attach = !attach.files.is_empty() || !attach.paths.is_empty() || !attach.context.is_empty();
    let quote_any = s.kernel.slots.untracked(&crate::quote::QUOTE).any();
    let app_ctx = crate::surfaces::mcp_apps::context_stamp(s);
    if !has_own_attach && scoped_uploads.peek().is_none() && !quote_any && app_ctx == 0 {
        return 0;
    }
    let mut h = DefaultHasher::new();
    (1u8, has_own_attach).hash(&mut h);
    if has_own_attach {
        (
            rune::Tracked::id(queue_cell),
            rune::Tracked::version(queue_cell),
            rune::Tracked::id(&s.composer_ext.attach.store),
            rune::Tracked::version(&s.composer_ext.attach.store),
        )
            .hash(&mut h);
    }
    // A file-only send in another tab advances the window's next card match.
    // A warm composer must rebuild its source even when the draft itself is unchanged.
    if !attach.files.is_empty() || !attach.paths.is_empty() {
        s.kernel.slots.untracked(&crate::queue::QUEUE_OPS).card.generation().hash(&mut h);
    }
    let mut upload_count = 0usize;
    for u in scoped_uploads {
        upload_count += 1;
        (u.id.as_str(), u.percent()).hash(&mut h);
    }
    upload_count.hash(&mut h);
    if quote_any {
        (true, s.kernel.slots.version(&crate::quote::QUOTE)).hash(&mut h);
    }
    app_ctx.hash(&mut h);
    h.finish()
}

pub(super) fn dictation_stamp(s: &App) -> u64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        s.kernel.slots.version(&crate::dictation::DICTATION)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = s;
        0
    }
}

/// Precomputed dock inputs threaded from [`composer_dock_hash`] into [`composer_dock_with`] so
/// `"composer-body"` inputs and route-gated dock predicates are evaluated once per keystroke
/// instead of twice.
#[derive(Clone, Copy, Hash)]
struct ActiveDockStamp {
    /// Identifies `(route_server, checkout_server, route_session, kind, request_id, request_session)`
    /// so different sessions, servers, or request/form IDs never share a retained dock region.
    region: u64,
    /// Extends `region` with the active question's tab/check/fold state for `composer-body` inputs
    /// without remounting the region when stepping within the same form.
    state: u64,
}

/// O(1)-when-empty untracked fingerprint of the winning dock request for the routed session,
/// using `App::dock_request` so `question > permission` precedence matches `dock::face`.
fn active_dock_stamp(s: &App, pending_stamp: u64) -> Option<ActiveDockStamp> {
    if pending_stamp == 0 {
        return None;
    }
    let (route_server, route_session) = match rune::Tracked::untracked(&s.route) {
        Route::Session { server, id } => (server.as_str(), id.as_str()),
        _ => return None,
    };
    let checkout_server = s.checkout.active_untracked().as_str();
    let _paused = rune::tracked::Paused::new();
    let req = s.dock_request()?;
    let (kind, req_id, req_session, q_step) = match req {
        opencode_kit::model::Pending::Form { id, session, .. } => {
            let q = s.kernel.slots.untracked(&crate::question::QUESTION);
            let step = q.state.for_form(id).map(|a| (q.tab, a.checked, q.is_minimized(id)));
            let wrap = (
                rune::Tracked::untracked(&s.settings).wrap_code_blocks,
                with_prefixed_key("q-", id, |k| session_view::TimelineHost::code_wrap_row_info(s, k)),
                session_view::copied::stamp(s),
            );
            (1u8, id.as_str(), session.as_str(), Some((step, wrap, { let subs = rune::spell::system_substitution_prefs(); (subs.smart_period, subs.text_replacement) })))
        }
        opencode_kit::model::Pending::Permission { id, session, .. } => {
            (3u8, id.as_str(), session.as_str(), None)
        }
    };
    let mut rh = DefaultHasher::new();
    (route_server, checkout_server, route_session, kind, req_id, req_session).hash(&mut rh);
    let region = rh.finish();
    let mut sh = DefaultHasher::new();
    (region, q_step).hash(&mut sh);
    if let opencode_kit::model::Pending::Permission { .. } = req {
        s.kernel.slots.untracked(&crate::question::QUESTION).permission.expanded().hash(&mut sh);
    }
    Some(ActiveDockStamp { region, state: sh.finish() })
}

#[derive(Clone, Copy, Hash)]
pub(in crate::shell::view) struct ComposerDockStamp {
    dock_hash: u64,
    above_hash: u64,
    before_hash: u64,
    queue_stamp: u64,
    surfaces_ver: u64,
    status_hash: u64,
    is_child: bool,
    is_closed: bool,
    missing: bool,
    free_limited: bool,
    has_go_limit: bool,
    has_queue: bool,
    active_dock_region: Option<u64>,
    body_hash: Option<u64>,
    chrome_stamp: Option<u64>,
}

/// Complete visual input hash for `"composer-body"` (`composer(s, p)`), covering every visible
/// per-session and global dependency without reading `&*s.route` directly inside the region.
fn composer_body_hash(
    s: &App,
    p: &Pal,
    pending_stamp: u64,
    active_dock: Option<ActiveDockStamp>,
    chrome_stamp: u64,
    has_queue_rows: bool,
) -> u64 {
    let route = rune::Tracked::untracked(&s.route);
    let checkout_server = s.checkout.active_untracked().as_str();
    let (route_kind, route_server, route_id, is_session_route, session_id) = match route {
        Route::Session { server, id } => (1u8, server.as_str(), id.as_str(), true, Some(id.as_str())),
        Route::Draft(id) => (2u8, checkout_server, id.as_str(), false, None),
        Route::Home => (3u8, checkout_server, "", false, None),
        Route::Automations => (4u8, checkout_server, "", false, None),
    };
    let busy = session_id.is_some_and(|id| s.busy(id));
    let editing = session_id.is_some_and(|id| super::queue_editing_for_session(s, id));
    let has_queued = session_id
        .is_some_and(|id| s.inbox_for(id).is_some_and(|i| i.queued().next().is_some()));
    // Native desktop never uses the touch composer dock (`packages/app/src/composer/editor/editor.tsx:121-124`).
    let touch = cfg!(target_arch = "wasm32") && session_view::style::touch_controls();
    let touch_server_ver = touch.then(|| (crate::servers::runtime::version(), crate::servers::health::version()));
    let kb = opencode_ui::style::keyboard_inset();
    let kb_bits = if kb > 0.0 { kb.to_bits() } else { 0 };
    let presets = s.picker_model_presets();
    let (selection_stamp, badge_stamp) = s.with_selection(|agent, provider, id, variant| {
        let mut sh = DefaultHasher::new();
        (id, provider, variant, agent).hash(&mut sh);
        (sh.finish(), (!presets).then(|| model_badge_stamp_for(s, provider, id)).flatten())
    });
    let ghost_ver = crate::plugin_host::services::composer_state::ghost_version(s);
    let ghost_active = (ghost_ver != 0)
        .then(|| crate::plugin_host::services::composer_state::active_ghost_text(s));
    let add_menu = s.kernel.slots.untracked(&crate::add_menu::ADD_MENU);
    let shell_mode = add_menu.shell();
    let add_menu_open = add_menu.open();
    let held_height_bits = s
        .kernel
        .slots
        .untracked(&crate::suggestions::SUGGEST)
        .state
        .held_height()
        .map(f32::to_bits);
    let assistive = session_view::TimelineHost::assistive(s);
    let active_popup = (assistive && !shell_mode)
        .then(|| s.composer_active_popup())
        .flatten();
    let active_option = assistive.then(|| s.composer_active_option());
    let mut h = DefaultHasher::new();
    (
        (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp(), opencode_ui::glass::stamp()),
        opencode_i18n::locale().id(),
        session_view::style::dock_w().to_bits(),
        (touch, session_view::style::hover_none(), session_view::style::settled_software(), touch_server_ver, kb_bits),
        (s.narrow(), s.layout.narrow.sm(), opencode_ui::style::a11y_active()),
        session_view::scroller::device_scale().to_bits(),
        crate::keymap::overrides::version(),
        (crate::speech::listening(s), dictation_stamp(s), s.settings.spellcheck),
    )
        .hash(&mut h);
    (
        (
            route_kind,
            route_server,
            checkout_server,
            (active_dock.is_some()
                || crate::plugin_host::has_slot(s, opencode_plugin_spec::SlotName::ComposerToolbar))
                .then_some(route_id),
            is_session_route,
            busy,
            has_queued,
            has_queue_rows,
            editing,
            shell_mode,
            add_menu_open,
            held_height_bits,
        ),
        (
            *s.kernel.slots.untracked(&crate::attachments::SHIFT_HELD),
            *s.kernel.slots.untracked(&crate::attachments::ALT_HELD),
            crate::mentions::MentionsHost::mention_active(s),
            active_popup,
            active_option,
        ),
        (
            chrome_stamp,
            super::composer_body_submit_flags(s, is_session_route, busy || editing || shell_mode || touch),
            (composer_launch_token(s), super::composer_focus_flight_id(s)),
            composer_attachments_stamp(s),
            ghost_ver,
            ghost_active,
        ),
        (
            s.kernel.slots.cell_id(&crate::question::QUESTION),
            s.kernel.slots.version(&crate::question::QUESTION),
            s.kernel.slots.cell_id(&crate::permission::PERMISSION_SENT),
            s.kernel.slots.version(&crate::permission::PERMISSION_SENT),
            pending_stamp,
            active_dock.map(|d| d.state),
            std::mem::discriminant(&s.settings.follow_up),
        ),
        (
            selection_stamp,
            s.picker_show_agent(),
            presets,
            badge_stamp,
            rune::Tracked::id(&s.composer_ext.pickers.catalog),
            rune::Tracked::version(&s.composer_ext.pickers.catalog),
            rune::Tracked::version(&s.popup),
        ),
    )
        .hash(&mut h);
    h.finish()
}

/// Complete visual input hash for the `Route::Draft` composer body, pairing
/// [`composer_chrome_stamp_hash`] and [`pending_requests_stamp`] with [`composer_body_hash`] so
/// launch flights, attachments, model/agent selection, and composer controls invalidate the
/// draft region while plain character edits hit cache.
pub(in crate::shell::view) fn composer_draft_body_hash(s: &App, p: &Pal) -> u64 {
    composer_body_hash(s, p, pending_requests_stamp(s), None, composer_chrome_stamp_hash(s), false)
}

/// Counts visible queued rows without building `Vec<Row>` when `!busy()` and `due().is_none()`.
fn queue_row_count(s: &App, id: &str) -> usize {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if crate::queue::split::ready_module(s).is_none() {
        return crate::send_failed::split::rows(s, id).len();
    }
    let inbox = s.inboxes.get(id);
    match s.kernel.slots.get(&crate::queue::QUEUE_OPS).for_server(s.checkout.active_untracked()).get(id) {
        Some(q) if q.busy() || q.due().is_some() => crate::queue::rows(s, id).len(),
        _ => inbox.map_or(0, |i| i.queued().count()),
    }
}

/// Precomputed untracked inputs for `composer-dock`, shared with the enclosing `session` page
/// region so global edge-slot updates (4 Hz `window.bottom` / `window.right`) reuse the whole
/// session subtree without double-hashing `composer_surfaces_version`.
pub(in crate::shell::view) fn composer_dock_hash(
    s: &App,
    p: &Pal,
    composer_surfaces_ver: u64,
    known_session_chrome: Option<(&str, u64)>,
) -> ComposerDockStamp {
    let checkout_server = s.checkout.active_untracked().as_str();
    let (route_server, session_id, is_child, is_closed) = match rune::Tracked::untracked(&s.route) {
        Route::Session { server, id } => {
            let info = s.session_untracked(id);
            (server.as_str(), Some(id.as_str()), info.is_some_and(|i| i.parent.is_some()), info.is_some_and(|i| i.closed))
        }
        _ => (checkout_server, None, false, false),
    };
    let missing = !is_closed && crate::location_missing::replaces_composer(s);
    let free_limited = !is_closed && !missing && crate::free_limit::shown(s);
    let session_chrome = (is_child || is_closed || missing).then(|| {
        session_id.map(|id| known_session_chrome.filter(|(k, _)| *k == id).map_or_else(|| super::super::session::session_chrome_stamp(s, id), |(_, v)| v))
    }).flatten();
    let queue_key = (!is_closed && !missing).then(|| {
        session_id.and_then(|id| { let c = queue_row_count(s, id); (c > 0).then(|| (route_server, checkout_server, id, c, s.busy(id))) })
    }).flatten();
    let pending_stamp = pending_requests_stamp(s);
    let active_dock = active_dock_stamp(s, pending_stamp);
    let chrome_stamp = (!is_closed && !missing).then(|| composer_chrome_stamp_hash(s));
    let body_hash = chrome_stamp.map(|cs| composer_body_hash(s, p, pending_stamp, active_dock, cs, queue_key.is_some()));
    // `composer_body_hash` already reads and hashes `selected.model`, `presets`, and
    // `model_badge_stamp_for`, so skip the duplicate `selected_model_badge` lookup when present.
    let selected_badge = (!is_closed && body_hash.is_none()).then(|| selected_model_badge(s));
    let pal_key = (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp(), opencode_ui::glass::stamp());
    let locale_id = opencode_i18n::locale().id();
    let dock_w_bits = session_view::style::dock_w().to_bits();
    let go_stamp = (!is_closed && !missing).then(|| crate::go_limit::dock_stamp(s)).flatten();
    let has_go_limit = go_stamp.is_some();
    let has_queue = queue_key.is_some();
    let queue_stamp = if !is_closed && !missing {
        let mut qh = DefaultHasher::new();
        (pal_key, locale_id, dock_w_bits, queue_key, crate::keymap::overrides::version()).hash(&mut qh);
        qh.finish()
    } else { 0 };
    let status_hash = if is_child {
        let mut sh = DefaultHasher::new();
        let cat = &s.composer_ext.pickers.catalog;
        (pal_key, locale_id, dock_w_bits, route_server, checkout_server, session_id, session_chrome, crate::subagents::reply::shows_esc_keycap(s), session_view::style::settled_software(), rune::Tracked::id(cat), rune::Tracked::version(cat)).hash(&mut sh);
        sh.finish()
    } else { 0 };
    let above_hash = (has_go_limit || free_limited).then(|| {
        let mut ah = DefaultHasher::new();
        (pal_key, locale_id, dock_w_bits, route_server, checkout_server, go_stamp, free_limited).hash(&mut ah);
        ah.finish()
    }).unwrap_or(0);
    let before_slots_ver = if !is_closed && !missing {
        crate::plugin_host::ui::slots::slot_surfaces_version(s, opencode_plugin_spec::SlotName::ComposerBefore)
    } else { 0 };
    let before_hash = (before_slots_ver != 0).then(|| {
        let mut bh = DefaultHasher::new();
        let dir = match rune::Tracked::untracked(&s.route) { Route::Session { server, id } => s.route_session_dir(server, id), _ => None };
        let non_sess = session_id.is_none().then(|| (rune::Tracked::version(&s.route), rune::Tracked::version(&s.tabs), s.checkout.version(), crate::servers::runtime::version()));
        (pal_key, dock_w_bits, session_view::scroller::device_scale().to_bits(), (session_view::style::hover_none(), session_view::style::touch_controls()), before_slots_ver, route_server, checkout_server, session_id, dir, non_sess).hash(&mut bh);
        bh.finish().max(1)
    }).unwrap_or(0);
    let inputs = (
        pal_key,
        locale_id,
        dock_w_bits,
        composer_surfaces_ver,
        (route_server, checkout_server, session_id, is_child, is_closed, missing, free_limited, session_chrome, queue_key, body_hash),
        (status_hash, go_stamp, pending_stamp, active_dock.map(|d| d.state), selected_badge, before_hash),
    );
    let mut h = DefaultHasher::new();
    inputs.hash(&mut h);
    ComposerDockStamp {
        dock_hash: h.finish(),
        above_hash,
        before_hash,
        queue_stamp,
        surfaces_ver: composer_surfaces_ver,
        status_hash,
        is_child,
        is_closed,
        missing,
        free_limited,
        has_go_limit,
        has_queue,
        active_dock_region: active_dock.map(|d| d.region),
        body_hash,
        chrome_stamp,
    }
}

pub(crate) fn composer_dock(s: &App, p: &Pal) -> El {
    let stamp = composer_dock_hash(
        s,
        p,
        crate::plugin_host::composer_surfaces_version(s),
        None,
    );
    composer_dock_with(s, p, stamp)
}

fn hex_u64(dh: u64, buf: &mut [u8; 16]) -> &str {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for (i, byte) in buf.iter_mut().enumerate() { *byte = HEX[((dh >> (60 - i * 4)) & 0xf) as usize]; }
    std::str::from_utf8(buf).unwrap_or_default()
}

pub(in crate::shell::view) fn composer_dock_with(
    s: &App,
    p: &Pal,
    stamp: ComposerDockStamp,
) -> El {
    let ComposerDockStamp {
        dock_hash,
        above_hash,
        before_hash,
        queue_stamp,
        surfaces_ver,
        status_hash,
        is_child,
        is_closed,
        missing,
        free_limited,
        has_go_limit,
        has_queue,
        active_dock_region,
        body_hash,
        chrome_stamp,
    } = stamp;
    super::record_session_chrome_stamp(s, chrome_stamp);
    let target = match rune::Tracked::untracked(&s.route) {
        Route::Session { id, .. } | Route::Draft(id) => id.as_str(),
        _ => "none",
    };
    // Keep the outer `"composer-dock"` spine tab-invariant (matching `"draft-composer"` in
    // `draft.rs`) instead of wrapping the shared `RetainedRegion` inside a per-tab
    // `region_with("composer-dock-{target}", ...)`. That preserves layout lookups on
    // `"composer-dock"`, keeps `"composer-dock/queue-room"` adjacent for `grow_visible_tail_from`,
    // isolates reusable above-composer regions from `has_retained`, and keeps `"prompt"` at one
    // fixed node path across session tab switches (avoiding `MountNewPath` and moved-focus churn
    // while `expand_retained` and `input_needs_sync` still reflect swapped draft text).
    let dock = col()
        .key("composer-dock")
        .transition(Transition::none())
        .w_full().shrink().min_h(0.0)
        .items_center()
        .px(super::super::DOCK_SIDE)
        .pb(super::super::DOCK_SIDE);
    // Closed Code Mode workers are read-only: show only any active request dock (mb-2) above `SubagentBar`.
    if is_closed && let Route::Session { id, .. } = rune::Tracked::untracked(&s.route) {
        let render_epoch = s.kernel.slots.try_untracked(&crate::question::QUESTION).map_or(0, |d| d.prepare_region(active_dock_region));
        let build = |k: &str| rune::region_with(k, (dock_hash, true, render_epoch), || {
            let req_dock = session_view::composer::request_dock(s, p).map(|el| el.mb(8.0));
            if let Some(d) = s.kernel.slots.try_untracked(&crate::question::QUESTION) { d.mark_region_built(active_dock_region); }
            col().transition(Transition::none()).w_full().center().children(req_dock).children(crate::subagents::reply::status_line(s, p, id))
        });
        let child = match active_dock_region {
            None => with_prefixed_key("composer-child-closed-", id, build),
            Some(dh) => { let mut hex = [0u8; 16]; with_stack_key_parts(&["composer-child-closed-", id.as_str(), "-", hex_u64(dh, &mut hex)], build) }
        };
        return dock.child(child);
    }
    // Open subagent sessions keep `SubagentBar` right above the composer, outside the retained editor.
    let status = match rune::Tracked::untracked(&s.route) {
        Route::Session { id, .. } if is_child => Some(with_prefixed_key("composer-child-", id, |k| {
            rune::region_with(k, status_hash, || col().transition(Transition::none()).w_full().center().children(crate::subagents::reply::status_line(s, p, id)))
        })),
        _ => None,
    };
    // A session whose folder is gone shows its card in the composer's place, and nothing
    // over it (`region.tsx`: `above` hides while `missing()`).
    let queue = match rune::Tracked::untracked(&s.route) {
        Route::Session { id, .. } if !missing => Some(rune::region_with("queue-room", queue_stamp, || {
            col()
                .transition(Transition::none())
                .w_full()
                .items_center()
                .child(crate::queue::panel(s, p, id, has_queue && s.busy(id)))
        })),
        _ => None,
    };
    let above = (has_go_limit || free_limited).then(|| {
        with_prefixed_key("composer-above-", target, |above_key| {
            rune::region_with(above_key, above_hash, || {
                let go_tray = match rune::Tracked::untracked(&s.route) {
                    Route::Session { id, .. } if has_go_limit => crate::go_limit::tray(s, p, id),
                    _ => None,
                };
                col()
                    .transition(Transition::none())
                    .w_full()
                    .center()
                    .children(go_tray)
                    .children(free_limited.then(|| crate::free_limit::panel(p).mb(8.0)))
            })
        })
    });
    let plugin_before = (!missing && before_hash != 0).then(|| {
        rune::region_with("plugin-composer-before", before_hash, || {
            let before = crate::plugin_host::composer_before_slots(s, p, false);
            if before.is_empty() { return col().transition(Transition::none()); }
            col().w_full().max_w(session_view::style::dock_w()).mb(8.0).gap(6.0).children(before)
        })
    });
    let body = if missing {
        if let Some(d) = s.kernel.slots.try_untracked(&crate::question::QUESTION) { d.clear_rendered(); }
        with_prefixed_key("composer-missing-", target, |miss_key| {
            rune::region_with(miss_key, (dock_hash, true), || {
                col().transition(Transition::none()).w_full().center().child(crate::location_missing::panel(s, p))
            })
        })
    } else {
        // Plain composer stays on `"composer-body"`; active docks use a per-(session, server,
        // request) region key so Rune never reuses retained dock elements or handlers across tabs.
        let render_epoch = s.kernel.slots.try_untracked(&crate::question::QUESTION).map_or(0, |d| d.prepare_region(active_dock_region));
        let build_body = |body_key: &str| {
            if let Some(slot) = s.kernel.slots.try_untracked(&COMPOSER_EDITOR_REGION) {
                rune::region_with(body_key, (body_hash.unwrap_or(0), surfaces_ver, render_epoch), || {
                    let inner = composer_retained(s, p, &slot.region, &slot.submit_region);
                    if let Some(d) = s.kernel.slots.try_untracked(&crate::question::QUESTION) { d.mark_region_built(active_dock_region); }
                    col().transition(Transition::none()).w_full().shrink().min_h(0.0).items_center().child(inner)
                })
            } else {
                let body_ver = (body_hash.unwrap_or(0), surfaces_ver, render_epoch, rune::Tracked::version(&s.composer));
                rune::memo(body_key, body_ver, || {
                    let inner = composer(s, p);
                    if let Some(d) = s.kernel.slots.try_untracked(&crate::question::QUESTION) { d.mark_region_built(active_dock_region); }
                    col().transition(Transition::none()).w_full().shrink().min_h(0.0).items_center().child(inner)
                })
            }
        };
        match active_dock_region {
            None => build_body("composer-body"),
            Some(dh) => { let mut hex = [0u8; 16]; with_prefixed_key("composer-body-dock-", hex_u64(dh, &mut hex), build_body) }
        }
    };
    dock.children(status).children(queue).children(above).children(plugin_before).child(body)
}

/// Retained palette guard paired with [`super::AttachQueueUntrackedGuard`] so deferred retained
/// composer builds keep attachment-queue reads untracked under [`composer_attachments_stamp`].
#[must_use]
struct RetainedComposerPalette {
    _untracked_attach: super::AttachQueueUntrackedGuard,
    pal: crate::shell::focus_mode::RetainedHudPalette,
}

impl std::ops::Deref for RetainedComposerPalette {
    type Target = Pal;
    #[inline]
    fn deref(&self) -> &Pal { &self.pal }
}

/// Timeline images dragged out of the page may only reattach on the composer.
///
/// Only called inside `region_with` blocks stamped by [`composer_attachments_stamp`], so
/// `ComposerHost` attachment-queue reads stay untracked for the duration of the body build.
pub(in crate::shell::view) fn composer(s: &App, p: &Pal) -> El {
    let _untracked_attach = super::AttachQueueUntrackedGuard::enter();
    crate::dropzone::composer(session_view::composer::composer(s, p))
}

/// Like [`composer`], mounting the inner prompt pad in `region` and the fixed-size submit button
/// in `submit_region` so `.matched()` wrappers, chips, and toolbar stay outside retained regions.
pub(in crate::shell::view) fn composer_retained(s: &App, p: &Pal, region: &RetainedRegion, submit_region: &RetainedRegion) -> El {
    let _untracked_attach = super::AttachQueueUntrackedGuard::enter();
    let is_session = matches!(*rune::Tracked::untracked(&s.route), Route::Session { .. });
    crate::dropzone::composer(session_view::composer::composer_with_region(
        s,
        p,
        region,
        Some(submit_region),
        super::multiline_fade_cell(s, is_session),
        |s: &App, cx: &mut rune::Cx<App>| {
            let pal = crate::shell::focus_mode::sync_retained_palette(s, cx);
            session_view::style::set_content_w(session_view::TimelineHost::content_width(s));
            RetainedComposerPalette { _untracked_attach: super::AttachQueueUntrackedGuard::enter(), pal }
        },
        super::note_submit_rendered,
    ))
}

/// The composer, keyed `{scope}-composer` when `scope` isn't empty (copies on one stage).
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub(crate) fn composer_in(s: &App, p: &Pal, scope: &str) -> El {
    session_view::composer::composer_in(s, p, scope)
}