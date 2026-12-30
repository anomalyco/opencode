//! Non-panel helper functions backing [`super::surface`] (`impl BrowserSurfaceHost for App`).

use opencode_feature_annotations::quote::QuoteHost as _;
use opencode_kit::model::NoteComment;
use opencode_kit::servers::ServerKey;
use rune::{Tracked, Tx};

use crate::panels::SIDE;
use crate::plugin_host::native::embeds::EMBEDS;
use crate::{App, Route};

use super::super::host::{CellStamp, CoreHostCells, ResidencyHostCells, VisHostCells};

#[inline]
pub(super) fn cell<T>(t: &Tracked<T>) -> CellStamp {
    (Tracked::id(t), Tracked::version(t))
}

#[inline]
fn slot_cell<T: 'static>(app: &App, s: &'static opencode_kernel::Slot<T>) -> CellStamp {
    (app.kernel.slots.cell_id(s), app.kernel.slots.version(s))
}

pub(super) fn parked_session_busy(app: &App, server: &ServerKey, sid: &str) -> bool {
    if Tracked::untracked(&app.queue.starts).has(sid) {
        return true;
    }
    crate::servers::runtime::with_parked_browser_rpc_data(
        app,
        server,
        |_, running, _, pending, requests| {
            running.contains(sid)
                || pending.iter().any(|p| p.session() == sid)
                || requests.iter().any(|(s, _)| s == sid)
        },
    )
    .unwrap_or(false)
}

pub(super) fn tab_session_busy(app: &App, tab_id: u64) -> bool {
    let Some((server, sid)) = super::super::openers::browser_tab_owner(app, tab_id) else {
        return false;
    };
    if *server == *crate::servers::runtime::active(app) {
        return App::session_busy(app, sid) || App::subtree_busy(app, sid);
    }
    if parked_session_busy(app, server, sid) {
        return true;
    }
    crate::servers::runtime::with_parked_browser_rpc_data(
        app,
        server,
        |_, running, _, pending, _| {
            let descends = |x: &str| {
                x != sid && crate::session_state::ancestors_any_on(app, server, x, |a| a == sid)
            };
            if running.iter().any(|x| descends(x)) {
                return true;
            }
            let is_perm = |p: &opencode_kit::model::Pending| {
                matches!(p, opencode_kit::model::Pending::Permission { .. })
            };
            pending.iter().any(is_perm) && {
                let root = crate::session_state::tab_root_of(app, server, sid);
                pending.iter().any(|p| {
                    is_perm(p)
                        && crate::session_state::tab_root_of(app, server, p.session()) == root
                })
            }
        },
    )
    .unwrap_or(false)
}
pub(super) fn is_browser_owner_open_or_routed(app: &App, server: &ServerKey, owner: &str) -> bool {
    if app.tabs.iter().any(|t| !t.is_draft() && t.server == *server && t.id == owner)
        || matches!(&*app.route, Route::Session { server: rsrv, id } if rsrv == server && id == owner)
    {
        return true;
    }
    let in_open_tab = app.tabs.iter().any(|t| {
        !t.is_draft()
            && t.server == *server
            && crate::session_state::ancestors_any_on(app, server, owner, |a| a == t.id)
    });
    let is_routed = matches!(&*app.route, Route::Session { server: rsrv, id }
        if rsrv == server
            && (crate::session_state::ancestors_any_on(app, server, id, |a| a == owner)
                || crate::session_state::ancestors_any_on(app, server, owner, |a| a == id.as_str()))
    );
    in_open_tab || is_routed
}

pub(super) fn open_or_closed_tab_server(
    app: &App,
    session_id: &str,
    strip_session_id: Option<&str>,
) -> Option<ServerKey> {
    let from_tabs = |sid: &str| {
        app.tabs.iter().find(|t| !t.is_draft() && t.id == sid).map(|t| t.server.clone())
    };
    if let Some(srv) = from_tabs(session_id) {
        return Some(srv);
    }
    if let Some(strip) = strip_session_id
        && let Some(srv) = from_tabs(strip)
    {
        return Some(srv);
    }
    if let Route::Session { server, id } = &*app.route
        && (id == session_id || strip_session_id == Some(id.as_str()))
    {
        return Some(server.clone());
    }
    let from_closed = |sid: &str| {
        app.gestures
            .closed
            .entries()
            .filter(|e| !e.tab.is_draft() && e.tab.id == sid)
            .last()
            .map(|e| e.tab.server.clone())
    };
    from_closed(session_id).or_else(|| strip_session_id.and_then(from_closed))
}

pub(super) fn parked_session_directory(app: &App, key: &ServerKey, sid: &str) -> Option<String> {
    crate::servers::runtime::with_parked_session_data(app, key, |sessions, _| {
        sessions
            .iter()
            .find(|info| info.id == sid && !info.directory.is_empty())
            .map(|info| info.directory.clone())
    })
    .flatten()
}

pub(super) fn open_tab_directory(app: &App, key: &ServerKey, sid: &str) -> Option<String> {
    app.tabs
        .iter()
        .find(|t| !t.is_draft() && t.server == *key && t.id == sid && !t.directory.is_empty())
        .map(|t| t.directory.clone())
}

pub(super) fn core_host_cells(app: &App) -> CoreHostCells {
    CoreHostCells {
        side: crate::panels::structural_version(app),
        route: cell(&app.route),
        tabs: cell(&app.tabs),
        sessions: crate::session_cost::sessions_structural_version(app),
        launch: cell(&app.launch),
        checkout: cell(app.checkout.tracked()),
    }
}

pub(super) fn vis_host_cells(app: &App) -> VisHostCells {
    let plugins = Tracked::untracked(&app.plugins);
    let slots = &app.kernel.slots;
    let flags = u8::from(app.window.hidden)
        | (u8::from(App::narrow(app)) << 1)
        | (u8::from(Tracked::untracked(&app.settings).shared_side_panel) << 2)
        | (u8::from(plugins.mcp_calls.borrow().is_empty()) << 3);
    VisHostCells {
        settings_screen: slot_cell(app, &crate::settings::SETTINGS_SCREEN),
        plugins: cell(&app.plugins),
        terminal: slots.try_tracked(&crate::terminal::TERMINAL).map_or((0, 0), cell),
        files: slots.try_tracked(&crate::files::FILES).map_or((0, 0), cell),
        source: cell(&app.source),
        plugin_epoch: crate::plugin_host::epoch(),
        contrib_epoch: crate::plugin_host::contrib::epoch(),
        store_gen: crate::plugin_host::services::store::generation(),
        console_ver: crate::plugin_host::console::version(),
        updater_rev: crate::updater::revision_untracked(app),
        locale: opencode_i18n::I18N.locale_untracked(),
        flags,
    }
}

pub(super) fn residency_host_cells(app: &App) -> ResidencyHostCells {
    ResidencyHostCells {
        stops: cell(&app.stops),
        running: cell(&app.running),
        inboxes: cell(&app.inboxes),
        starts: cell(&app.queue.starts),
        source: cell(&app.source),
        unsent: cell(&app.unsent),
        pending: cell(&app.pending),
        sessions: crate::session_cost::sessions_structural_version(app),
        parked_rpc: app.checkout.parked_browser_rpc_stamp(),
    }
}

pub(super) fn version_host_stamp(app: &App) -> (CellStamp, bool) {
    (slot_cell(app, &EMBEDS), Tracked::untracked(&app.composer).focused)
}

pub(super) fn submit_browser_note(
    app: &mut App,
    note: NoteComment,
    send: bool,
    from: &'static str,
    tx: &mut Tx,
) {
    let key = app.quotes_mut().push(note);
    if send {
        if App::send_comment(app, key, false, Some(from), tx).is_some() {
            app.quotes_mut().remove(key);
        }
    } else if !opencode_ui::style::touch_controls() {
        app.composer.focused = true;
        if app.kernel.slots.try_untracked(&SIDE).is_some_and(|s| s.focus.is_focused()) {
            app.kernel.slots.get_mut(&SIDE).focus.blur();
        }
    }
}