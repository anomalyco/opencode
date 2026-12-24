//! Desktop host adapter for `opencode-feature-timeline-extras::permission`
//! (`features/timeline-extras`).

pub use opencode_feature_timeline_extras::permission::*;

use std::collections::HashMap;
use std::time::Duration;

use opencode_kit::client::Write;
use opencode_kit::model::Pending;
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::WireError;
use rune::machine::Attempt;

use crate::question::reply::Action;
use crate::{App, Route, Source};

/// Per-server permission/form reply state so `Half::swap` / `with_server` checkouts never mix
/// requests sharing an id across active and parked servers.
#[derive(Default)]
pub(crate) struct ServerSent {
    by_server: HashMap<ServerKey, Sent>,
    empty: Sent,
}

impl ServerSent {
    pub(crate) fn for_server(&self, server: &ServerKey) -> &Sent {
        if let Some(sent) = self.by_server.get(server) {
            return sent;
        }
        #[cfg(target_arch = "wasm32")]
        if let Some((_, sent)) = self.by_server.iter().find(|(k, _)| crate::servers::runtime::same_peer_key(k, server)) {
            return sent;
        }
        &self.empty
    }

    fn for_server_mut(&mut self, server: ServerKey) -> &mut Sent {
        #[cfg(target_arch = "wasm32")]
        let server = if self.by_server.contains_key(&server) {
            server
        } else {
            self.by_server
                .keys()
                .find(|k| crate::servers::runtime::same_peer_key(k, &server))
                .cloned()
                .unwrap_or(server)
        };
        self.by_server.entry(server).or_default()
    }

    pub(crate) fn has_server(&self, server: &ServerKey) -> bool {
        if self.by_server.contains_key(server) {
            return true;
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.by_server.keys().any(|k| crate::servers::runtime::same_peer_key(k, server))
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            false
        }
    }

    /// Whether [`Self::remove`] would mutate `by_server` for `(server, id)` (including pruning a
    /// stale empty [`Sent`] bucket left behind by `for_server_mut`).
    pub(crate) fn has_request(&self, server: &ServerKey, id: &str) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            self.by_server.iter().any(|(k, sent)| {
                (k == server || crate::servers::runtime::same_peer_key(k, server))
                    && (sent.contains(id) || sent.is_empty())
            })
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.by_server.get(server).is_some_and(|sent| sent.contains(id) || sent.is_empty())
        }
    }

    pub(crate) fn remove(&mut self, server: &ServerKey, id: &str) {
        #[cfg(target_arch = "wasm32")]
        self.by_server.retain(|k, sent| {
            if k == server || crate::servers::runtime::same_peer_key(k, server) {
                sent.remove(id);
                !sent.is_empty()
            } else {
                true
            }
        });
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(sent) = self.by_server.get_mut(server) {
            sent.remove(id);
            if sent.is_empty() {
                self.by_server.remove(server);
            }
        }
    }

    pub(crate) fn forget_server(&mut self, server: &ServerKey) {
        self.by_server.remove(server);
        #[cfg(target_arch = "wasm32")]
        self.by_server.retain(|k, _| !crate::servers::runtime::same_peer_key(k, server));
    }

    #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
    pub(super) fn clear(&mut self) {
        self.by_server.clear();
    }
}

pub(crate) static PERMISSION_SENT: opencode_kernel::Slot<ServerSent> = opencode_kernel::Slot::new();

const MENU_KEY: &str = "perm-options";
pub(crate) const MENU_TAG: &str = "permission\0";

/// The waiting permission's own shortcuts (`Bind::PermissionAllowOnce`, `Bind::PermissionDeny`).
/// Text fields and anything open above the dock keep their keys, and a held key's repeats answer
/// nothing: each would answer the next request in the queue unread.
pub(crate) fn key(s: &mut App, ev: &rune::KeyEvent, tx: &mut rune::Tx) -> bool {
    use crate::keymap::Bind;
    use session_view::dock::{DockHost as _, permission};
    let decision = if Bind::PermissionAllowOnce.matches_tx(ev, tx) {
        "once"
    } else if Bind::PermissionDeny.matches_tx(ev, tx) {
        "reject"
    } else {
        return false;
    };
    if tx.text_focused() || crate::keys::covers_input(s) {
        return false;
    }
    let Some(id) = permission::rendered_id(s) else {
        return false;
    };
    if !tx.key_repeat() && !s.dock_busy(&id) {
        permission::decide(s, &id, decision, tx);
    }
    true
}

pub(crate) fn menu_button(s: &App, id: &str, trigger: rune::El) -> rune::El {
    use crate::popup::MenuButton;
    let id = id.to_owned();
    let server = s.checkout.active_untracked().clone();
    let session = match rune::Tracked::untracked(&s.route) {
        Route::Session { id, .. } => Some(id.clone()),
        _ => None,
    };
    trigger
        .key(MENU_KEY)
        .expanded(s.popup.open_at(MENU_KEY))
        .menu_button(MENU_KEY, move |s: &mut App, tx| open_menu(s, &id, &server, session.as_deref(), tx))
}

fn matches_dock(s: &App, id: &str, server: &ServerKey, session: Option<&str>) -> bool {
    let active = match rune::Tracked::untracked(&s.route) {
        Route::Session { id, .. } => Some(id.as_str()),
        _ => None,
    };
    s.checkout.active_untracked() == server
        && active.is_some_and(|a| Some(a) == session)
        && s.dock_face_str() == Some(id)
}

fn open_menu(s: &mut App, id: &str, server: &ServerKey, session: Option<&str>, tx: &mut rune::Tx) {
    if !matches_dock(s, id, server, session) {
        return;
    }
    use crate::popup::{Align, Item, Menu};
    use opencode_i18n::t;
    let menu = Menu::new(t!("rune.permission.options"))
        .item(
            Item::new("once", t!("ui.permission.allowOnce"))
                .keycaps(crate::keymap::Bind::PermissionAllowOnce.keycaps()),
        )
        .above()
        .align(Align::End)
        .gap(6.0)
        .tag(format!("{MENU_TAG}{id}"));
    let (id, server, session) = (id.to_owned(), server.clone(), session.map(str::to_owned));
    crate::popup::open_drawn(s, menu, MENU_KEY, tx, move |s, picked, tx| {
        if let Some(decision) = picked && matches_dock(s, &id, &server, session.as_deref()) {
            session_view::dock::permission::decide(s, &id, decision, tx);
        }
    });
}

impl PermissionHost for App {
    fn permission_sent(&self) -> &Sent {
        self.kernel.slots.get(&PERMISSION_SENT).for_server(self.checkout.active_untracked())
    }

    fn permission_sent_mut(&mut self) -> &mut Sent {
        let key = self.checkout.active_untracked().clone();
        self.kernel.slots.get_mut(&PERMISSION_SENT).for_server_mut(key)
    }

    fn pending_session(&self, id: &str) -> Option<String> {
        self.pending.iter().find(|p| p.id() == id).map(|p| p.session().to_owned())
    }

    fn pending_directory(&self, id: &str) -> Option<String> {
        self.pending
            .iter()
            .find(|p| p.id() == id)
            .and_then(|p| p.directory())
            .map(str::to_owned)
            .or_else(|| match &*self.route {
                Route::Session { id, .. } => self.session(id).map(|s| s.directory.clone()).filter(|d| !d.is_empty()),
                Route::Draft(_) => Some(self.draft_dir().to_owned()).filter(|d| !d.is_empty()),
                _ => None,
            })
    }

    fn permission_asked(&self) -> Option<Pending> {
        session_view::dock::permission::asked(self)
    }

    fn dock_face(&self) -> Option<String> {
        self.dock_face_str().map(str::to_owned)
    }

    fn writes_open(&self) -> bool {
        matches!(&*self.source, Source::Live { allow_send: true, writes: Some(_), .. })
    }

    fn answers_permission_at_once(&self) -> bool {
        self.fixture_run.stage.is_some() || matches!(*self.source, Source::Fixture)
    }

    fn settles_form_at_once(&self) -> bool {
        self.fixture_run.stage.is_some()
    }

    fn write(&mut self, write: Write) -> bool {
        App::write(self, write)
    }

    fn schedule_reply_timeout(&mut self, kind: ReplyTimeoutKind, id: String, attempt: Attempt, delay: Duration) {
        self.job_after(delay, move |_| {
            Box::new(move |s: &mut App, _: &mut rune::Tx| {
                opencode_feature_timeline_extras::permission::reply_timed_out(s, kind, &id, attempt);
            }) as crate::jobs::Apply
        });
    }

    fn on_permission_replied(&mut self, id: &str) {
        self.pending.retain(|p| p.id() != id);
        self.requests.retain(|(_, r)| r != id);
        self.request_reads.forget_sse(id);
        crate::notifications::answered(self, id);
    }

    fn forget_request(&mut self, id: &str) {
        self.forget(id);
    }

    fn format_wire_error(&self, err: &WireError) -> String {
        crate::errors::said(self, "", err)
    }
}

impl App {
    pub fn permission_asked(&self) -> Option<Pending> {
        opencode_feature_timeline_extras::permission::permission_asked(self)
    }

    pub fn dock_face(&self) -> Option<String> {
        self.dock_face_str().map(str::to_owned)
    }

    pub fn dock_shown(&self) -> bool {
        self.dock_face_str().is_some()
    }

    pub fn reply_permission(&mut self, id: &str, decision: &str) {
        opencode_feature_timeline_extras::permission::reply_permission(self, id, decision);
    }

    pub(crate) fn send_form(&mut self, id: &str, action: Action) {
        opencode_feature_timeline_extras::permission::send_form(self, id, action);
    }

    pub(crate) fn reply_answered(&mut self, id: &str, result: Result<(), &str>) {
        opencode_feature_timeline_extras::permission::reply_answered(self, id, result);
    }

    pub(crate) fn remove_permission_sent(&mut self, id: &str) {
        if self
            .kernel
            .slots
            .try_untracked(&PERMISSION_SENT)
            .is_some_and(|sent| sent.has_request(self.checkout.active_untracked(), id))
        {
            let key = self.checkout.active_untracked().clone();
            self.kernel.slots.get_mut(&PERMISSION_SENT).remove(&key, id);
        }
    }

    pub(crate) fn forget_server_permission_sent(&mut self, server: &ServerKey) {
        if self.kernel.slots.try_untracked(&PERMISSION_SENT).is_some_and(|sent| sent.has_server(server)) {
            self.kernel.slots.get_mut(&PERMISSION_SENT).forget_server(server);
        }
    }
}

pub fn failed(s: &mut App, e: &WireError) -> bool {
    opencode_feature_timeline_extras::permission::failed(s, e)
}

// The fixture session at rest; a bash permission arrives 0.6 s in (`--at 1.5` for a still).
#[cfg(not(target_arch = "wasm32"))]
rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("permission", |s| {
        crate::open_scene(s);
        s.finish_stream();
        let Route::Session { id, .. } = (*s.route).clone() else { return };
        let ask = scene_permission_ask(&id);
        s.fixture_run.playback.push_back((*s.clock + 0.6, "permission.asked".into(), ask));
        s.wake_at_playback();
    }),
]);

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod stories;
