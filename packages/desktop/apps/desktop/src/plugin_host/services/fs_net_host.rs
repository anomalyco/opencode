//! Non-generic, object-safe host boundary and process-wide hooks for the plugin filesystem and
//! network services (`workspace`, `workspace/remote_fs`, `workspace_fs`, and
//! `net/{mod,http,response}`).
//!
//! All workspace root resolution, persistence/live checks, server lookup, goal-resume pick commit
//! tracking, and off-thread job scheduling operate behind `&dyn PluginFsNetHost` /
//! `&mut dyn PluginFsNetHost` plus lazy [`PluginFsNetEnv`] callbacks so the service modules stay
//! free of desktop-only `App`, `cx`, `Half`, `Vmx`, and `crate::` references.

#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::rc::Rc;

use opencode_kit::async_task::BoxFuture;
use opencode_kit::client::Server;
use opencode_kit::model::ModelRef;
use opencode_plugin_runtime::capabilities::{self, CapabilitySet};
use opencode_plugin_runtime::js::{Completer, JsError, JsResult};
use opencode_plugin_runtime::sources::Tier;
use opencode_plugin_spec as spec;
use rune::{FileDialogOptions, Waker};

/// Deferred UI-thread mutation scheduled onto the owning [`PluginFsNetHost`].
pub(super) type FsNetHostAction = Box<dyn FnOnce(&mut dyn PluginFsNetHost) + Send>;

/// Async work factory dispatched against the window's active live [`Server`].
pub(super) type ServerJob = Box<dyn FnOnce(Server) -> BoxFuture<'static, ()> + Send>;

/// One-shot callback invoked off-thread when a goal-resume agent/model switch fails, scheduling
/// cancellation of the tracked pick commit back on the UI thread.
pub(super) type SwitchFailHook = Box<dyn FnOnce() + Send>;

/// Live capability check for a long-lived JS method closure, reading the plugin half's current
/// capability set on each invocation rather than at service registration time.
pub(super) type RequireCap = Box<dyn Fn(spec::Capability, &str) -> JsResult<()>>;

/// Opaque one-shot sink recording a settled `opencode.goal/get` probe into the host's dormant
/// settlement queue without exposing desktop-only `event_wakes` types.
pub(super) struct GoalSettlementSink(Box<dyn FnOnce(String, String, u64, bool) + Send>);

impl GoalSettlementSink {
    pub(super) fn new(f: impl FnOnce(String, String, u64, bool) + Send + 'static) -> Self {
        Self(Box::new(f))
    }

    pub(super) fn push(self, server_id: String, session_id: String, epoch: u64, is_empty: bool) {
        (self.0)(server_id, session_id, epoch, is_empty);
    }
}

/// Borrowed snapshot of a calling plugin half's identity and live capability set for a single JS
/// service invocation.
#[derive(Clone, Copy)]
pub(super) struct Caller<'a> {
    pub(super) id: &'a Rc<str>,
    pub(super) tier: Tier,
    pub(super) capabilities: CapabilitySet,
    /// Originating server key for remote package plugins (None for local or built-in plugins).
    pub(super) server: Option<&'a str>,
}

impl Caller<'_> {
    /// Whether this half is permitted to use `cap` (fail-closed default-deny on `User`/`Package`).
    #[inline]
    pub(super) fn allows(self, cap: spec::Capability) -> bool {
        capabilities::allows(self.tier, self.capabilities, cap)
    }

    /// Fails closed with a descriptive JS runtime error unless this half is allowed `cap`.
    pub(super) fn require(self, cap: spec::Capability, api: &str) -> JsResult<()> {
        if self.allows(cap) {
            Ok(())
        } else {
            Err(JsError::runtime(capabilities::denied_error(
                self.id, api, cap,
            )))
        }
    }
}

/// Window-thread dialog request queued by workspace filesystem services on the active plugin host.
pub(super) enum FsNetRequest {
    PickFile {
        options: FileDialogOptions,
        multiple: bool,
        done: Completer,
    },
    PickDirectory {
        options: FileDialogOptions,
        done: Completer,
    },
    SaveFileAs {
        options: FileDialogOptions,
        bytes: Vec<u8>,
        done: Completer,
    },
}

/// Process-wide callbacks used outside a per-window [`PluginFsNetHost`].
///
/// Supplied lazily by `super::fs_net_adapter::fs_net_env()` in PR 1/2 so `workspace.rs`,
/// `workspace/remote_fs.rs`, `workspace_fs.rs`, and `net/{mod,http,response}.rs` stay free of
/// `crate::` references without altering outer callers.
#[derive(Clone, Copy)]
pub(super) struct PluginFsNetEnv {
    pub(super) ask: fn(&Rc<str>, FsNetRequest),
    pub(super) downloads_dir: fn() -> Option<PathBuf>,
    pub(super) relative_path: fn(&str, &str) -> Option<String>,
    pub(super) own_server: fn() -> Option<Server>,
    pub(super) resolve_own_server: fn(Option<Server>) -> Result<Server, String>,
}

/// Non-generic, object-safe per-window host boundary for plugin `Workspace`, `Http`, and `Server`
/// request services.
pub(super) trait PluginFsNetHost {
    // --- Workspace roots & persistence ---

    fn composer_directory(&self) -> String;
    fn can_reveal_outside(&self) -> bool;
    fn pinned_local_root(&self, dir: &str) -> Option<String>;
    fn persists(&self) -> bool;
    fn open_in_apps(&self) -> Vec<(&'static str, &'static str)>;
    fn plugin_waker(&self) -> Option<Waker>;

    // --- Live servers & session routing ---

    fn live(&self) -> bool;
    fn live_server_cloned(&self) -> Option<Server>;
    fn live_server_for_target(&self, target: &str) -> Option<Server>;
    fn active_is_own_server(&self) -> bool;
    fn active_server_id(&self) -> String;
    fn active_session_id(&self) -> Option<&str>;

    // --- Async jobs & deferred UI-thread execution ---

    fn spawn_server_job(&self, work: ServerJob);
    fn defer(&self, action: FsNetHostAction);

    // --- Goal-resume pick tracking & dormant settlement ---

    fn picked_choice(&self) -> (Option<String>, Option<ModelRef>);
    fn commit_goal_resume_pick(
        &mut self,
        sid: &str,
        agent: Option<&str>,
        model: Option<&ModelRef>,
    ) -> Option<SwitchFailHook>;
    fn goal_epoch(&self) -> u64;
    fn goal_settlement_sink(&self) -> GoalSettlementSink;
}

const _: Option<&dyn PluginFsNetHost> = None;
