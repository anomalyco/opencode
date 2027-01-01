//! Native `browse` relay integration (OpenCode browser unification):
//! - [`install`]: silent discovery, `--no-setup` background install, and one-time live `PUT`
//!   registration on open local server folders.
//! - [`relay`]: process-wide single outbound `ws://127.0.0.1:<port>/in-app` connection & hub.
//! - [`driver`]: UI-thread RPC execution (`tabs.*`, `cdp.send`) with lazy CEF boot and `preview.rs`
//!   confinement.
//! - [`remote_mcp`]: remote-server `/api/experimental/client-mcp?name=browse` stdio bridge with
//!   loopback URL guard.
//! - [`pairing`]: dismissible one-click external browser pairing banner (after cookie import).

mod driver;
mod hold;
pub mod install;
mod nav;
pub mod pairing;
pub mod paths;
pub mod relay;
pub mod remote_mcp;
mod sessions;

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use opencode_kernel::Slot;
use opencode_kit::client::Server;
use opencode_kit::servers::ServerKey;
use rune::time::Instant;
use rune::{Tx, Waker};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::json;

use self::driver::{OwnedTab, PendingCdp, PendingOpen};
use self::hold::{BrowseHoldManager, BrowseWakeHandle};
pub use self::pairing::{BannerGate, PairingRuntime, PairingState};
pub use self::relay::{BrowseFolder, any_owned_tabs};
pub use self::sessions::is_valid_session_id;
use self::relay::{WindowMail, alloc_window_id, global_hub};
use crate::host::{AgentTabTarget, BrowserSurfaceHost};

pub static BROWSE_BRIDGE: Slot<BrowseWindowState> = Slot::new();

/// Object-safe host boundary for the `browse` bridge and per-server remote tunnel manager.
pub trait BrowseHost: BrowserSurfaceHost {
    fn browse_untracked(&self) -> &BrowseWindowState;
    fn browse_mut(&mut self) -> &mut BrowseWindowState;
    /// True when this window may connect to the local `browse` relay (false in headless, stage,
    /// fixture, demo, isolated-root, Drive, and CI runs).
    fn browse_enabled(&self) -> bool;
    /// Build channel (`OPENCODE_RUNE_BUILD_CHANNEL`, e.g. `"stable"`, `"dev"`, `"local"`).
    fn build_channel(&self) -> &'static str;
    /// Resolves `sid` across active and parked servers, returning `(server_key, root_sid, dir)`
    /// only when `sid` or its `root_sid` is actually open in this Desktop window.
    fn find_session_owner(&self, sid: &str) -> Option<(ServerKey, String, String)>;
    /// Narrow structural stamp gating [`Self::open_sessions_snapshot`] and `preferInApp`.
    fn browse_sessions_stamp(&self) -> u64;
    /// Open `(session_id, root_session_id)` pairs in this window (route, non-draft tabs, and
    /// their known subagents).
    fn open_sessions_snapshot(&self) -> Vec<(String, String)>;
    /// Narrow structural stamp gating [`Self::open_folders_snapshot`].
    fn browse_folders_stamp(&self) -> u64;
    /// Currently active/busy folders across local and remote servers (matching `rune_mcp`).
    fn open_folders_snapshot(&self) -> Vec<BrowseFolder>;
    /// Returns the live [`Server`] handle for `key` across active and parked servers.
    fn live_server_for_key(&self, key: &ServerKey) -> Option<Server>;
    /// Starts (if needed) the per-server remote browser tunnel for `server_key`.
    fn ensure_remote_tunnel(&mut self, server_key: &ServerKey);
    /// Grants remote browser tunnel egress for `url` on `server_key`.
    fn grant_remote_navigation(&self, server_key: &ServerKey, sid: Option<&str>, url: &str);
    /// Opens an agent-driven web or preview tab in `sid`'s root session strip.
    fn open_browse_tab(
        &mut self,
        server: &ServerKey,
        sid: &str,
        target: AgentTabTarget,
        focus: bool,
    ) -> Option<u64>;
    /// Closes a tab silently from its strip and `BrowserHost`.
    fn close_browse_tab(&mut self, server: &ServerKey, sid: &str, tab_id: u64, tx: &mut Tx);
}

/// Per-window state stored in [`BROWSE_BRIDGE`] (`StateSlots`, zero `struct App` fields).
pub struct BrowseWindowState {
    window_id: u64,
    tx: Sender<WindowMail>,
    rx: Receiver<WindowMail>,
    has_mail: Arc<AtomicBool>,
    owned_tabs: FxHashMap<u64, OwnedTab>,
    pending_opens: Vec<PendingOpen>,
    pending_cdp: Vec<PendingCdp>,
    holds: BrowseHoldManager,
    wake: BrowseWakeHandle,
    last_folders_stamp: Cell<Option<u64>>,
    last_sessions_stamp: Cell<Option<u64>>,
    last_tabs_seq: Cell<u64>,
    last_store_gen: Cell<u64>,
    /// Bounded set of subagent session IDs whose own children have already been requested once.
    queried_children: RefCell<FxHashSet<String>>,
    started: bool,
    pub(crate) tunnels: crate::tunnel::RemoteTunnelManager,
}

impl Default for BrowseWindowState {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self {
            window_id: alloc_window_id(),
            tx,
            rx,
            has_mail: Arc::new(AtomicBool::new(false)),
            owned_tabs: FxHashMap::default(),
            pending_opens: Vec::new(),
            pending_cdp: Vec::new(),
            holds: BrowseHoldManager::default(),
            wake: BrowseWakeHandle::default(),
            last_folders_stamp: Cell::new(None),
            last_sessions_stamp: Cell::new(None),
            last_tabs_seq: Cell::new(0),
            last_store_gen: Cell::new(u64::MAX),
            queried_children: RefCell::new(FxHashSet::default()),
            started: false,
            tunnels: crate::tunnel::RemoteTunnelManager::default(),
        }
    }
}

impl Drop for BrowseWindowState {
    fn drop(&mut self) {
        global_hub().unregister_window(self.window_id);
    }
}

impl BrowseWindowState {
    /// Records `sid` as queried for nested subagent children; returns `true` at most once per
    /// session ID up to a hard cap of 256 per window.
    pub fn mark_children_queried(&self, sid: &str) -> bool {
        const MAX_QUERIED_CHILDREN: usize = 256;
        let mut set = self.queried_children.borrow_mut();
        if set.len() >= MAX_QUERIED_CHILDREN || set.contains(sid) {
            return false;
        }
        set.insert(sid.to_owned())
    }

    /// Approximate heap bytes retained by this window's `browse` bridge state.
    pub fn retained_bytes(&self) -> usize {
        self.owned_tabs.capacity().saturating_mul(size_of::<(u64, OwnedTab)>())
            + self.pending_opens.capacity().saturating_mul(size_of::<PendingOpen>())
            + self.pending_cdp.capacity().saturating_mul(size_of::<PendingCdp>())
    }
}

/// Registers this window with the process-wide `BrowseHub`.
pub fn setup(app: &mut dyn BrowseHost, waker: Waker) {
    let (wid, tx, has_mail) = {
        let st = app.browse_untracked();
        (st.window_id, st.tx.clone(), Arc::clone(&st.has_mail))
    };
    app.browse_mut().tunnels.set_waker(waker.clone());
    app.browser_mut().browse_window_id = wid;
    let enabled = app.browse_enabled();
    pairing::sync_gate_on_setup(app, enabled);
    global_hub().register_window(wid, tx, waker, has_mail);
}

/// Called once launch settles (`launch::engine_fetch`) to start silent discovery/install and the
/// single outbound `/in-app` relay connection. No-op in headless/fixture/stage/CI runs.
pub fn start_after_launch(app: &mut dyn BrowseHost) {
    if !app.browse_enabled() || app.browse_untracked().started {
        return;
    }
    app.browse_mut().started = true;
    pairing::sync_gate_on_setup(app, true);
    sync_folders_if_changed(app);
    sync_sessions_if_changed(app);
    global_hub().start(app.build_version(), app.build_channel(), true);
}

/// Cleans up this window's registrations on window close.
pub fn dispose_window(app: &mut dyn BrowseHost) {
    let wid = app.browse_untracked().window_id;
    driver::clear_window_bindings(app);
    crate::tunnel::close_all_tunnels(app);
    global_hub().unregister_window(wid);
}

fn sync_folders_if_changed(app: &dyn BrowseHost) {
    let stamp = app.browse_folders_stamp();
    let st = app.browse_untracked();
    if st.last_folders_stamp.get() == Some(stamp) {
        return;
    }
    st.last_folders_stamp.set(Some(stamp));
    let folders = app.open_folders_snapshot();
    global_hub().update_window_folders(st.window_id, folders);
}

fn sync_sessions_if_changed(app: &dyn BrowseHost) {
    let stamp = app.browse_sessions_stamp();
    let st = app.browse_untracked();
    if st.last_sessions_stamp.get() == Some(stamp) {
        return;
    }
    st.last_sessions_stamp.set(Some(stamp));
    // Agent browsing defaults to `in-app` in Desktop; `Open links in` only governs clicked links.
    let sessions = app.open_sessions_snapshot();
    global_hub().update_window_sessions(st.window_id, true, sessions);
}

/// Per-frame poll system (`browse_bridge.poll`), gated on lock-free flags and narrow stamps.
pub fn poll(app: &mut dyn BrowseHost, tx: &mut Tx) -> bool {
    crate::tunnel::sync_remote_tunnels(app);
    let owned_any = any_owned_tabs();
    if !owned_any && app.browser_untracked().host.has_cdp_events() {
        let pre_ver = app.browser_cell().1;
        app.browser_mut().host.clear_cdp_events();
        let post_ver = app.browser_cell().1;
        app.absorb_non_semantic_bump(pre_ver, post_ver);
    }
    let next_tunnel = app.browse_untracked().tunnels.next_wake();
    if !app.browse_enabled() {
        if let Some(due) = next_tunnel {
            tx.wake_after(due.saturating_duration_since(Instant::now()));
        }
        return false;
    }
    sync_folders_if_changed(app);
    sync_sessions_if_changed(app);

    let has_mail = app.browse_untracked().has_mail.load(Ordering::Acquire);
    let has_pending = !app.browse_untracked().pending_opens.is_empty()
        || !app.browse_untracked().pending_cdp.is_empty();
    let has_owned = !app.browse_untracked().owned_tabs.is_empty();
    let tabs_seq = app.browser_untracked().host.tabs_seq();
    let tabs_changed = has_owned && app.browse_untracked().last_tabs_seq.get() != tabs_seq;
    let has_cdp = owned_any && app.browser_untracked().host.has_cdp_events();
    let store_gen = app.store_generation();
    let store_changed = app.browse_untracked().last_store_gen.get() != store_gen;
    let pairing_active = !matches!(
        app.prompts_untracked().pairing.state,
        PairingState::Hidden | PairingState::Dismissed
    );
    let has_holds = !app.browse_untracked().holds.is_empty();
    let wake_armed = app.browse_untracked().wake.is_armed();
    let retry_at = global_hub().install_retry_at();

    if !has_mail && !has_pending && !tabs_changed && !has_cdp && !store_changed && !pairing_active && !has_holds && !wake_armed && retry_at.is_none() && next_tunnel.is_none() {
        return false;
    }

    let now = Instant::now();
    if !has_mail
        && !has_pending
        && !tabs_changed
        && !has_cdp
        && !store_changed
        && !pairing_active
        && retry_at.is_none_or(|due| now < due)
        && !app.browse_untracked().holds.has_due_work(now)
    {
        let earliest = [app.browse_untracked().holds.next_wake(), retry_at, next_tunnel].into_iter().flatten().min();
        app.browse_untracked().wake.sync(now, earliest, tx);
        return false;
    }
    let mut changed = false;

    if retry_at.is_some_and(|due| now >= due) {
        global_hub().maybe_retry_install(now, true);
    }

    if store_changed {
        app.browse_untracked().last_store_gen.set(store_gen);
        if matches!(app.prompts_untracked().pairing.state, PairingState::Hidden)
            && let Some(bin) = global_hub().ready_binary()
        {
            pairing::maybe_check(app, &bin);
        }
    }

    if has_mail {
        let mut batch = Vec::new();
        {
            let st = app.browse_untracked();
            st.has_mail.store(false, Ordering::SeqCst);
            while batch.len() < 64
                && let Ok(mail) = st.rx.try_recv()
            {
                batch.push(mail);
            }
            if batch.len() == 64 {
                st.has_mail.store(true, Ordering::Release);
            }
        }
        for mail in batch {
            changed |= driver::handle_mail(app, mail, now, tx);
        }
    }

    if has_cdp && driver::drain_cdp_events(app) {
        tx.wake_after(std::time::Duration::ZERO);
    }

    changed |= driver::step_pending_opens(app, now, Some(tx));
    driver::step_pending_cdp(app, now);

    if tabs_changed {
        app.browse_untracked().last_tabs_seq.set(tabs_seq);
        driver::sync_owned_tab_health(app);
    }

    let next_hold = hold::sync(app, now);
    changed |= pairing::poll(app, now);

    // Arm one keyed wake for the earliest active deadline (zero busy-polling when quiet).
    let next_open = app.browse_untracked().pending_opens.iter().map(|p| p.deadline).min();
    let next_cdp = app.browse_untracked().pending_cdp.iter().map(PendingCdp::next_wake).min();
    let next_pair = app.prompts_untracked().pairing.state.next_wake();
    let next_retry = global_hub().install_retry_at();
    let next_tunnel = app.browse_untracked().tunnels.next_wake();
    let earliest = [next_open, next_cdp, next_hold, next_pair, next_retry, next_tunnel].into_iter().flatten().min();
    app.browse_untracked().wake.sync(now, earliest, tx);

    changed
}

/// Notifies the `/in-app` relay when a tab owned by `browse` is closed.
#[inline]
pub fn on_tab_closed(window_id: u64, tab_id: u64) {
    if window_id == 0 || !any_owned_tabs() {
        return;
    }
    if let Some(target_id) = global_hub().unregister_tab(window_id, tab_id) {
        global_hub().emit_event("tabs.closed", json!({ "targetId": target_id }));
    }
}

/// Notifies the `/in-app` relay when an owned tab opens a popup tab.
pub fn on_popup_opened(window_id: u64, opener_tab_id: u64, new_tab_id: u64, url: &str) {
    if window_id == 0 || !any_owned_tabs() {
        return;
    }
    let hub = global_hub();
    let Some(opener_target) = hub.target_for_tab(window_id, opener_tab_id) else {
        return;
    };
    let target_id = hub.register_tab(window_id, new_tab_id);
    hub.notify_popup_opened(window_id, opener_tab_id, new_tab_id, target_id.clone());
    hub.emit_event(
        "tabs.opened",
        json!({
            "targetId": target_id,
            "openerTargetId": opener_target,
            "url": url,
        }),
    );
}
