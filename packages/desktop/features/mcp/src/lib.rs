//! A location's MCP servers (Desktop's `providers/connect/mcp.tsx` and `mcp-machine.ts`): their
//! connects, disconnects and sign-ins in flight, one per server at a time, and the MCPs dialog
//! (`/mcp`, mod+;) with its inline error view. Settings › Extensions toggles through the same
//! state, so a server connecting from the dialog stays busy there.

#![forbid(unsafe_code)]

mod machine;
mod request;
pub mod sign_in;
mod ui;
pub mod view;

use std::collections::HashMap;
use std::time::Duration;

use opencode_kit::integration::{Authorization, Integration, McpServer, McpStatus};
use opencode_kit::servers::ServerKey;
use rune::machine::{Attempt, Seq};
use rune::{Key, KeyEvent, TextEdit, Tx};

use machine::{Effect, Event, step};
pub use request::{execute_list_request, execute_request};
pub use ui::{status_dot, status_ink};

/// Overlay stack identifier for the MCPs dialog (`opencode_kernel::OverlayStack`).
pub const OVERLAY_ID: &str = "dialog.mcp";
/// Overlay stack identifier for the MCP browser OAuth sign-in dialog (`opencode_kernel::OverlayStack`).
pub const SIGN_IN_OVERLAY_ID: &str = "dialog.mcp.sign_in";
/// Overlay stack identifier for the MCP sign-out confirmation dialog (`opencode_kernel::OverlayStack`).
pub const SIGN_OUT_OVERLAY_ID: &str = "dialog.mcp.sign_out";

/// How long one connect, disconnect or sign-in may run before it gives up.
pub const TOGGLE_TIMEOUT_S: f64 = 60.0;

/// The dialog's error view of one failed server (`McpDetailState`).
#[derive(Clone, Debug, PartialEq)]
pub enum Detail {
    Closed,
    /// Opened on a server before the list loaded.
    Opening { attempt: Attempt, name: String },
    /// `error` is the server's latest failure, kept while a retry runs; `copied` is the error
    /// text last copied.
    Open { attempt: Attempt, name: String, error: String, copied: Option<String> },
}

pub struct Dialog {
    /// The server whose folder it lists.
    pub server: ServerKey,
    /// The folder whose servers it lists.
    pub dir: String,
    pub search: TextEdit,
    pub active: Option<String>,
    pub detail: Detail,
}

/// Target of the open MCP sign-out confirmation dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignOut {
    pub server: ServerKey,
    pub dir: String,
    pub name: String,
}

/// One server's connect, disconnect or sign-in in flight (`McpToggle`), in a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Toggle {
    pub sign_out: bool,
    pub server: ServerKey,
    pub dir: String,
    pub name: String,
    pub attempt: Attempt,
}

/// How one toggle's server request came out.
#[derive(Clone, Debug)]
pub enum ToggleOutcome {
    Listed { list: Vec<McpServer>, started: Option<(String, Authorization)> },
    Threw(String),
}

/// A background server request, timer, or next-poll deferred reply scheduled by the host.
#[derive(Clone, Debug)]
pub enum McpJob {
    /// Run `request` against the live [`Server`](opencode_kit::client::Server) after `delay` (`Duration::ZERO` for immediate),
    /// then deliver the resulting [`McpReply`] via [`apply_reply`].
    Server { delay: Duration, request: McpRequest },
    /// Wait `delay` (without hitting the server) and deliver `reply` via [`apply_reply`].
    Timer { delay: Duration, reply: McpReply },
    /// Deliver `reply` on the next UI poll (e.g. a read-only write refusal).
    Defer { reply: McpReply },
}

/// Off-thread server work executed by [`execute_request`].
#[derive(Clone, Debug)]
pub enum McpRequest {
    ListServers { dir: String },
    Toggle { toggle: Toggle, enabled: bool },
    OauthStatus { dir: String, integration: String, attempt: String, poll: Attempt },
    OauthComplete { dir: String, integration: String, attempt: String, submit: Attempt, code: String },
    SyncAfterSignIn { dir: String, attempt: String, sync: Attempt },
    OauthCancel { dir: String, integration: String, attempt: String },
    SignOut { toggle: Toggle },
}

/// Result of an [`McpRequest`] or timer, applied on the UI thread by [`apply_reply`].
#[derive(Clone, Debug)]
pub enum McpReply {
    ServersListed { dir: String, result: Result<Vec<McpServer>, String> },
    ToggleSettled { toggle: Toggle, outcome: ToggleOutcome },
    ToggleTimedOut { toggle: Toggle },
    SignInWaitingTimedOut { attempt: String },
    SignInPolled { attempt: String, poll: Attempt, outcome: sign_in::PollOutcome },
    SignInSubmitted { attempt: String, submit: Attempt, result: Result<(), String> },
    SignInSynced { dir: String, attempt: String, sync: Attempt, result: Result<Vec<McpServer>, String> },
    SignInSyncTimedOut { attempt: String, sync: Attempt },
    None,
}

/// Object-safe host boundary for the MCP servers dialog, toggles, and browser OAuth sign-in.
pub trait McpHost: opencode_kernel::AppEnv + opencode_kernel::AppFeedback + opencode_kernel::AppOverlays {
    fn mcp(&self) -> &Mcp;
    fn mcp_mut(&mut self) -> &mut Mcp;
    /// Untracked shared reference to the MCP state when registered (avoids recording a `Tracked`
    /// read or panicking when the slot is absent during server teardown).
    fn mcp_untracked(&self) -> Option<&Mcp> {
        Some(self.mcp())
    }
    /// Whether `a` and `b` identify the same live server peer (hosts with aliased peer keys may
    /// override this to compare canonical peers).
    fn same_peer_key(&self, a: &ServerKey, b: &ServerKey) -> bool {
        a == b
    }
    /// The server the window currently works against (defaults to the local sidecar).
    fn active_server(&self) -> ServerKey {
        ServerKey::sidecar()
    }
    /// The server the window's foreground page is on (defaults to [`Self::active_server`]).
    /// Hosts that temporarily check out parked servers while polling background jobs override
    /// this so background replies are not mistaken for the foreground server.
    fn foreground_server(&self) -> ServerKey {
        self.active_server()
    }
    /// Folder opened when toggling the MCPs dialog (the active session's or draft's directory).
    fn active_directory(&self) -> String;
    /// Whether this window may mutate server state (defaults to [`opencode_kernel::AppEnv::is_live`]).
    fn can_write(&self) -> bool {
        self.is_live()
    }
    /// Whether `ev` matches the host's configured MCP toggle shortcut (default `mod+;`).
    fn is_toggle_bind(&self, ev: &KeyEvent, tx: &Tx) -> bool {
        let _ = (ev, tx);
        false
    }
    /// Whether the MCP toggle shortcut may fire right now (e.g. Connect dialog is closed).
    fn can_toggle_shortcut(&self) -> bool {
        true
    }
    /// Prepares the shell before opening the MCPs dialog (e.g. closes pickers and blurs composer).
    fn before_dialog_open(&mut self) {}
    /// Restores composer focus after closing the MCP or sign-in dialog when appropriate.
    fn auto_focus_composer(&mut self, tx: &mut Tx) {
        let _ = tx;
    }
    /// The cached integration behind an MCP server, when catalogs have loaded it.
    fn integration_on(&self, _server: &ServerKey, _dir: &str, _id: &str) -> Option<Integration> {
        None
    }
    /// Opens `url` in the system browser.
    fn open_external(&mut self, url: &str, tx: &mut Tx) {
        harness_log::open_url(tx, url);
    }
    /// Schedules an off-thread server request, timer, or next-poll deferred reply.
    fn spawn_job(&mut self, job: McpJob);
    /// Schedules an off-thread server request, timer, or deferred reply on `server`.
    fn spawn_job_on(&mut self, server: &ServerKey, job: McpJob) {
        let _ = server;
        self.spawn_job(job);
    }
    /// Notified when an active MCP toggle for `dir` settles or times out (for new-session startup).
    fn on_toggle_settled(&mut self, dir: &str, attempt: Attempt, ok: bool, tx: &mut Tx) {
        let _ = (dir, attempt, ok, tx);
    }
    /// Notified when an active MCP toggle for `(server, dir)` settles or times out.
    fn on_toggle_settled_on(&mut self, server: &ServerKey, dir: &str, attempt: Attempt, ok: bool, tx: &mut Tx) {
        let _ = server;
        self.on_toggle_settled(dir, attempt, ok, tx);
    }
}

/// The MCP servers and their machine (Desktop's `McpState`, `mcp-machine.ts`): the toggles in
/// flight and the dialog's error view. Toggles and error views take attempts from `issued`, so
/// a result whose attempt the state no longer holds is stale.
#[derive(Default)]
pub struct Mcp {
    pub open: Option<Dialog>,
    /// Servers by `(server, folder)` (`""` for the server's default location).
    servers: HashMap<(ServerKey, String), Vec<McpServer>>,
    toggles: Vec<Toggle>,
    issued: Seq,
    /// The sign-in that also takes a pasted redirect URL.
    pub sign_in: Option<sign_in::SignIn>,
    /// Open sign-out confirmation dialog, independent of `open`.
    pub sign_out: Option<SignOut>,
}

impl Mcp {
    /// `dir`'s servers by name on `server`, once read.
    pub fn servers_on(&self, server: &ServerKey, dir: &str) -> Option<&[McpServer]> {
        self.servers.iter().find_map(|((s, d), v)| (s == server && d == dir).then_some(v.as_slice()))
    }

    /// All cached `(server, dir, list)` entries across servers.
    pub fn iter_servers(&self) -> impl Iterator<Item = (&ServerKey, &str, &[McpServer])> {
        self.servers.iter().map(|((s, d), v)| (s, d.as_str(), v.as_slice()))
    }

    /// A row's toggle is running on `server`: it takes no new toggle.
    pub fn is_busy_on(&self, server: &ServerKey, dir: &str, name: &str) -> bool {
        self.toggles.iter().any(|t| t.server == *server && t.dir == dir && t.name == name)
    }

    /// The toggles in flight in `dir` on `server`, which a new session there waits for (`toggling`).
    pub fn toggling_in_on(&self, server: &ServerKey, dir: &str) -> Vec<Attempt> {
        self.toggles.iter().filter(|t| t.server == *server && t.dir == dir).map(|t| t.attempt).collect()
    }

    /// Drops cached server lists and in-flight toggles for `server` when its connection is
    /// removed or replaced, leaving `open` and `sign_in` untouched so `OverlayStack` stays in sync.
    /// Returns each dropped toggle's `(dir, attempt)` so callers can settle waiting session starts.
    pub fn forget_server(&mut self, server: &ServerKey) -> Vec<(String, Attempt)> {
        self.servers.retain(|(s, _), _| s != server);
        let mut dropped = Vec::new();
        self.toggles.retain(|t| {
            if t.server != *server {
                return true;
            }
            dropped.push((t.dir.clone(), t.attempt));
            false
        });
        dropped
    }

    /// Reserves an in-flight toggle attempt for `(server, dir, name)` before a lazy chunk loads,
    /// returning `None` when a toggle is already running or the cached server is `Pending`.
    pub fn reserve_toggle(&mut self, server: ServerKey, dir: &str, name: &str) -> Option<Toggle> {
        let pending = self
            .servers_on(&server, dir)
            .and_then(|l| l.iter().find(|s| s.name == name))
            .is_some_and(|s| s.status == McpStatus::Pending);
        if pending || self.is_busy_on(&server, dir, name) {
            return None;
        }
        let toggle = Toggle { sign_out: false, server, dir: dir.to_owned(), name: name.to_owned(), attempt: self.issued.next() };
        self.toggles.push(toggle.clone());
        Some(toggle)
    }

    /// Removes a single pending toggle from the in-flight list (returning `true` if present),
    /// used when a deferred toggle's lazy Wasm chunk fails to load or its connection expires.
    pub fn clear_toggle(&mut self, toggle: &Toggle) -> bool {
        let before = self.toggles.len();
        self.toggles.retain(|t| t != toggle);
        self.toggles.len() != before
    }

    /// Whether the MCPs dialog currently shows a non-closed error detail view for `(server, dir)`.
    pub fn has_open_detail(&self, server: &ServerKey, dir: &str) -> bool {
        self.open
            .as_ref()
            .is_some_and(|o| o.server == *server && o.dir == dir && !matches!(o.detail, Detail::Closed))
    }

    /// Stores a fetched server list for `(server, dir)` and marks `tx` instant, without updating
    /// an open error detail view. Callers should check [`Self::has_open_detail`] via an untracked
    /// read first so replies for an open detail view route to [`apply_reply_on`] without bumping
    /// reactive state.
    pub fn insert_list(&mut self, server: &ServerKey, dir: String, list: Vec<McpServer>, tx: &mut Tx) {
        tx.instant();
        self.servers.insert((server.clone(), dir), list);
    }

    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    pub(crate) fn search_mut(&mut self) -> Option<&mut TextEdit> {
        self.open.as_mut().map(|open| &mut open.search)
    }

    pub(crate) fn sign_in_field_mut(&mut self) -> Option<&mut TextEdit> {
        self.sign_in.as_mut().map(|x| &mut x.field)
    }
}

/// `dir`'s servers by name on the active server, once read.
pub fn servers<'a>(host: &'a dyn McpHost, dir: &str) -> Option<&'a [McpServer]> {
    let server = host.active_server();
    host.mcp().servers_on(&server, dir)
}

/// A row's toggle is running on the active server: it takes no new toggle.
pub fn busy(host: &dyn McpHost, dir: &str, name: &str) -> bool {
    let server = host.active_server();
    host.mcp().is_busy_on(&server, dir, name)
}

/// The toggles in flight in `dir` on the active server, which a new session there waits for (`toggling`).
pub fn toggling_in(host: &dyn McpHost, dir: &str) -> Vec<Attempt> {
    let server = host.active_server();
    host.mcp().toggling_in_on(&server, dir)
}

/// Reads `dir`'s servers again on the active server.
pub fn sync(host: &mut dyn McpHost, dir: &str) {
    let server = host.active_server();
    sync_on(host, &server, dir);
}

/// Reads `dir`'s servers again on `server`.
pub fn sync_on(host: &mut dyn McpHost, server: &ServerKey, dir: &str) {
    host.spawn_job_on(
        server,
        McpJob::Server {
            delay: Duration::ZERO,
            request: McpRequest::ListServers { dir: dir.to_owned() },
        },
    );
}

/// Opens the MCPs dialog on the active session's or draft's folder, or closes it.
pub fn toggle_dialog(host: &mut dyn McpHost, tx: &mut Tx) {
    tx.instant();
    if host.mcp().open.is_some() {
        close_dialog(host, tx);
        return;
    }
    let dir = host.active_directory();
    open_dialog(host, dir, None, tx);
}

/// Opens the dialog on `dir` for the active server; `server` opens it straight on that server's error.
pub fn open_dialog(host: &mut dyn McpHost, dir: String, server: Option<&str>, tx: &mut Tx) {
    let target = host.active_server();
    open_dialog_on(host, target, dir, server, tx);
}

fn open_dialog_on(host: &mut dyn McpHost, server_key: ServerKey, dir: String, server: Option<&str>, tx: &mut Tx) {
    tx.instant();
    host.before_dialog_open();
    let mut search = TextEdit::new("");
    search.focused = server.is_none();
    sync_on(host, &server_key, &dir);
    host.mcp_mut().open = Some(Dialog { server: server_key, dir, search, active: None, detail: Detail::Closed });
    let return_focus = tx.focused().map(str::to_owned);
    host.on_overlay_opened(OVERLAY_ID, return_focus);
    if let Some(name) = server {
        open_detail_with(host, name, false);
    }
}

/// Closes the MCPs dialog, notifies `OverlayStack`, and restores composer focus when appropriate.
pub fn close_dialog(host: &mut dyn McpHost, tx: &mut Tx) {
    tx.instant();
    if host.mcp().open.is_none() {
        return;
    }
    // Its error view goes with it (`detail.closed`).
    host.mcp_mut().open = None;
    host.on_overlay_closed(OVERLAY_ID);
    host.auto_focus_composer(tx);
}

/// Closes an open MCP dialog (on permanent removal) and browser OAuth sign-in dialog targeting
/// `server`, without bumping `mcp_mut` when neither matches.
pub fn close_for_server(host: &mut dyn McpHost, server: &ServerKey, permanent: bool, tx: &mut Tx) {
    let Some(mcp) = host.mcp_untracked() else {
        return;
    };
    let close_open = permanent && mcp.open.as_ref().is_some_and(|o| host.same_peer_key(&o.server, server));
    let close_sign_in = mcp.sign_in.as_ref().is_some_and(|x| host.same_peer_key(&x.server, server));
    let close_confirm = mcp.sign_out.as_ref().is_some_and(|x| host.same_peer_key(&x.server, server));
    if !close_open && !close_sign_in && !close_confirm {
        return;
    }
    if close_confirm {
        close_sign_out(host, tx);
    }
    if close_sign_in {
        sign_in::close_for_server(host, permanent, tx);
    }
    if close_open {
        close_dialog(host, tx);
    }
}

/// The error view of `name`, opened from the list, while it has failed.
pub fn open_detail(host: &mut dyn McpHost, name: &str) {
    open_detail_with(host, name, true);
}

fn open_detail_with(host: &mut dyn McpHost, name: &str, focus: bool) {
    let effects = {
        let mcp = host.mcp_mut();
        let Some((server, dir)) = mcp.open.as_ref().map(|o| (o.server.clone(), o.dir.clone())) else { return };
        let list = mcp.servers_on(&server, &dir);
        let loaded = list.is_some();
        let status = list.and_then(|l| l.iter().find(|s| s.name == name)).map(|s| s.status.clone());
        let event = Event::DetailOpened { name, loaded, status: status.as_ref(), focus };
        step(mcp, event)
    };
    apply_effects(host, effects, &mut Tx::default());
}

/// Back or Escape in the error view.
pub fn close_detail(host: &mut dyn McpHost) {
    let effects = step(host.mcp_mut(), Event::DetailDismissed);
    apply_effects(host, effects, &mut Tx::default());
}

/// The error view's Copy error.
pub fn mark_copied(host: &mut dyn McpHost, error: String) {
    let _ = step(host.mcp_mut(), Event::DetailCopied { error });
}

/// Connects (`enabled`) or disconnects a server on the active server, or starts its sign-in
/// when it needs one (`mcp.tsx` `toggle`). One toggle per server at a time; a connecting server takes none.
pub fn toggle_server(host: &mut dyn McpHost, dir: &str, name: &str, enabled: bool) {
    let server = host.active_server();
    toggle_server_on(host, server, dir, name, enabled);
}

/// Connects (`enabled`) or disconnects a server on `server`, or starts its sign-in when it needs one.
pub fn toggle_server_on(host: &mut dyn McpHost, server: ServerKey, dir: &str, name: &str, enabled: bool) {
    let status = host.mcp().servers_on(&server, dir).and_then(|l| l.iter().find(|s| s.name == name)).map(|s| s.status.clone());
    let effects = step(host.mcp_mut(), Event::ToggleRequested { server, dir, name, enabled, status: status.as_ref() });
    apply_effects(host, effects, &mut Tx::default());
}

/// Dispatches a toggle previously reserved via [`Mcp::reserve_toggle`], reusing its [`Attempt`]
/// so waiting new-session starts settle when it completes. No-ops if `toggle` is no longer live.
pub fn run_reserved_toggle(host: &mut dyn McpHost, toggle: Toggle, enabled: bool, tx: &mut Tx) {
    if !host.mcp().toggles.contains(&toggle) {
        return;
    }
    tx.instant();
    run_operation(host, toggle.clone(), McpRequest::Toggle { toggle, enabled });
}

/// Asks before removing a server's stored credentials.
pub fn prompt_sign_out(host: &mut dyn McpHost, server: ServerKey, dir: &str, name: &str, tx: &mut Tx) {
    tx.instant();
    let was_open = host.mcp().sign_out.is_some();
    host.mcp_mut().sign_out = Some(SignOut { server, dir: dir.to_owned(), name: name.to_owned() });
    if !was_open {
        let return_focus = tx.focused().map(str::to_owned);
        host.on_overlay_opened(SIGN_OUT_OVERLAY_ID, return_focus);
    }
}

/// Closes the sign-out confirmation dialog without removing credentials.
pub fn close_sign_out(host: &mut dyn McpHost, tx: &mut Tx) {
    if host.mcp().sign_out.is_none() {
        return;
    }
    tx.instant();
    host.mcp_mut().sign_out = None;
    host.on_overlay_closed(SIGN_OUT_OVERLAY_ID);
    host.auto_focus_composer(tx);
}

/// Confirms and removes a server's stored credentials.
pub fn confirm_sign_out(host: &mut dyn McpHost, server: ServerKey, dir: &str, name: &str) {
    let status = host.mcp().servers_on(&server, dir).and_then(|l| l.iter().find(|s| s.name == name)).map(|s| s.status.clone());
    let effects = step(host.mcp_mut(), Event::SignOutConfirmed { server, dir, name, status: status.as_ref() });
    apply_effects(host, effects, &mut Tx::default());
}

/// Applies [`McpReply::ServersListed`] without pulling dialog error-view or OAuth transition code
/// when no MCP detail view is open for `(server, dir)`. Returns `Some(reply)` otherwise.
pub fn apply_list_reply_on(host: &mut dyn McpHost, server: &ServerKey, reply: McpReply, tx: &mut Tx) -> Option<McpReply> {
    match reply {
        McpReply::ServersListed { dir, result } => {
            let Ok(list) = result else { return None };
            if host.mcp_untracked().is_some_and(|m| m.has_open_detail(server, &dir)) {
                return Some(McpReply::ServersListed { dir, result: Ok(list) });
            }
            host.mcp_mut().insert_list(server, dir, list, tx);
            None
        }
        McpReply::None => None,
        other => Some(other),
    }
}

/// Applies a completed [`McpReply`] back onto `host` on the UI thread for the active server.
pub fn apply_reply(host: &mut dyn McpHost, reply: McpReply, tx: &mut Tx) {
    let server = host.active_server();
    apply_reply_on(host, &server, reply, tx);
}

/// Applies a completed [`McpReply`] back onto `host` on the UI thread for `server`.
pub fn apply_reply_on(host: &mut dyn McpHost, server: &ServerKey, reply: McpReply, tx: &mut Tx) {
    match reply {
        McpReply::ServersListed { dir, result } => {
            if let Ok(list) = result {
                tx.instant();
                apply_listed(host, server, &dir, list, tx);
            }
        }
        McpReply::ToggleSettled { toggle, outcome } => apply_settled(host, &toggle, outcome, tx),
        McpReply::ToggleTimedOut { toggle } => {
            let live = host.mcp().toggles.contains(&toggle);
            let effects = step(host.mcp_mut(), Event::ToggleTimedOut { toggle: &toggle });
            apply_effects(host, effects, tx);
            if live {
                host.on_toggle_settled_on(&toggle.server, &toggle.dir, toggle.attempt, false, tx);
            }
        }
        McpReply::SignInWaitingTimedOut { attempt } => sign_in::apply_waiting_timed_out(host, server, &attempt, tx),
        McpReply::SignInPolled { attempt, poll, outcome } => sign_in::apply_polled(host, server, &attempt, poll, outcome, tx),
        McpReply::SignInSubmitted { attempt, submit, result } => sign_in::apply_submitted(host, server, &attempt, submit, result, tx),
        McpReply::SignInSynced { dir, attempt, sync, result } => sign_in::apply_synced(host, server, &dir, &attempt, sync, result, tx),
        McpReply::SignInSyncTimedOut { attempt, sync } => sign_in::apply_sync_timed_out(host, server, &attempt, sync, tx),
        McpReply::None => {}
    }
}

/// mod+; toggles the dialog; Escape steps back from the error view, then closes.
pub fn key(host: &mut dyn McpHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if sign_in::key(host, ev, tx) {
        return true;
    }
    if host.mcp().sign_out.is_some() {
        if ev.key == Key::Escape {
            close_sign_out(host, tx);
            return true;
        }
        return false;
    }
    if host.can_toggle_shortcut() && host.is_toggle_bind(ev, tx) {
        toggle_dialog(host, tx);
        return true;
    }
    let detail_open = match &host.mcp().open {
        Some(open) => matches!(open.detail, Detail::Open { .. }),
        None => return false,
    };
    if ev.key == Key::Escape {
        if detail_open {
            tx.instant();
            close_detail(host);
        } else {
            close_dialog(host, tx);
        }
        return true;
    }
    view::list_key(host, ev, tx)
}

/// `dir`'s servers as `server` listed them; the error view follows its server.
pub(crate) fn apply_listed(host: &mut dyn McpHost, server: &ServerKey, dir: &str, list: Vec<McpServer>, tx: &mut Tx) {
    let effects = {
        let mcp = host.mcp_mut();
        mcp.servers.insert((server.clone(), dir.to_owned()), list);
        let Some(open) = mcp.open.as_ref().filter(|o| o.server == *server && o.dir == dir) else { return };
        let name = match &open.detail {
            Detail::Closed => return,
            Detail::Opening { name, .. } | Detail::Open { name, .. } => name.clone(),
        };
        let status = mcp.servers_on(server, dir).and_then(|l| l.iter().find(|s| s.name == name)).map(|s| s.status.clone());
        step(mcp, Event::ServerSynced { loaded: true, status: status.as_ref() })
    };
    apply_effects(host, effects, tx);
}

fn apply_effects(host: &mut dyn McpHost, effects: Vec<Effect>, tx: &mut Tx) {
    for effect in effects {
        match effect {
            Effect::RunToggle(toggle, enabled) => run_operation(host, toggle.clone(), McpRequest::Toggle { toggle, enabled }),
            Effect::RunSignOut(toggle) => run_operation(host, toggle.clone(), McpRequest::SignOut { toggle }),
            Effect::OpenExternal(url) => {
                if !host.is_headless() {
                    host.open_external(&url, tx);
                }
            }
            Effect::OpenSignIn { server, dir, name, integration, auth } => sign_in::open(host, server, dir, name, integration, auth, tx),
            Effect::Focus { search } => {
                if let Some(open) = host.mcp_mut().open.as_mut() {
                    open.search.focused = search;
                }
            }
            Effect::ToastFailed(message) => host.toast_fail(opencode_i18n::t!("common.requestFailed").to_owned(), message),
            Effect::CloseSignOut => close_sign_out(host, tx),
            Effect::ToastSignedOut(name) => host.toast_succeed(opencode_i18n::t!("dialog.mcp.signOut.done", name = name).to_owned(), String::new()),
            Effect::ToastTimedOut(name) => {
                host.toast_fail(opencode_i18n::t!("common.requestFailed").to_owned(), format!("{name} took too long to respond"));
            }
        }
    }
}

/// Runs one MCP mutation with the shared 60 s timeout.
fn run_operation(host: &mut dyn McpHost, toggle: Toggle, request: McpRequest) {
    let server = toggle.server.clone();
    if !host.can_write() {
        let error = opencode_i18n::t!("rune.jobs.readOnly").to_owned();
        host.spawn_job_on(
            &server,
            McpJob::Defer {
                reply: McpReply::ToggleSettled { toggle, outcome: ToggleOutcome::Threw(error) },
            },
        );
        return;
    }
    host.spawn_job_on(
        &server,
        McpJob::Timer {
            delay: Duration::from_secs_f64(TOGGLE_TIMEOUT_S),
            reply: McpReply::ToggleTimedOut { toggle: toggle.clone() },
        },
    );
    host.spawn_job_on(
        &server,
        McpJob::Server {
            delay: Duration::ZERO,
            request,
        },
    );
}

/// What toggle `toggle` came to: a sign-in it started, then its server's refreshed status.
fn apply_settled(host: &mut dyn McpHost, toggle: &Toggle, outcome: ToggleOutcome, tx: &mut Tx) {
    tx.instant();
    let mut auth_rejected = false;
    let (event, list) = match outcome {
        ToggleOutcome::Threw(error) => (Event::ToggleFailed { toggle, error, server: false }, None),
        ToggleOutcome::Listed { list, started } => {
            if let Some((integration, auth)) = started {
                if auth.paste && host.mcp().toggles.contains(toggle) && sign_in::blocks_open(host, &toggle.server, &integration, &auth.attempt) {
                    sign_in::cancel_attempt(host, &toggle.server, toggle.dir.clone(), integration, auth.attempt);
                    auth_rejected = true;
                } else {
                    let effects = step(host.mcp_mut(), Event::ToggleAuthorizing { toggle, integration, auth });
                    apply_effects(host, effects, tx);
                }
            }
            // Signing out of an already-failed server succeeds when the request succeeds.
            let failed = (!toggle.sign_out).then(|| {
                list.iter().find(|x| x.name == toggle.name).and_then(|x| match &x.status {
                    McpStatus::Failed(e) => Some(e.clone()),
                    _ => None,
                })
            }).flatten();
            let event = match failed {
                Some(error) => Event::ToggleFailed { toggle, error, server: true },
                None => Event::ToggleSucceeded { toggle },
            };
            (event, Some(list))
        }
    };
    let live = host.mcp().toggles.contains(toggle);
    let ok = matches!(event, Event::ToggleSucceeded { .. }) && !auth_rejected;
    let effects = step(host.mcp_mut(), event);
    apply_effects(host, effects, tx);
    if live {
        host.on_toggle_settled_on(&toggle.server, &toggle.dir, toggle.attempt, ok, tx);
    }
    match list {
        Some(list) => apply_listed(host, &toggle.server, &toggle.dir, list, tx),
        None => {
            if let Some(list) = host.mcp().servers_on(&toggle.server, &toggle.dir).map(<[McpServer]>::to_vec) {
                apply_listed(host, &toggle.server, &toggle.dir, list, tx);
            }
        }
    }
}

pub(crate) fn clear_active(host: &mut dyn McpHost, tx: &mut Tx) {
    tx.instant();
    if let Some(o) = host.mcp_mut().open.as_mut() {
        o.active = None;
    }
}

pub(crate) fn set_active_on_hover(host: &mut dyn McpHost, name: &str, inside: bool, tx: &mut Tx) {
    if inside && let Some(o) = host.mcp_mut().open.as_mut() {
        tx.instant();
        o.active = Some(name.to_owned());
    }
}

pub(crate) fn open_error_from_row(host: &mut dyn McpHost, server: &ServerKey, dir: &str, name: &str, tx: &mut Tx) {
    tx.instant();
    if host.mcp().open.as_ref().is_some_and(|o| o.server == *server && o.dir == dir) {
        open_detail(host, name);
    } else {
        open_dialog_on(host, server.clone(), dir.to_owned(), Some(name), tx);
    }
}

pub(crate) fn toggle_from_ui(host: &mut dyn McpHost, server: &ServerKey, dir: &str, name: &str, enabled: bool, tx: &mut Tx) {
    tx.instant();
    toggle_server_on(host, server.clone(), dir, name, enabled);
}

pub(crate) fn confirm_sign_out_from_ui(host: &mut dyn McpHost, server: &ServerKey, dir: &str, name: &str, tx: &mut Tx) {
    tx.instant();
    confirm_sign_out(host, server.clone(), dir, name);
}

pub(crate) fn close_detail_from_ui(host: &mut dyn McpHost, tx: &mut Tx) {
    tx.instant();
    close_detail(host);
}

pub(crate) fn copy_error(host: &mut dyn McpHost, details: &str, error: String, tx: &mut Tx) {
    tx.copy(details.to_owned());
    mark_copied(host, error);
}

pub(crate) fn detail_busy(host: &dyn McpHost, server: &ServerKey, dir: &str, name: &str) -> bool {
    let mcp = host.mcp();
    mcp.is_busy_on(server, dir, name)
        || mcp.servers_on(server, dir).and_then(|l| l.iter().find(|m| m.name == name)).is_some_and(|m| m.status == McpStatus::Pending)
}
