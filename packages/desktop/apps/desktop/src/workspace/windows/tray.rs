//! Tray icon and menu while the last window is hidden to the tray (close-to-tray).
//!
//! Only the hidden last window owns a tray icon; releasing the slot removes it. The menu shows
//! the window, navigates to a recent session, and quits the app while stopping the managed local
//! background service.

use std::sync::{Arc, Mutex, OnceLock, Weak};

use opencode_i18n::t;
use opencode_kernel::Slot;
use rune::{AppHandle, Tray, TrayError, TrayEvent, TrayIcon, TrayItem, TraySpec};

use crate::App;

/// Recent root sessions listed in the tray's sessions submenu.
const RECENT: usize = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TraySession {
    pub(super) id: String,
    pub(super) title: String,
}

pub(super) static ICON: Slot<Arc<Tray>> = Slot::new();

static SESSIONS: Mutex<Vec<TraySession>> = Mutex::new(Vec::new());
static HANDLE: Mutex<Option<Weak<Tray>>> = Mutex::new(None);

/// Snapshot of the active server's recent titled root sessions, ordered like the jump list.
pub(super) fn snapshot(s: &App) -> Vec<TraySession> {
    let mut top: Vec<(&opencode_kit::model::SessionInfo, i64)> = Vec::with_capacity(RECENT);
    for info in rune::Tracked::untracked(&s.sessions)
        .iter()
        .filter(|i| i.parent.is_none() && !i.is_archived() && !i.title.is_empty())
    {
        let ms = s.recent_page.active_ms(info);
        if top.len() == RECENT && ms <= top[RECENT - 1].1 {
            continue;
        }
        let at = top.partition_point(|&(_, existing)| existing >= ms);
        if top.len() == RECENT {
            top.pop();
        }
        top.insert(at, (info, ms));
    }
    top.into_iter()
        .map(|(info, _)| TraySession { id: info.id.to_string(), title: info.title.to_string() })
        .collect()
}

fn build_menu() -> Vec<TrayItem> {
    let sessions = SESSIONS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut menu = vec![TrayItem::action("open", t!("common.open"))];
    if !sessions.is_empty() {
        let items = sessions
            .iter()
            .map(|s| TrayItem::action(format!("session:{}", s.id), s.title.clone()));
        menu.push(TrayItem::submenu(t!("sidebar.project.recentSessions"), items));
    }
    menu.push(TrayItem::Separator);
    menu.push(TrayItem::action("quit", t!("desktop.backgroundNotice.quit")));
    menu
}

pub(super) fn create(app: AppHandle<App>, sessions: Vec<TraySession>) -> Result<Arc<Tray>, TrayError> {
    *SESSIONS.lock().unwrap_or_else(|e| e.into_inner()) = sessions;
    let product = crate::launch::product();
    let png: &[u8] = if matches!(option_env!("OPENCODE_RUNE_BUILD_CHANNEL"), Some("stable")) {
        include_bytes!("../../../assets/icon-prod/32x32.png")
    } else {
        include_bytes!("../../../assets/icon-dev/32x32.png")
    };
    let handle: Arc<OnceLock<Weak<Tray>>> = Arc::new(OnceLock::new());
    let callback_handle = handle.clone();
    let spec = TraySpec::new(product.id(), product.name(), TrayIcon::from_png(png)?)
        .tooltip(product.name())
        .menu(build_menu());
    let tray = Arc::new(Tray::new(spec, move |event| on_event(&app, &callback_handle, event))?);
    let _ = handle.set(Arc::downgrade(&tray));
    *HANDLE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::downgrade(&tray));
    Ok(tray)
}

/// Clears cached session titles after the tray icon is released.
pub(super) fn released() {
    SESSIONS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    *HANDLE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Refreshes the tray's session submenu when the hidden window polls with a tray icon present.
pub(super) fn sync(s: &App) {
    if s.kernel.slots.try_untracked(&ICON).is_none() {
        return;
    }
    sync_snapshot(s);
}

fn sync_snapshot(s: &App) {
    let next = snapshot(s);
    let changed = {
        let mut current = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
        if *current == next {
            false
        } else {
            *current = next;
            true
        }
    };
    if !changed {
        return;
    }
    let tray = HANDLE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(Weak::upgrade);
    if let Some(tray) = tray {
        tray.set_menu(build_menu());
    }
}

fn on_event(app: &AppHandle<App>, handle: &Arc<OnceLock<Weak<Tray>>>, event: TrayEvent) {
    match event {
        TrayEvent::Activate { token } => match token.filter(|t| !t.is_empty()) {
            Some(token) => app.activate(token),
            None => app.update(|s, _| s.activate_window(None)),
        },
        TrayEvent::MenuOpened => {
            if let Some(tray) = handle.get().and_then(Weak::upgrade) {
                tray.set_menu(build_menu());
            }
            // Pick up sessions that changed while the window was hidden for the next open.
            app.update_if(|s, _| {
                sync_snapshot(s);
                false
            });
        }
        TrayEvent::Menu(id) if id == "open" => app.update(|s, _| s.activate_window(None)),
        TrayEvent::Menu(id) if id == "quit" => app.update(|_, tx| {
            crate::background_notice::stop_service_on_quit();
            tx.quit();
        }),
        TrayEvent::Menu(id) => {
            let Some(session_id) = id.strip_prefix("session:").map(str::to_owned) else {
                return;
            };
            app.update(move |s, tx| {
                s.activate_window(None);
                s.open(&session_id, tx);
            });
        }
        // A host-less tray (for example Linux without a StatusNotifier host) must never strand
        // the hidden window: bring it back so the app stays reachable.
        TrayEvent::HostChanged(false) => app.update_if(|s, _| {
            if !s.window.hidden {
                return false;
            }
            s.activate_window(None);
            true
        }),
        _ => {}
    }
}
