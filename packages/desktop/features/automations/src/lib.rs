//! Automations screen (packages/app/src/automations/, opencode#66393 + #66635 + #66899).
//!
//! Shows where automations run (folder, project) and which session they wake, with
//! run now/pause/resume/edit/delete controls, session links, and New automation draft creation.

#![forbid(unsafe_code)]

pub mod delete_dialog;
pub mod detail;
pub mod edit;
pub mod fold;
pub mod format;
pub mod host;
mod list;
pub mod parts;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub mod samples;
pub mod source;
pub mod view;

use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use opencode_kit::model::AutomationOutcome;
use opencode_kit::servers::ServerKey;
use rune::{Icon, TextEdit, Tx};

pub use host::{AutomationsHost, ListedServer, PollInputs, SharedCommand};
use source::{BgResult, MutatePhase, Operation, ServerState};

pub const DELETE_OVERLAY_ID: &str = "automations.delete";

/// clock icon from packages/ui/src/icons/catalog.ts (opencode#66393).
pub static CLOCK: Icon = Icon {
    name: "clock",
    view: 16.0,
    body: r#"<path d="M14.5 8C14.5 11.5899 11.5899 14.5 8 14.5C4.41015 14.5 1.5 11.5899 1.5 8C1.5 4.41015 4.41015 1.5 8 1.5C11.5899 1.5 14.5 4.41015 14.5 8Z" stroke="currentColor"/><path d="M8 4.5V8L10.5 9.75" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DeleteModal {
    #[default]
    Closed,
    Confirm {
        key: String,
        server: ServerKey,
        id: String,
        name: String,
    },
}

/// Maximum number of recent run ticks retained per automation and shown in the detail strip.
pub const DETAIL_STRIP_LEN: usize = 32;

/// One observed (or story-seeded) run in an automation's recent sequence strip.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RunTick {
    pub at_ms: i64,
    pub outcome: AutomationOutcome,
    pub quiet: bool,
    pub output: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SettledRun {
    pub last_run_at: Option<i64>,
    pub last_outcome: Option<AutomationOutcome>,
    pub run_count: u64,
    pub updated: i64,
}

pub struct State {
    pub servers: BTreeMap<ServerKey, ServerState>,
    pub fixture_mode: bool,
    pub query: TextEdit,
    pub selected: Option<String>,
    pub selected_run: Option<usize>,
    pub(crate) pending_reveal: Option<String>,
    pub recent_runs: HashMap<String, Vec<RunTick>>,
    /// Last observed non-running snapshot per automation, so in-flight shell launches (which bump
    /// `run_count` and `last_run_at` before the command exits) are recorded only once on exit.
    pub(crate) settled_runs: HashMap<String, SettledRun>,
    pub show_paused: bool,
    pub show_done: bool,
    /// The long prompts, code and outputs the reader opened in the inspector.
    pub folds: fold::Folds,
    pub mutate: MutatePhase,
    pub delete_modal: DeleteModal,
    edit: edit::Edit,
    #[cfg(not(target_arch = "wasm32"))]
    edit_fields: edit::Fields,
    /// Stored in a lazy [`opencode_kernel::StateSlots`] on `wasm32` so `State::default` and its
    /// drop glue carry zero static edges into `edit::Fields` or `rune_kit`'s date/time/number state.
    #[cfg(target_arch = "wasm32")]
    edit_fields: opencode_kernel::StateSlots,
    pub results: Arc<Mutex<Vec<BgResult>>>,
    /// Lock-free flag set after pushing into `results` so idle polls skip locking the mutex.
    pub has_results: Arc<AtomicBool>,
    /// Armed refresh timer for background/open polling (interior mutability avoids dirtying the
    /// tracked slot on idle polls).
    pub wake: std::cell::Cell<source::PollWake>,
    /// Last checked input version stamp gating open and background Automations polling.
    pub poll_stamp: std::cell::Cell<Option<source::PollStamp>>,
    /// Monotonic revision bumped whenever `servers` keys or any server's `rows` change so the
    /// projected entries cache stays warm across query, selection, fold, and poll-phase updates.
    rows_version: u64,
    /// Per-window cached projected entries and `multi_project` flag (interior mutability avoids
    /// dirtying the tracked slot when reading inside a view).
    entries_cache: std::cell::RefCell<Option<source::EntriesCache>>,
}

impl State {
    #[inline]
    fn note_rows_changed(&mut self) {
        self.rows_version = self.rows_version.wrapping_add(1);
    }

    #[inline]
    fn clear_entries_cache(&self) {
        if let Ok(mut cache) = self.entries_cache.try_borrow_mut() {
            *cache = None;
        }
    }
}

impl Default for State {
    fn default() -> Self {
        Self {
            servers: BTreeMap::new(),
            fixture_mode: false,
            query: TextEdit::default(),
            selected: None,
            selected_run: None,
            pending_reveal: None,
            recent_runs: HashMap::new(),
            settled_runs: HashMap::new(),
            show_paused: false,
            show_done: false,
            folds: fold::Folds::default(),
            mutate: MutatePhase::Idle,
            delete_modal: DeleteModal::Closed,
            edit: edit::Edit::Closed,
            #[cfg(not(target_arch = "wasm32"))]
            edit_fields: edit::Fields::default(),
            #[cfg(target_arch = "wasm32")]
            edit_fields: opencode_kernel::StateSlots::new(),
            results: Arc::new(Mutex::new(Vec::new())),
            has_results: Arc::new(AtomicBool::new(false)),
            wake: std::cell::Cell::new(source::PollWake::Idle),
            poll_stamp: std::cell::Cell::new(None),
            rows_version: 0,
            entries_cache: std::cell::RefCell::new(None),
        }
    }
}

/// Navigates to /automations or back to the prior tab / Home when already there
/// (shell/tabs/tabs.tsx:872-892).
pub fn toggle(s: &mut dyn AutomationsHost, tx: &mut Tx) {
    s.close_settings();
    if s.is_automations_route() {
        if let Some(uid) = s.take_home_return_tab()
            && s.is_tab_visible(&uid)
        {
            s.select_tab(&uid, tx);
            return;
        }
        s.go_home(tx);
        return;
    }
    if let Some(cur) = s.current_tab() {
        s.set_home_return_tab(Some(cur));
    }
    s.enter_automations_route();
    tx.instant();
}

/// Opens /automations directly (used by Home's utility nav, home/route.tsx:44).
pub fn open(s: &mut dyn AutomationsHost, tx: &mut Tx) {
    s.close_settings();
    if let Some(cur) = s.current_tab() {
        s.set_home_return_tab(Some(cur));
    }
    s.enter_automations_route();
    tx.instant();
}

pub(crate) fn reveal_group(st: &mut State, group: source::RowGroup) {
    match group {
        source::RowGroup::Paused => st.show_paused = true,
        source::RowGroup::Done => st.show_done = true,
        source::RowGroup::Failed | source::RowGroup::Running | source::RowGroup::Active => {}
    }
}

/// Selects automation `id` (the active server's first), clears any pinned run, and opens its
/// collapsed group when targeting a paused or completed row.
pub fn select_by_id(s: &mut dyn AutomationsHost, id: &str) {
    if id.is_empty() {
        return;
    }
    let active = s.active_server().clone();
    let state = s.automations_untracked();
    let find_group = |srv: &ServerState| {
        srv.rows
            .iter()
            .find(|r| r.id == id)
            .map(|r| source::RowGroup::of(r.status, r.last_outcome, r.running))
    };
    let (server, group) = if let Some(group) = state.servers.get(&active).and_then(find_group) {
        (active, Some(group))
    } else if let Some((k, group)) = state.servers.iter().find_map(|(k, srv)| find_group(srv).map(|g| (k, g))) {
        (k.clone(), Some(group))
    } else {
        (active, None)
    };
    let key = source::entry_key(&server, id);
    let st = s.automations_mut();
    st.selected = Some(key.clone());
    st.selected_run = None;
    if let Some(group) = group {
        reveal_group(st, group);
        st.pending_reveal = None;
    } else {
        st.pending_reveal = Some(key);
    }
}

/// Opens /automations on automation `id` (Session details' Automations list), the active
/// server's first; an empty `id` opens the page as it was.
pub fn open_by_id(s: &mut dyn AutomationsHost, id: &str, tx: &mut Tx) {
    select_by_id(s, id);
    open(s, tx);
}

/// Opens the session referenced by an automation (model.ts:openSession).
pub fn open_session(s: &mut dyn AutomationsHost, server: &ServerKey, session_id: &str, tx: &mut Tx) {
    if server != s.active_server() {
        s.switch_server(server);
    }
    s.open_session(session_id, tx);
}

const MAX_FIX_OUTPUT: usize = 2000;

/// Opens a new draft tab placed in the automation target's server & directory, pre-filled with
/// `/automation <placeholder>` and selecting the placeholder so typing replaces it immediately
/// (`packages/app/src/automations/model.ts:160-170`, `opencode#67373`).
pub fn open_new_automation(s: &mut dyn AutomationsHost, prompt: Option<&str>, tx: &mut Tx) {
    let all = source::entries(s);
    let filtered = source::filtered_entries(s, &all);
    let selected = source::selected_entry(s, &filtered);
    let Some((server, directory)) = source::draft_target(s, selected.map(Rc::as_ref)) else { return };
    if server != *s.active_server() {
        s.switch_server(&server);
    }
    s.start_draft_in(&directory, tx);
    let prefix = "/automation ";
    let placeholder = prompt.unwrap_or_else(|| opencode_i18n::t!("automations.placeholder"));
    let text = if placeholder.starts_with(prefix) { placeholder.to_owned() } else { format!("{prefix}{placeholder}") };
    let start = prefix.len().min(text.len());
    let end = text.len();
    let composer = s.composer_mut();
    composer.text = text;
    composer.anchor = start;
    composer.focus = end;
    composer.focused = true;
    tx.focus("prompt", false);
}

/// Opens a new draft tab in `entry`'s server & directory pre-filled with a prompt to fix the
/// failing automation (`packages/app/src/automations/model.ts:171-181`, `opencode#67373`).
pub fn fix_in_session(s: &mut dyn AutomationsHost, entry: &source::Entry, tx: &mut Tx) {
    let row = &entry.row;
    let output = row.last_output.as_deref().map(str::trim).filter(|o| !o.is_empty());
    let prompt = match output {
        Some(out) => {
            let count = out.chars().count();
            let tail: String = if count > MAX_FIX_OUTPUT {
                out.chars().skip(count - MAX_FIX_OUTPUT).collect()
            } else {
                out.to_owned()
            };
            opencode_i18n::t!("automations.fixPromptWithError", name = row.name, id = row.id, error = tail)
        }
        None => opencode_i18n::t!("automations.fixPrompt", name = row.name, id = row.id),
    };
    if entry.server != *s.active_server() {
        s.switch_server(&entry.server);
    }
    s.start_draft_in(&row.directory, tx);
    let composer = s.composer_mut();
    composer.text = prompt;
    composer.anchor = composer.text.len();
    composer.focus = composer.text.len();
    composer.focused = true;
    tx.focus("prompt", false);
}

pub fn edit_modal_open(s: &dyn AutomationsHost) -> bool {
    #[cfg(target_arch = "wasm32")]
    if edit::split_bridge::is_pending_open() && s.is_automations_open() {
        return true;
    }
    matches!(s.automations().edit, edit::Edit::Open(_))
}

pub fn delete_modal_open(s: &dyn AutomationsHost) -> bool {
    !matches!(s.automations().delete_modal, DeleteModal::Closed)
}

pub fn ask_delete(s: &mut dyn AutomationsHost, key: String, server: ServerKey, id: String, name: String) {
    s.automations_mut().delete_modal = DeleteModal::Confirm { key, server, id, name };
}

pub fn cancel_delete(s: &mut dyn AutomationsHost, tx: &mut Tx) -> bool {
    let open = !matches!(s.automations().delete_modal, DeleteModal::Closed);
    if open {
        s.automations_mut().delete_modal = DeleteModal::Closed;
        tx.instant();
    }
    open
}

pub fn confirm_delete(s: &mut dyn AutomationsHost, key: &str, server: &ServerKey, id: &str, tx: &mut Tx) {
    let entry = source::entries(s)
        .iter()
        .find(|e| e.key == key && e.server == *server && e.row.id == id)
        .map(Rc::clone);
    s.automations_mut().delete_modal = DeleteModal::Closed;
    if let Some(entry) = entry {
        source::mutate(s, &entry, Operation::Delete, tx);
    }
}
