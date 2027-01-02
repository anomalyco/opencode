//! Object-safe host boundary and pure-data DTOs for Automations.
//!
//! All state, polling, projection, and mutation helpers operate on `&dyn AutomationsHost` /
//! `&mut dyn AutomationsHost`. Thin generic `H: AutomationsHost + 'static` bounds appear only at
//! `rune::El`, `Cx<H>`, and `Tx` callback edges.

use opencode_kernel::{AppEnv, AppFeedback, AppOverlays};
use opencode_kit::client::Server;
use opencode_kit::model::{Project, SessionInfo};
use opencode_kit::servers::ServerKey;
use rune::{El, TextEdit, Tx, Waker};

use super::State;

/// A server known to the window's runtime, narrowed to the fields Automations tracks.
#[derive(Clone, Debug)]
pub struct ListedServer {
    pub key: ServerKey,
    pub server: Server,
    pub signed_out: bool,
}

/// Host-owned input version stamps gating open and background Automations polling.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PollInputs {
    pub runtime: u64,
    pub sidecar: u64,
    pub route: u64,
    pub settings_screen: u64,
    pub tabs: u64,
    pub home_return: u64,
    pub projects: (u64, u64),
    pub sessions: (u64, u64),
    pub checkout: u64,
    pub default_dir: u64,
    pub commands: u64,
    pub slot: u64,
}

/// Cached `/automation` slash-command status mirrored from the host's shared command prefetch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SharedCommand {
    Pending,
    Offered,
    Absent,
}

/// Object-safe host boundary for the Automations surface, edit and delete dialogs, and
/// multi-server polling and mutation source.
pub trait AutomationsHost: AppEnv + AppFeedback + AppOverlays {
    // --- Feature state slot ---

    fn automations(&self) -> &State;
    fn automations_untracked(&self) -> &State;
    fn try_automations_untracked(&self) -> Option<&State> {
        Some(self.automations_untracked())
    }
    fn automations_mut(&mut self) -> &mut State;
    fn touch_automations(&self);
    fn automations_cell_id(&self) -> u64;

    // --- Route & navigation ---

    fn close_settings(&mut self);
    fn is_automations_route(&self) -> bool;
    fn is_automations_open(&self) -> bool;
    fn enter_automations_route(&mut self);
    fn current_tab(&self) -> Option<String>;
    fn take_home_return_tab(&mut self) -> Option<String>;
    fn set_home_return_tab(&mut self, uid: Option<String>);
    fn is_tab_visible(&self, uid: &str) -> bool;
    fn select_tab(&mut self, uid: &str, tx: &mut Tx);
    fn go_home(&mut self, tx: &mut Tx);
    fn open_session(&mut self, session_id: &str, tx: &mut Tx);
    /// Opens a fresh non-worktree draft session in `directory`.
    fn start_draft_in(&mut self, directory: &str, tx: &mut Tx);
    fn composer_mut(&mut self) -> &mut TextEdit;

    // --- Servers & wake ---

    fn active_server(&self) -> &ServerKey;
    fn switch_server(&mut self, key: &ServerKey);
    fn same_peer_key(&self, a: &ServerKey, b: &ServerKey) -> bool {
        a == b
    }
    fn listed_servers(&self) -> Vec<ListedServer>;
    fn server_label(&self, server: &ServerKey) -> String {
        opencode_kit::servers::redact_url_userinfo(server.as_str()).into_owned()
    }
    fn poll_waker(&self) -> Option<Waker> {
        self.waker()
    }

    // --- Projects, sessions, tabs & draft targeting ---

    fn projects(&self) -> &[Project];
    fn projects_stamp(&self) -> (u64, u64);
    fn sessions_untracked(&self) -> &[SessionInfo];
    fn sessions_structural_version(&self) -> (u64, u64);
    fn session(&self, id: &str) -> Option<&SessionInfo>;
    fn session_untracked(&self, id: &str) -> Option<&SessionInfo>;
    /// Subscribes to the host's tab list and returns its `(cell_id, version)` stamp.
    fn tabs_stamp(&self) -> (u64, u64);
    fn session_tab_title(&self, server: &ServerKey, id: &str) -> Option<&str>;
    /// Non-draft open tabs with non-empty titles as `(server_key, session_id, title)`.
    fn session_tab_titles(&self) -> Vec<(&str, &str, &str)>;
    fn first_tab_dir(&self, server: &ServerKey) -> Option<&str>;
    fn return_tab_dir(&self, server: &ServerKey) -> Option<String>;
    fn last_used_project_dir(&self) -> Option<&str>;
    fn server_directory(&self) -> Option<&str>;
    fn default_dir(&self) -> &str;

    // --- Polling & shared slash-command prefetch ---

    fn poll_inputs(&self, open: bool) -> PollInputs;
    fn active_route_dir(&self, active_server: &ServerKey) -> Option<String>;
    fn slash_prefetch_ready(&self) -> bool;
    fn shared_automation_command(
        &self,
        server: &ServerKey,
        directory: &str,
        prefetch_ready: bool,
    ) -> Option<SharedCommand>;

    // --- Presentation helpers ---

    fn collapsed_sidebar_slot(&self) -> El;
    /// Whether Automations' top header row acts as a window drag surface (only when the host
    /// renders no main top titlebar row, such as macOS/Linux vertical tabs).
    fn header_window_drag(&self) -> bool {
        false
    }
    fn tilde(&self, server: &ServerKey, directory: &str) -> String;
    fn copied(&self, key: &str) -> bool;
    fn mark_copied(&mut self, key: String, tx: &mut Tx);
}
