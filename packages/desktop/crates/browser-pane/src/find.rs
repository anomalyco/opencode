//! Explicit per-tab in-page search state machine (`packages/gui-plugins/src/browser/find-machine.ts`).

mod cdp;
mod downloads;
mod open;
mod remote;

use std::hash::{Hash, Hasher};

use crate::installer::EngineStatus;
use crate::protocol::{ContextMenuCommand, HostMsg, PageContextMenu};

/// Explicit state of a tab's in-page find session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FindState {
    Closed { query: String },
    Editing { query: String },
    Searching { query: String },
    Found { query: String, active: u32, total: u32 },
}

impl Default for FindState {
    fn default() -> Self { Self::Closed { query: String::new() } }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FindEvent {
    Open,
    Close,
    Query(String),
    Issued,
    Result { active: u32, total: u32, final_update: bool },
    DocumentChanged,
}

impl FindState {
    pub fn query(&self) -> &str {
        match self {
            Self::Closed { query }
            | Self::Editing { query }
            | Self::Searching { query }
            | Self::Found { query, .. } => query,
        }
    }

    pub fn matches(&self) -> Option<(u32, u32)> {
        match self { Self::Found { active, total, .. } => Some((*active, *total)), _ => None }
    }

    pub fn step(&mut self, event: FindEvent) -> bool {
        let next = match (&*self, event) {
            (Self::Closed { query }, FindEvent::Open) => Self::Editing { query: query.clone() },
            (Self::Closed { .. }, _) => return false,
            (_, FindEvent::Close) => Self::Closed { query: self.query().to_owned() },
            (_, FindEvent::Query(query)) => Self::Editing { query },
            (_, FindEvent::Issued) => Self::Searching { query: self.query().to_owned() },
            (Self::Searching { query } | Self::Found { query, .. }, FindEvent::Result { active, total, final_update }) => {
                if !final_update { return false; }
                // Match official `find-bar.tsx`: when matches exist, highlight ordinal 1 instead of 0.
                let active = if total > 0 && active == 0 { 1 } else { active };
                Self::Found { query: query.clone(), active, total }
            }
            (_, FindEvent::DocumentChanged) => Self::Editing { query: self.query().to_owned() },
            _ => return false,
        };
        let changed = *self != next;
        *self = next;
        changed
    }

    pub fn hash_state(&self, h: &mut impl Hasher) {
        match self {
            Self::Closed { .. } => 0u8.hash(h),
            Self::Editing { query } => (1u8, query).hash(h),
            Self::Searching { query } => (2u8, query).hash(h),
            Self::Found { query, active, total } => (3u8, query, *active, *total).hash(h),
        }
    }
}

/// A privacy-safe structured diagnostic event emitted by the engine (`UP-110` `#65096`).
#[derive(Clone, Debug, PartialEq)]
pub struct PageDiagnostic {
    pub tab_id: u64,
    pub level: String,
    pub event: String,
    pub fields: serde_json::Value,
}

impl crate::BrowserHost {
    pub fn engine_find(&self) -> bool { self.caps.find() }
    pub fn engine_menu_extras(&self) -> bool { self.caps.menu_extras() }
    pub fn engine_partitions(&self) -> bool { self.caps.partitions() }
    pub fn engine_remote_proxy(&self) -> bool { self.caps.remote_proxy() }
    pub fn engine_agent_tools(&self) -> bool { self.caps.agent_tools() }
    pub fn engine_frame_authority(&self) -> bool { self.caps.frame_authority() }
    /// The engine stages agent files for confined `UploadFiles` and `DropFiles` (`Ready.agent_files`).
    pub fn engine_agent_files(&self) -> bool { self.caps.agent_files() }
    /// The engine isolates traces to the committed main-frame renderer OS PID and holds one engine-wide trace lock (`Ready.trace_isolation`).
    pub fn engine_trace_isolation(&self) -> bool { self.caps.trace_isolation() }

    fn send_request(&mut self, make: impl FnOnce(u64) -> HostMsg) -> u64 {
        let request_id = self.alloc_request_id();
        self.send(make(request_id));
        request_id
    }

    fn require_connected(&self) -> Result<(), String> {
        if self.is_connected() {
            Ok(())
        } else {
            Err(self.engine_unavailable_error().unwrap_or_else(|| "Browser engine is not connected.".to_owned()))
        }
    }

    /// Plain-language reason why no live engine can serve requests right now, if any.
    pub fn engine_unavailable_error(&self) -> Option<String> {
        const STABLE: bool = match option_env!("OPENCODE_RUNE_BUILD_CHANNEL") {
            Some(channel) => matches!(channel.as_bytes(), b"stable"),
            None => false,
        };
        const UNSUPPORTED_MSG: &str = if STABLE {
            "The browser isn't available on this platform yet in OpenCode"
        } else {
            "The browser isn't available on this platform yet in OpenCode (Rune)"
        };
        const NOT_INSTALLED_MSG: &str = if STABLE {
            "Browser engine isn't installed yet in OpenCode"
        } else {
            "Browser engine isn't installed yet in OpenCode (Rune)"
        };
        match self.status() {
            EngineStatus::Ready => None,
            EngineStatus::Unsupported => Some(UNSUPPORTED_MSG.to_owned()),
            EngineStatus::Failed(err) => Some(format!("Browser engine unavailable: {err}")),
            EngineStatus::NotInstalled
            | EngineStatus::Downloading { .. }
            | EngineStatus::Verifying
            | EngineStatus::Paused(_) => Some(NOT_INSTALLED_MSG.to_owned()),
            EngineStatus::Unchecked | EngineStatus::Installed | EngineStatus::Connecting => {
                Some("Browser engine is still starting; try again in a moment".to_owned())
            }
        }
    }

    /// True when at least one engine-closed tab notification is queued.
    pub fn has_closed_tabs(&self) -> bool { !self.closed_tabs.is_empty() }

    /// Drains `(tab_id, fatal_close)` for tabs closed by the engine (`EngineMsg::TabClosed`) so the
    /// desktop shell can prune `session_tabs`/strip and show a notice only on fatal proxy/context loss.
    pub fn drain_closed_tabs(&mut self) -> impl Iterator<Item = (u64, bool)> + '_ {
        self.closed_tabs.drain(..)
    }

    /// Hard reload bypassing cached files (`menu.hardReload` / `Ctrl+F5` / `Mod+Shift+R`).
    pub fn reload_ignore_cache(&mut self, tab_id: u64) {
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
            t.prompts.on_user_nav();
        }
        self.send(HostMsg::Reload { tab_id, ignore_cache: true });
    }

    /// Clears origin-scoped cache storage, service workers, and HTTP cache while keeping cookies
    /// (`site.clearCache`, "You stay signed in.").
    pub fn clear_site_cache(&mut self, tab_id: u64) -> Result<u64, String> {
        if !self.tabs.iter().any(|t| t.id == tab_id) {
            return Err(format!("No browser tab with tabID {tab_id}"));
        }
        if !self.engine_policy() {
            return Err("Clearing saved files requires an updated browser engine.".into());
        }
        Ok(self.send_request(|request_id| HostMsg::ClearSiteCache { tab_id, request_id }))
    }

    /// Starts or advances an in-page text search (`FindHandler`).
    /// `user_initiated` MUST be `true` ONLY when triggered directly by the user via the bundled
    /// built-in browser find bar (`Half::is_builtin("browser") && tool_sid.is_none()`).
    pub fn find(
        &mut self,
        tab_id: u64,
        query: &str,
        forward: bool,
        match_case: bool,
        find_next: bool,
        user_initiated: bool,
    ) {
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
            t.find.step(FindEvent::Open);
            if t.find.query() != query {
                t.find.step(FindEvent::Query(query.to_owned()));
            }
            if !query.is_empty() {
                t.find.step(FindEvent::Issued);
            }
        }
        self.send(HostMsg::Find {
            tab_id, query: query.to_owned(), forward, match_case, find_next, user_initiated,
        });
    }

    /// Ends in-page text search and clears match highlights.
    pub fn stop_find(&mut self, tab_id: u64, clear_selection: bool) {
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
            t.find.step(FindEvent::Close);
        }
        self.send(HostMsg::StopFind { tab_id, clear_selection });
    }

    pub fn has_context_menus(&self) -> bool { !self.context_menus.is_empty() }

    pub fn drain_context_menus(&mut self) -> impl Iterator<Item = (u64, PageContextMenu)> + '_ {
        self.context_menus.drain(..)
    }

    pub fn run_context_menu_action(&mut self, tab_id: u64, id: u64, action: Option<ContextMenuCommand>) {
        if matches!(
            action,
            Some(
                ContextMenuCommand::Back
                    | ContextMenuCommand::Forward
                    | ContextMenuCommand::Reload
                    | ContextMenuCommand::HardReload
            )
        ) && let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id)
        {
            t.prompts.on_user_nav();
        }
        self.send(HostMsg::ContextMenuAction { tab_id, id, action });
    }

    pub fn has_diagnostics(&self) -> bool { !self.diagnostics.is_empty() }

    pub fn drain_diagnostics(&mut self) -> impl Iterator<Item = PageDiagnostic> + '_ {
        self.diagnostics.drain(..)
    }
}
