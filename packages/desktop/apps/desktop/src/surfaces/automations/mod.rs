//! Automations screen (packages/app/src/automations/, opencode#66393 + #66635 + #66899).
//!
//! Shows where automations run (folder, project) and which session they wake, with
//! run now/pause/resume/edit/delete controls, session links, and New automation draft creation.

#![forbid(unsafe_code)]

mod delete_dialog;
mod detail;
mod edit;
mod find;
mod fit;
mod fold;
pub mod format;
mod list;
mod parts;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod samples;
pub mod source;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub(super) mod story;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod stress;
pub mod view;

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use opencode_kernel::{CommandEntry, Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_kit::servers::ServerKey;
use rune::{Icon, TextEdit, Tx};

use crate::{App, Route};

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

pub struct State {
    pub servers: BTreeMap<ServerKey, ServerState>,
    pub fixture_mode: bool,
    pub query: TextEdit,
    pub selected: Option<String>,
    pub show_done: bool,
    /// The long prompts, code and outputs the reader opened in the inspector.
    pub folds: fold::Folds,
    pub mutate: MutatePhase,
    pub delete_modal: DeleteModal,
    edit: edit::Edit,
    edit_fields: edit::Fields,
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
            show_done: true,
            folds: fold::Folds::default(),
            mutate: MutatePhase::Idle,
            delete_modal: DeleteModal::Closed,
            edit: edit::Edit::Closed,
            edit_fields: edit::Fields::default(),
            results: Arc::new(Mutex::new(Vec::new())),
            has_results: Arc::new(AtomicBool::new(false)),
            wake: std::cell::Cell::new(source::PollWake::Idle),
            poll_stamp: std::cell::Cell::new(None),
            rows_version: 0,
            entries_cache: std::cell::RefCell::new(None),
        }
    }
}

pub(crate) static AUTOMATIONS: Slot<State> = Slot::new();

/// Navigates to /automations or back to the prior tab / Home when already there
/// (shell/tabs/tabs.tsx:872-892).
pub fn toggle(s: &mut App, tx: &mut Tx) {
    s.close_settings();
    if *s.route == Route::Automations {
        if let Some(uid) = s.gestures.home_return_tab.take()
            && s.tabs.iter().any(|tab| tab.uid() == uid && s.tab_visible(tab))
        {
            s.select_tab(&uid, tx);
            return;
        }
        s.go_home(tx);
        return;
    }
    if let Some(cur) = s.current_tab() {
        *s.gestures.home_return_tab = Some(cur);
    }
    *s.route = Route::Automations;
    tx.instant();
}

/// Find's shortcut while the page is open: it goes to the page's search field.
pub fn find_shortcut(s: &mut App, ev: &rune::KeyEvent, tx: &mut Tx) -> bool {
    find::shortcut(s, ev, tx)
}

/// Opens /automations directly (used by Home's utility nav, home/route.tsx:44).
pub fn open(s: &mut App, tx: &mut Tx) {
    s.close_settings();
    if let Some(cur) = s.current_tab() {
        *s.gestures.home_return_tab = Some(cur);
    }
    *s.route = Route::Automations;
    tx.instant();
}

/// Opens /automations on automation `id` (Session details' Automations list), the active
/// server's first; an empty `id` opens the page as it was.
pub fn open_by_id(s: &mut App, id: &str, tx: &mut Tx) {
    if !id.is_empty() {
        let active = crate::servers::runtime::active(s).clone();
        let state = s.kernel.slots.get(&AUTOMATIONS);
        let has = |srv: &ServerState| srv.rows.iter().any(|r| r.id == id);
        let server = if state.servers.get(&active).is_some_and(has) {
            active
        } else {
            state.servers.iter().find(|(_, srv)| has(srv)).map_or(active, |(k, _)| k.clone())
        };
        s.kernel.slots.get_mut(&AUTOMATIONS).selected = Some(source::entry_key(&server, id));
        find::reveal(s, tx);
    }
    open(s, tx);
}

/// Opens the session referenced by an automation (model.ts:openSession).
pub fn open_session(s: &mut App, server: &ServerKey, session_id: &str, tx: &mut Tx) {
    if *server != *crate::servers::runtime::active(s) {
        crate::servers::runtime::switch(s, server);
    }
    s.open(session_id, tx);
}

const MAX_FIX_OUTPUT: usize = 2000;

/// Opens a new draft tab placed in the automation target's server & directory, pre-filled with
/// `/automation <placeholder>` and selecting the placeholder so typing replaces it immediately
/// (`packages/app/src/automations/model.ts:160-170`, `opencode#67373`).
pub fn open_new_automation(s: &mut App, prompt: Option<&str>, tx: &mut Tx) {
    let all = source::entries(s);
    let filtered = source::filtered_entries(s, &all);
    let selected = source::selected_entry(s, &filtered);
    let Some((server, directory)) = source::draft_target(s, selected.map(Rc::as_ref)) else { return };
    if server != *crate::servers::runtime::active(s) {
        crate::servers::runtime::switch(s, &server);
    }
    s.new_session_in(&directory, tx);
    crate::new_worktree::forget_new_worktree(s);
    let prefix = "/automation ";
    let placeholder = prompt.unwrap_or_else(|| opencode_i18n::t!("automations.placeholder"));
    let text = if placeholder.starts_with(prefix) { placeholder.to_owned() } else { format!("{prefix}{placeholder}") };
    let start = prefix.len().min(text.len());
    let end = text.len();
    s.composer.text = text;
    s.composer.anchor = start;
    s.composer.focus = end;
    s.composer.focused = true;
    tx.focus("prompt", false);
}

/// Opens a new draft tab in `entry`'s server & directory pre-filled with a prompt to fix the
/// failing automation (`packages/app/src/automations/model.ts:171-181`, `opencode#67373`).
pub fn fix_in_session(s: &mut App, entry: &source::Entry, tx: &mut Tx) {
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
    if entry.server != *crate::servers::runtime::active(s) {
        crate::servers::runtime::switch(s, &entry.server);
    }
    s.new_session_in(&row.directory, tx);
    crate::new_worktree::forget_new_worktree(s);
    s.composer.text = prompt;
    s.composer.anchor = s.composer.text.len();
    s.composer.focus = s.composer.text.len();
    s.composer.focused = true;
    tx.focus("prompt", false);
}

pub fn edit_modal_open(s: &App) -> bool {
    matches!(s.kernel.slots.get(&AUTOMATIONS).edit, edit::Edit::Open(_))
}

pub fn delete_modal_open(s: &App) -> bool {
    !matches!(s.kernel.slots.get(&AUTOMATIONS).delete_modal, DeleteModal::Closed)
}

pub fn ask_delete(s: &mut App, key: String, server: ServerKey, id: String, name: String) {
    s.kernel.slots.get_mut(&AUTOMATIONS).delete_modal = DeleteModal::Confirm { key, server, id, name };
}

pub fn cancel_delete(s: &mut App, tx: &mut Tx) -> bool {
    let open = !matches!(s.kernel.slots.get(&AUTOMATIONS).delete_modal, DeleteModal::Closed);
    if open {
        s.kernel.slots.get_mut(&AUTOMATIONS).delete_modal = DeleteModal::Closed;
        tx.instant();
    }
    open
}

pub fn confirm_delete(s: &mut App, key: &str, server: &ServerKey, id: &str, tx: &mut Tx) {
    let entry = source::entries(s)
        .iter()
        .find(|e| e.key == key && e.server == *server && e.row.id == id)
        .map(Rc::clone);
    s.kernel.slots.get_mut(&AUTOMATIONS).delete_modal = DeleteModal::Closed;
    if let Some(entry) = entry {
        source::mutate(s, &entry, Operation::Delete, tx);
    }
}

pub struct AutomationsFeature;

impl Feature<App> for AutomationsFeature {
    fn id(&self) -> &'static str {
        "feature.automations"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&AUTOMATIONS);
        builder.add_command(
            CommandEntry::<App>::from_key(
                "automations.open",
                opencode_i18n::key!("automations.title"),
                crate::commands::order::AUTOMATIONS,
                toggle,
            )
            .section("view"),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new(DELETE_OVERLAY_ID)
                .with_render(crate::overlays::layer::ACTION_DIALOG, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    delete_dialog::view(s, p, cx)
                })
                .with_dismiss(|s, tx| { cancel_delete(s, tx); }),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new(edit::OVERLAY_ID)
                .with_render(crate::overlays::layer::ACTION_DIALOG, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    edit::view(s, p, cx)
                })
                .with_dismiss(|s, tx| { edit::close(s, tx); }),
        );
        builder.schedule(crate::tick::stage::REACT_SHELL, "automations.poll", |s, now, tx| source::poll(s, now, tx));
    }
}
