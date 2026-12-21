//! Finding, downloading, starting and connecting to the engine over its Unix socket. The UI
//! thread only hands the work to a thread: the socket, the install's folder and the spawn are
//! touched there.

use std::sync::{Arc, Mutex, PoisonError};

use crate::client::{BrowserHost, notify_win_startup_tier_gate};
use crate::installer::{self, EngineStatus, Fault};
use crate::machine::{ConnectOrigin, EngineEffect, EngineEvent};
use crate::prefetch::Mode;
use crate::profile;
use crate::transport::{
    AttachExisting, Link, MuxKey, UnixStream, connect_gate, has_live_session_for_sock,
    is_sock_preserved, spawn_and_attach, try_attach_existing, wire_stream,
};

impl BrowserHost {
    /// Nothing is looked for until a page needs the engine (`EngineStatus::Unchecked`), unless
    /// this build has no engine source, trust rule or binary override at all (`Fault::NotPublished`).
    pub(crate) fn initial_status() -> EngineStatus {
        if Self::engine_configured() {
            EngineStatus::Unchecked
        } else {
            EngineStatus::Failed(Fault::NotPublished.into())
        }
    }

    /// Once a launch is over (the app drew its first frame and takes input): unless an engine
    /// this build accepts is installed, the process's one download job fetches, checks and
    /// installs it now, quietly, on its own background-priority thread, so the first page finds
    /// it there (a fresh install, or an app update that wants a newer engine revision). It reads
    /// the engine's folder first and asks the source nothing when the engine is there. Nothing
    /// shows and no engine process starts; a page that opens meanwhile joins the same download
    /// and shows its progress. A source with no engine for this build is `NotPublished` before
    /// the first link is clicked, and is read again every hour.
    pub fn fetch_in_background(&self) {
        if self.status() != EngineStatus::Unchecked || !crate::source::configured() {
            return;
        }
        rune::marks::mark("browser.engine.probe");
        self.prefetch.start(Mode::Launch, &self.shared, self.message_waker());
        rune::marks::mark("browser.engine.probe.spawned");
    }

    /// The network changed: a quiet download that waits for it tries again now.
    pub fn network_changed(&self) {
        self.prefetch.network_changed();
    }

    /// A transient fault (the engine crashed, hung or ran out of memory) must not brick page
    /// commands: spawn one fresh engine the first time a command meets it, so the tabs the last
    /// one had open again in it. Permanent faults (nothing published, a damaged install, an OS
    /// that refused to start it) are left to the person, and a respawn that dies before it is
    /// `Ready` spends the guard for a minute, so a crash loop surfaces its fault instead of
    /// spawning on every command.
    ///
    /// Call this only where a command starts, never mid-command: a respawn during a command would
    /// reopen its tab underneath it.
    pub fn recover_transient_fault(&mut self) -> bool {
        let EngineStatus::Failed(failure) = self.status() else {
            return false;
        };
        if !failure.fault.is_transient() || !self.fault_recovery.admit(rune::time::Instant::now()) {
            return false;
        }
        rune::marks::mark("browser.engine.recover");
        self.start_install();
        true
    }

    /// Starts (or retries) the engine: connects to this app's running one, starts the installed
    /// one, or downloads it first (a download already running goes on at full speed instead).
    /// Queued tabs open once it's ready (`poll`).
    pub fn start_install(&mut self) {
        // One that stopped answering is ended: its pages open again in a new one.
        let end_hung = self.shared.lock().unwrap_or_else(PoisonError::into_inner).step(EngineEvent::EndHung);
        if let EngineEffect::EndHung { kill_sidecar, sock, outbox } = end_hung {
            self.preview_chunk_budget.reset_all();
            let binding = self.mux_binding.lock().unwrap_or_else(PoisonError::into_inner).take_bound();
            if let Some(binding) = binding {
                binding.end_hung();
            } else {
                if let Some(sidecar) = kill_sidecar {
                    crate::transport::kill_sidecar(sidecar);
                }
                if let Some(tx) = outbox {
                    tx.send(crate::protocol::HostMsg::Shutdown).ok();
                }
                let profile = profile::for_spawn(self.profile_dir.as_deref());
                if let Some(sock) = sock.or_else(|| self.engine_socket().ok())
                    && !has_live_session_for_sock(&sock, profile.as_deref())
                {
                    std::fs::remove_file(sock).ok();
                }
            }
        }
        if self.is_connected() || self.status() == EngineStatus::Connecting {
            return;
        }
        self.requeue_tabs();
        self.connect(Start::ForPage);
    }

    /// A page is likely within `hold` (the pointer on a launcher for one, an agent's turn): the
    /// installed engine's process starts now, so the page doesn't wait for it, and it stops again
    /// once `hold` passes with no tab opened. Nothing starts while a live engine tab is open, an
    /// engine runs or starts, or none is installed, and nothing downloads. Scheduled on the shared
    /// timer instead of a dedicated sleeping thread; the next call's hold replaces it.
    pub fn prepare(&mut self, hold: std::time::Duration) {
        if self.has_engine_tabs() || !matches!(self.status(), EngineStatus::Unchecked | EngineStatus::Installed | EngineStatus::Ready | EngineStatus::Connecting) {
            return;
        }
        rune::marks::mark("browser.engine.prepare");
        if !self.is_connected() && self.status() != EngineStatus::Connecting {
            self.connect(Start::Only);
        }
        self.arm_idle_hold(hold);
    }

    /// Starts or recovers the engine for an explicit profile maintenance action (cookie import or
    /// clear), escalating a missing, paused, or background install to urgent and arming an idle
    /// shutdown hold when no live engine tab keeps it alive.
    pub fn prepare_for_maintenance(&mut self, hold: std::time::Duration) {
        if matches!(self.status(), EngineStatus::Unsupported) {
            return;
        }
        if matches!(self.status(), EngineStatus::Failed(_)) {
            self.recover_transient_fault();
        }
        self.ensure_connected();
        if !self.has_engine_tabs() && !matches!(self.status(), EngineStatus::Failed(_)) {
            self.arm_idle_hold(hold);
        }
    }

    fn arm_idle_hold(&self, hold: std::time::Duration) {
        use std::sync::atomic::Ordering;
        let call = self.prepared.fetch_add(1, Ordering::Relaxed) + 1;
        if self.keep_engine {
            return;
        }
        let (opened, prepared, shared, mux_binding, preview_chunk_budget) = (
            self.opened.clone(),
            self.prepared.clone(),
            self.shared.clone(),
            self.mux_binding.clone(),
            self.preview_chunk_budget.clone(),
        );
        let sock = self.engine_socket().ok();
        let profile = profile::for_spawn(self.profile_dir.as_deref());
        let tabs = opened.load(Ordering::Relaxed);
        rune::task::spawn_after("opencode-browser-hold", hold, move || {
            if prepared.load(Ordering::Relaxed) == call && opened.load(Ordering::Relaxed) == tabs {
                // Hold `mux_binding -> shared` (matching `MuxSession::attach_client`) so a
                // concurrent reconnect or relaunch preserve cannot swap the binding between
                // `Unprepare` and `take_bound`.
                let (old_gen, effect, binding) = {
                    let mut slot = mux_binding.lock().unwrap_or_else(PoisonError::into_inner);
                    if slot.is_preserved() {
                        return;
                    }
                    let mut s = shared.lock().unwrap_or_else(PoisonError::into_inner);
                    if s.has_tabs {
                        return;
                    }
                    let old_gen = s.generation;
                    let effect = s.step(EngineEvent::Unprepare);
                    let binding = if matches!(effect, EngineEffect::Shutdown { outbox: Some(_), .. }) {
                        slot.take_bound()
                    } else {
                        None
                    };
                    drop(s);
                    drop(slot);
                    (old_gen, effect, binding)
                };
                // Scope to `old_gen`: this hold task lacks `&mut BrowserHost`, so a
                // reconnect can establish a newer generation after both locks are released.
                if matches!(effect, EngineEffect::Shutdown { .. }) {
                    notify_win_startup_tier_gate();
                    preview_chunk_budget.reset_generation(old_gen);
                }
                if let EngineEffect::Shutdown { outbox: Some(tx), sock: active_sock, .. } = effect {
                    rune::marks::mark("browser.engine.unprepared");
                    if let Some(binding) = binding {
                        binding.detach_unprepare();
                        drop(tx);
                    } else {
                        let target = active_sock.or(sock);
                        let target_preserved = target
                            .as_deref()
                            .is_some_and(|s| is_sock_preserved(s, profile.as_deref()));
                        if !target_preserved {
                            if let Some(sock) = target
                                && !has_live_session_for_sock(&sock, profile.as_deref())
                            {
                                std::fs::remove_file(sock).ok();
                            }
                            tx.send(crate::protocol::HostMsg::Shutdown).ok();
                        }
                    }
                }
            }
        })
        .ok();
    }

    /// The first page of the run is open on a running engine: a newer release the source offers
    /// downloads beside it, quietly, for its next start. Once a run; before that page, a launch
    /// that found its engine installed asked the source nothing.
    pub(crate) fn check_for_update_once(&mut self) {
        let has_tabs = !self.tabs.is_empty();
        if !self.update_check.is_pending() || !has_tabs {
            return;
        }
        if !self.update_check.step(has_tabs, self.status() == EngineStatus::Ready) {
            return;
        }
        self.prefetch.start(Mode::Update, &self.shared, self.waker.clone());
    }

    pub(crate) fn ensure_connected(&mut self) {
        if self.is_connected() {
            return;
        }
        match self.status() {
            EngineStatus::Connecting | EngineStatus::Failed(_) => {}
            // A tab waits for the download running in the background: let it finish, at full speed.
            EngineStatus::Downloading { .. } | EngineStatus::Verifying | EngineStatus::Paused(_) => self.prefetch.start(Mode::Urgent, &self.shared, self.message_waker()),
            _ => self.connect(Start::ForPage),
        }
    }

    pub(crate) fn engine_socket(&self) -> Result<std::path::PathBuf, &'static str> {
        self.socket_override.as_deref().map_or_else(installer::try_socket_path, installer::custom_socket)
    }

    /// Spawns a fresh engine without attempting to reuse a pre-existing socket (used once after a
    /// pre-existing socket closed before answering `Ready`).
    pub(crate) fn connect_fresh(&mut self) {
        self.connect(Start::FreshForPage);
    }

    /// Hands the connect to a thread: this app's running engine (a UI hot reload), else the
    /// installed one, started, else a download that a page waits for.
    fn connect(&mut self, start: Start) {
        self.sync_has_tabs();
        let effect = {
            let mut s = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
            s.step(EngineEvent::BeginConnect)
        };
        let EngineEffect::Generation(generation) = effect else {
            return;
        };
        notify_win_startup_tier_gate();
        self.preview_chunk_budget.reset_all();
        self.cdp_responses.clear();
        self.cdp_response_order.clear();
        self.cancelled_cdp.clear();
        self.clear_cdp_events();
        let profile = profile::for_spawn(self.profile_dir.as_deref());
        let sock = match installer::socket_path_or_fault(self.socket_override.as_deref()) {
            Ok(path) => path,
            Err(fault) => {
                crate::engine_log::log(profile.as_deref(), &format!("browser socket rejected: {fault}"));
                self.shared.lock().unwrap_or_else(PoisonError::into_inner).step(EngineEvent::LinkStatus {
                    generation,
                    status: EngineStatus::Failed(fault.into()),
                });
                return;
            }
        };
        let mux_key = MuxKey::new(&sock, profile.as_deref());
        self.record_launched_extensions();
        let extension_args = self.startup_extension_args();
        let link = Link {
            generation,
            shared: self.shared.clone(),
            inbox_tx: self.inbox_tx.clone(),
            surfaces: self.surfaces.clone(),
            waker: self.message_waker.clone().or_else(|| self.waker.clone()),
            mux_key,
            mux_binding: self.mux_binding.clone(),
            mux_slot: Arc::new(Mutex::new(None)),
            sock: sock.clone(),
            profile: profile.clone(),
            stderr: None,
            opens: self.pending_open_msgs(),
            extension_args,
            profile_permissions: self.site_permissions.list().to_vec(),
            preview_chunk_budget: self.preview_chunk_budget.clone(),
            software_frames: self.prefers_software_frames(),
            cpu_pixels_mode: self.cpu_pixels_mode.clone(),
            #[cfg(target_os = "linux")]
            dmabuf_pools: self.dmabuf_pools.clone(),
            cpu_slots: self.cpu_slots.clone(),
        };
        let prefetch = self.prefetch.clone();
        let spawned = std::thread::Builder::new().name("opencode-browser-connect".into()).spawn(move || {
            if !link.current() {
                return;
            }
            let gate = connect_gate(&link.mux_key);
            let connect_guard = gate.lock().unwrap_or_else(PoisonError::into_inner);
            if !link.current() || is_sock_preserved(&sock, profile.as_deref()) {
                return;
            }
            match try_attach_existing(&link, start == Start::FreshForPage, &connect_guard) {
                AttachExisting::Attached => {
                    crate::engine_log::log(
                        link.profile.as_deref(),
                        &format!("gen={generation} attach-mux sock={}", sock.display()),
                    );
                    return;
                }
                AttachExisting::Preserved => return,
                AttachExisting::Miss => {}
            }
            if start != Start::FreshForPage
                && let Ok(stream) = UnixStream::connect(&sock)
            {
                crate::engine_log::log(
                    link.profile.as_deref(),
                    &format!("gen={generation} attach-existing sock={}", sock.display()),
                );
                let _ = wire_stream(stream, None, &link, ConnectOrigin::Reused, None, None, &connect_guard);
                return;
            }
            let Some(profile) = profile else {
                return link.set(EngineStatus::Failed(Fault::Dirs(installer::NO_DIRS).into()));
            };
            // Acquire and hold the shared version lock before spawning so a concurrent cleaner
            // cannot rename the selected folder; retry once if a cleaner just superseded it.
            let mut attempt = 0;
            let engine = loop {
                let Some(candidate) = installer::installed() else {
                    if start == Start::Only {
                        return link.set(EngineStatus::NotInstalled);
                    }
                    // The launch's quiet download, when it runs, is the one this page joins.
                    return prefetch.start(Mode::Urgent, &link.shared, link.waker.clone());
                };
                let Some(version) = candidate.version else {
                    break candidate;
                };
                let Some(root) = installer::try_engines_root() else {
                    return link.set(EngineStatus::Failed(Fault::Dirs(installer::NO_DIRS).into()));
                };
                match installer::pin_active_version(&root, version) {
                    Ok(()) => break candidate,
                    Err(_) if attempt == 0 => {
                        attempt += 1;
                    }
                    Err(why) => {
                        crate::engine_log::log(
                            link.profile.as_deref(),
                            &format!("gen={generation} pin-failed version={version}: {why}"),
                        );
                        if start == Start::Only {
                            return link.set(EngineStatus::Installed);
                        }
                        return link.set(EngineStatus::Failed(
                            Fault::Launch(format!("couldn't lock browser engine {version}: {why}")).into(),
                        ));
                    }
                }
            };
            rune::marks::mark("browser.engine.spawn");
            spawn_and_attach(&engine, &sock, &profile, None, &link, &connect_guard);
            drop(connect_guard);
            // Earlier versions this one replaces, now nothing starts them (for a page only: an
            // engine started ahead of one leaves the folder alone).
            if matches!(start, Start::ForPage | Start::FreshForPage)
                && let Some(version) = engine.version
                && let Some(root) = installer::try_engines_root()
            {
                installer::remove_old(&root, version);
            }
        });
        if spawned.is_err() {
            self.shared.lock().unwrap_or_else(PoisonError::into_inner).step(EngineEvent::LinkStatus {
                generation,
                status: EngineStatus::Failed(Fault::Launch("no thread to start it on".to_owned()).into()),
            });
        }
    }
}

/// How long a respawn that died before `Ready` waits before one may be tried again.
const RECOVERY_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(60);

/// Whether the automatic respawn from a transient engine fault may run
/// (`BrowserHost::recover_transient_fault`).
///
/// One automatic respawn per engine generation: an engine that reaches `Ready` arms it again, and
/// a respawn that dies before `Ready` leaves it spent until `retry_at` (a minute), so a crash loop
/// surfaces its fault instead of spawning again on the next command, and a transient cause that
/// clears on its own heals without the person. Retry (`start_install` from the pane) is never gated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum FaultRecovery {
    /// No automatic respawn spent since an engine last reached `Ready`.
    #[default]
    Armed,
    /// One automatic respawn was spent and its engine has not reached `Ready`; the next one may
    /// run at `retry_at`.
    Spent { retry_at: rune::time::Instant },
}

impl FaultRecovery {
    /// Spends the guard for one respawn, or refuses while its engine is still unproven.
    pub(crate) fn admit(&mut self, now: rune::time::Instant) -> bool {
        match *self {
            Self::Armed => {}
            Self::Spent { retry_at } if now < retry_at => return false,
            Self::Spent { .. } => {}
        }
        *self = Self::Spent { retry_at: now + RECOVERY_COOLDOWN };
        true
    }

    /// The engine reached `Ready`: its next transient fault may respawn it at once.
    pub(crate) fn ready(&mut self) {
        *self = Self::Armed;
    }
}

/// Why the engine starts: a page waits for it (downloading it first if need be), or one is
/// likely soon (`prepare`: the installed engine or nothing).
#[derive(Clone, Copy, PartialEq)]
enum Start {
    ForPage,
    FreshForPage,
    Only,
}
