//! Untracked activity and structural snapshots used to decide which systems to poll.

use rune::{Tracked, Tx};

use super::IdleActivity;
use crate::App;

#[inline]
fn slot_is<T: 'static>(
    slots: &opencode_kernel::StateSlots,
    slot: &'static opencode_kernel::Slot<T>,
    pred: impl FnOnce(&T) -> bool,
) -> bool {
    slots.try_untracked(slot).is_some_and(pred)
}

/// Samples untracked live activity across modals, pickers, and optional surfaces (zero alloc).
pub(crate) fn capture_idle_activity(s: &App) -> IdleActivity {
    let sl = &s.kernel.slots;
    let route = Tracked::untracked(&s.route);
    let on_home = *route == crate::Route::Home;
    let on_draft = matches!(*route, crate::Route::Draft(_));
    IdleActivity {
        settings: s.settings_open() || crate::settings::split_needs_poll(s) || slot_is(sl, &crate::settings::SETTINGS_PAGES, |sp| sp.has_background_work()),
        switcher: on_home
            || slot_is(sl, &crate::switcher::SWITCHER, |sw| sw.needs_poll())
            || s.session_search.has_pending_work()
            || slot_is(sl, &crate::fulltext::FULLTEXT, |ft| !ft.is_idle()),
        home: on_home || slot_is(sl, &crate::view::home::list::HOME_HOVER, |hh| hh.is_scrolling()),
        project_switcher: slot_is(sl, &crate::project_switcher::PROJECT_SWITCHER, |ps| ps.is_open()),
        // `workspace_tools.branch_picker` also runs `ensure_draft_worktrees()` on `Route::Draft(_)`.
        branch_picker: on_draft || slot_is(sl, &crate::new_worktree::NEW_WORKTREE, |nw| nw.picker.needs_poll()),
        mentions: slot_is(sl, &crate::suggestions::SUGGEST, |sg| sg.state.context().is_some())
            || slot_is(sl, &crate::mentions::MENTIONS, |m| !m.is_idle()),
        find: slot_is(sl, &crate::find::FIND, |f| f.is_open()),
        model_picker: s.composer_ext.pickers.open() == Some(crate::pickers::Kind::Model),
        dictation: crate::dictation::needs_poll(s),
        #[cfg(not(target_arch = "wasm32"))]
        egg: slot_is(sl, &crate::egg::EGG, |e| e.live.is_some()) || crate::egg::sound::capturing(),
        #[cfg(target_arch = "wasm32")]
        egg: false,
        hover_prefetch: slot_is(sl, &crate::session::pages::HOVER_PREFETCH, |hp| hp.is_pending()),
    }
}

/// True when `files.poll` has active syntax highlighting, PDF previews, reads, tree work, videos,
/// or decodes that should not defer on `PollMode::Quiet` ticks (never scanned on `Full` ticks).
pub(crate) fn files_has_pending_work(s: &App) -> bool {
    opencode_code_view::any_pending_docs()
        || crate::surfaces::files::pdf::has_pending_work(s)
        || crate::surfaces::mcp_apps::has_pending_work(s)
        || s.kernel
            .slots
            .try_tracked(&crate::files::FILES)
            .is_some_and(|t| Tracked::untracked(t).has_pending_work_versioned(Tracked::version(t)))
}

/// O(1) untracked structural stamp that escalates `PollMode::Quiet` immediately to `Full` on any
/// navigation, input-mutated surface, popup, focus, or session lifecycle change (excluding pure
/// streaming text deltas and spinner/cursor frames).
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct QuietStamp {
    cells: [u64; 12],
    slots: [u64; 10],
    epochs: [u64; 5],
    flags: u8,
}

#[inline]
fn slot_ver<T: 'static>(
    slots: &opencode_kernel::StateSlots,
    slot: &'static opencode_kernel::Slot<T>,
) -> u64 {
    slots.try_tracked(slot).map_or(0, Tracked::version)
}

#[inline]
pub(super) fn str_hash(s: Option<&str>) -> u64 {
    let Some(s) = s else { return 0 };
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
    }
    h | 1
}

pub(crate) fn capture_quiet_stamp(s: &App, tx: &Tx) -> QuietStamp {
    let sl = &s.kernel.slots;
    let sess = crate::session_cost::sessions_structural_version(s);
    let side = crate::panels::structural_version(s);
    let flags = u8::from(s.settings_open())
        | (u8::from(s.plugins.window_blurred.get()) << 1)
        | (u8::from(s.narrow()) << 2);
    QuietStamp {
        cells: [
            Tracked::version(&s.route),
            Tracked::version(&s.tabs),
            Tracked::version(&s.popup),
            Tracked::version(&s.composer),
            Tracked::version(&s.settings),
            Tracked::version(&s.layout) ^ str_hash(Some(s.narrow_view())).rotate_left(11),
            Tracked::version(&s.plugins),
            Tracked::version(&s.running),
            Tracked::version(&s.inboxes),
            Tracked::version(&s.pending),
            Tracked::version(&s.requests),
            Tracked::version(&s.gestures.tab_preview)
                ^ crate::view::tab_preview::wake_epoch(s).rotate_left(19),
        ],
        slots: [
            slot_ver(sl, &crate::switcher::SWITCHER),
            slot_ver(sl, &crate::home_search::HOME_SEARCH),
            slot_ver(sl, &crate::new_worktree::NEW_WORKTREE),
            slot_ver(sl, &crate::find::FIND),
            slot_ver(sl, &crate::mentions::MENTIONS),
            slot_ver(sl, &crate::session_menu::MENUS),
            slot_ver(sl, &crate::tab_hints::TAB_HINTS),
            slot_ver(sl, &crate::line_comments::LINE_COMMENTS),
            slot_ver(sl, &crate::quote::QUOTE),
            slot_ver(sl, &crate::project_switcher::PROJECT_SWITCHER)
                ^ slot_ver(sl, &crate::surfaces::mcp_apps::MCP_APPS).rotate_left(13),
        ],
        epochs: [
            s.checkout.version(),
            sess.0 ^ sess.1.rotate_left(17),
            side.0 ^ side.1.rotate_left(17),
            crate::plugin_host::epoch() ^ crate::plugin_host::contrib::epoch().rotate_left(23),
            str_hash(tx.focused()) ^ Tracked::version(&s.gestures.tab_drag).rotate_left(7),
        ],
        flags,
    }
}

/// Untracked O(1) stamp for `composer_input.commands` (`Slash::poll_commands`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct SlashPollStamp {
    route: u64,
    tabs: u64,
    default_dir: u64,
    source: (u64, u64),
    checkout: u64,
    sessions: (u64, u64),
    add_menu: u64,
    slash_open: bool,
}

/// Samples untracked inputs read by `composer_input.commands` and whether a fetch is in flight.
pub(crate) fn capture_slash_stamp(s: &App) -> (SlashPollStamp, bool) {
    let sl = &s.kernel.slots;
    let slash_open = sl
        .try_untracked(&crate::suggestions::SUGGEST)
        .is_some_and(|sg| sg.state.commands().is_some());
    let fetch_pending = sl
        .try_untracked(&crate::add_menu::ADD_MENU)
        .is_some_and(|am| am.slash.has_pending_fetch());
    let stamp = SlashPollStamp {
        route: Tracked::version(&s.route),
        tabs: Tracked::version(&s.tabs),
        default_dir: Tracked::version(&s.default_dir),
        source: (Tracked::id(&s.source), Tracked::version(&s.source)),
        checkout: s.checkout.version(),
        sessions: crate::session_cost::sessions_structural_version(s),
        add_menu: slot_ver(sl, &crate::add_menu::ADD_MENU),
        slash_open,
    };
    (stamp, fetch_pending)
}
