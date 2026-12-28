//! The `/` command popover over the composer, as in Desktop (`suggestions/machine.ts`,
//! `composer/model.ts`'s `slashCommands`): the server's commands for the composer's directory,
//! then the app's own (those with a `/name`), filtered by the draft's first word.
//! Picking an app command runs it at once; a server command fills in `/name `.

mod view;
mod wire;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use opencode_kit::async_task::AsyncLatest;
use opencode_kit::client::Server;
use opencode_kit::integration::location_query;
use opencode_kit::servers::ServerKey;
use rune::machine::{Attempt, Seq};
use rune::{Chord, Mark, MarkRange, TextEdit, Tx, Waker};

use crate::suggestions::Suggest;

pub use view::commands_view;
pub use wire::commands;
use wire::{SlotKey, SlotKeyRef};

/// Hard LRU cap on cached `(ServerKey, directory)` `/api/command` slots (preserving active location).
const MAX_SLASH_LOCATIONS: usize = 32;

#[derive(Clone, Debug, PartialEq)]
pub struct Command {
    pub name: String,
    pub description: String,
}

/// The app's `/` commands in the order Desktop registers them: the session's
/// (`use-session-commands.tsx:445-500`), Open file (`:515-522`), the terminal plugin after it
/// (`gui-plugins/src/terminal/renderer.tsx:90`), MCPs (`:655-664`), then the composer's
/// (`composer/commands.tsx:109-162`) and BTW (`gui-plugins/src/btw/renderer.tsx:47`).
const ORDER: [&str; 18] = ["new", "undo", "redo", "compact", "fork", "export", "cd", "open", "terminal", "mcp", "model", "fast", "speed", "connect", "reload", "agent", "btw", "feedback"];

/// One app or plugin `/` command offered alongside the server's commands.
#[derive(Clone, Debug, PartialEq)]
pub struct BuiltinSlashCommand {
    pub id: &'static str,
    pub name: String,
    pub aliases: Vec<String>,
    pub title: String,
    pub description: String,
    /// The strokes of its shortcut here: one for a plain shortcut, more for a chord, none unbound.
    pub keys: Vec<Chord>,
    /// An app or plugin command whose `/name` takes words (`slash.arguments`): picking it types
    /// `/name ` instead of running immediately.
    pub args: bool,
    /// What its argument completes as in the composer (Desktop's `slashComplete`).
    pub complete: Option<opencode_kernel::SlashComplete>,
}

/// One row of the popover: a server command, or an app command (`builtin`, its id).
#[derive(Clone, Debug)]
pub struct Item {
    /// The row's id: the server command's name, or `builtin.<id>`.
    pub id: String,
    pub name: String,
    /// Other names that run the same app command, such as `side` for `/btw`.
    pub aliases: Vec<String>,
    /// What the query matches besides the name: an app command's title.
    pub title: String,
    pub description: String,
    /// Its shortcut's strokes here, the user's own or its default: an app command's, or a plugin's.
    pub keys: Vec<Chord>,
    pub builtin: Option<&'static str>,
    /// An app command whose `/name` takes words (`slash.arguments`): picking it types `/name `.
    pub args: bool,
    /// Precomputed `command-<id>`, `/<name>`, and localized keycaps (populated by `ensure_projection`).
    row_key: String,
    label: String,
    keycaps: Vec<String>,
}

impl PartialEq for Item {
    fn eq(&self, other: &Self) -> bool {
        (&self.id, &self.name, &self.aliases, &self.title, &self.description, &self.keys, self.builtin, self.args)
            == (&other.id, &other.name, &other.aliases, &other.title, &other.description, &other.keys, other.builtin, other.args)
    }
}

/// Per-`(ServerKey, directory)` fetch state for `GET /api/command?location[directory]=…`
/// (`packages/client/src/solid/data.ts:1522-1540, 2541-2544`).
#[derive(Clone, Debug, Default, PartialEq)]
enum SlotState {
    /// Not yet loaded for this `(server, directory)`.
    #[default]
    Idle,
    /// Invalidated by `command.updated` or `Incoming::Reconnected` while keeping previously loaded
    /// commands until the refetch lands.
    Stale { commands: Vec<Command> },
    /// A `GET /api/command` is in flight; keeps previously loaded commands while reloading.
    Loading { attempt: Attempt, commands: Vec<Command> },
    /// Freshly loaded for this `(server, directory)`.
    Loaded { commands: Vec<Command> },
    /// The last fetch failed; keeps previously loaded commands without caching an empty list and
    /// retries when `/` reopens or the slot is invalidated.
    Failed { commands: Vec<Command> },
}

impl SlotState {
    fn commands(&self) -> &[Command] {
        match self {
            Self::Idle => &[],
            Self::Stale { commands } | Self::Loading { commands, .. } | Self::Loaded { commands } | Self::Failed { commands } => commands,
        }
    }

    fn commands_cap(&self) -> usize {
        match self {
            Self::Idle => 0,
            Self::Stale { commands } | Self::Loading { commands, .. } | Self::Loaded { commands } | Self::Failed { commands } => commands.capacity(),
        }
    }

    fn take_commands(self) -> Vec<Command> {
        match self {
            Self::Idle => Vec::new(),
            Self::Stale { commands } | Self::Loading { commands, .. } | Self::Loaded { commands } | Self::Failed { commands } => commands,
        }
    }
}

enum SlotEvent {
    Ensure { retry_failed: bool },
    Answered { attempt: Attempt, result: Option<Vec<Command>> },
    Invalidated,
    Superseded,
}

fn step_slot(seq: &mut Seq, state: &mut SlotState, event: SlotEvent) -> Option<Attempt> {
    match event {
        SlotEvent::Ensure { retry_failed } => {
            let ask = match state {
                SlotState::Idle | SlotState::Stale { .. } => true,
                SlotState::Failed { .. } => retry_failed,
                SlotState::Loading { .. } | SlotState::Loaded { .. } => false,
            };
            if !ask {
                return None;
            }
            let commands = std::mem::take(state).take_commands();
            let attempt = seq.next();
            *state = SlotState::Loading { attempt, commands };
            Some(attempt)
        }
        SlotEvent::Answered { attempt, result } => {
            if !matches!(state, SlotState::Loading { attempt: a, .. } if *a == attempt) {
                return None;
            }
            let prev = std::mem::take(state).take_commands();
            *state = match result {
                Some(commands) => SlotState::Loaded { commands },
                None => SlotState::Failed { commands: prev },
            };
            None
        }
        SlotEvent::Invalidated => {
            let prev = std::mem::take(state).take_commands();
            let _ = seq.next();
            *state = if prev.is_empty() { SlotState::Idle } else { SlotState::Stale { commands: prev } };
            None
        }
        SlotEvent::Superseded => {
            if matches!(state, SlotState::Loading { .. }) {
                let prev = std::mem::take(state).take_commands();
                *state = if prev.is_empty() { SlotState::Idle } else { SlotState::Stale { commands: prev } };
            }
            None
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PopoverState {
    #[default]
    Closed,
    Open,
}

impl PopoverState {
    fn observe(&mut self, open: bool) -> bool {
        let just_opened = *self == Self::Closed && open;
        *self = if open { Self::Open } else { Self::Closed };
        just_opened
    }
}

/// Explicit state machine tracking whether `Slash::fetch` may still be running or holding an
/// untaken answer so idle ticks skip `Latest::take()` without losing completions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum FetchGate {
    #[default]
    Idle,
    InFlight,
}

enum FetchGateEvent {
    Armed,
    Settled,
    Reset,
}

fn step_fetch_gate(state: &mut FetchGate, event: FetchGateEvent) {
    *state = match event {
        FetchGateEvent::Armed => FetchGate::InFlight,
        FetchGateEvent::Settled | FetchGateEvent::Reset => FetchGate::Idle,
    };
}

#[derive(Default)]
struct SlotEntry { state: SlotState, last_used: Cell<u64> }

fn next_tick(clock: &Cell<u64>) -> u64 { let n = clock.get().wrapping_add(1); clock.set(n); n }
fn touch_slot(clock: &Cell<u64>, entry: &SlotEntry) { entry.last_used.set(next_tick(clock)); }

#[cfg(target_arch = "wasm32")]
thread_local! { static UNICODE_REQUESTER: Cell<Option<fn()>> = const { Cell::new(None) }; }

/// Registers the host callback invoked when a non-empty `/` query needs deferred Unicode folding.
#[cfg(target_arch = "wasm32")]
pub fn register_unicode_requester(request: fn()) { UNICODE_REQUESTER.with(|c| c.set(Some(request))); }

struct Projection {
    stamp: u64,
    locale: &'static str,
    overrides: u64,
    #[cfg(target_arch = "wasm32")] unicode_ready: bool,
    #[cfg(target_arch = "wasm32")] non_ascii: bool,
    list: Rc<[Item]>,
    arena: opencode_search::SearchArena,
    owners: Vec<usize>,
    last_query: Option<(String, Rc<[usize]>)>,
}

#[derive(Default)]
pub struct Slash {
    /// Offline/fixture commands used when no live server is connected.
    fixture: Vec<Command>,
    /// Bounded server- and directory-scoped `/api/command` LRU cache.
    slots: HashMap<SlotKey, SlotEntry>,
    clock: Cell<u64>,
    seq: Seq,
    popover: PopoverState,
    fetch: AsyncLatest<(ServerKey, String, Attempt, Option<Vec<Command>>)>,
    fetch_gate: Cell<FetchGate>,
    projection: RefCell<Option<Projection>>,
}

/// The server command list for a consumer sharing the composer's prefetch.
pub enum CommandRead<'a> {
    Pending,
    Loaded(&'a [Command]),
    Failed,
}

impl Slash {
    pub fn command_read(&self, server: &ServerKey, dir: &str) -> CommandRead<'_> {
        match self.slots.get(&(server, dir) as &dyn SlotKeyRef).map(|entry| &entry.state) {
            Some(SlotState::Loaded { commands }) => CommandRead::Loaded(commands),
            Some(SlotState::Failed { .. }) => CommandRead::Failed,
            _ => CommandRead::Pending,
        }
    }

    fn step_gate(&self, event: FetchGateEvent) {
        let mut gate = self.fetch_gate.get();
        step_fetch_gate(&mut gate, event);
        self.fetch_gate.set(gate);
    }

    pub fn set_waker(&mut self, waker: Waker) {
        self.fetch = AsyncLatest::new(waker);
        self.step_gate(FetchGateEvent::Reset);
    }

    /// True while a `/api/command` fetch is in flight or waiting to be taken.
    pub fn has_pending_fetch(&self) -> bool { self.fetch_gate.get() == FetchGate::InFlight }

    /// Loads offline/fixture commands (used when no live server is connected).
    pub fn load_fixture(&mut self, commands: Vec<Command>) {
        self.fixture = commands;
        *self.projection.get_mut() = None;
    }

    /// Marks `server`'s cached `/api/command` slot(s) stale when `command.updated` or
    /// `Incoming::Reconnected` arrives (`packages/client/src/solid/data.ts:1522-1540, 2541-2544`).
    pub fn invalidate(&mut self, server: &ServerKey, dir: Option<&str>) {
        match dir.filter(|d| !d.is_empty()) {
            Some(d) => {
                if let Some(entry) = self.slots.get_mut(&(server, d) as &dyn SlotKeyRef) {
                    step_slot(&mut self.seq, &mut entry.state, SlotEvent::Invalidated);
                }
            }
            None => {
                for (k, entry) in &mut self.slots {
                    if k.0 == *server { step_slot(&mut self.seq, &mut entry.state, SlotEvent::Invalidated); }
                }
            }
        }
    }

    pub fn has_server(&self, server: &ServerKey) -> bool { self.slots.keys().any(|k| k.0 == *server) }

    /// Drops all cached `/api/command` slots for `server` when its connection is removed or replaced.
    pub fn forget_server(&mut self, server: &ServerKey) {
        self.slots.retain(|k, _| k.0 != *server);
        let _ = self.shrink_slots();
        *self.projection.get_mut() = None;
    }

    fn evict_lru(&mut self, keep: &SlotKey) {
        while self.slots.len() > MAX_SLASH_LOCATIONS {
            let Some(victim) = self.slots.iter()
                .filter(|(k, e)| *k != keep && !matches!(e.state, SlotState::Loading { .. }))
                .min_by_key(|(_, e)| e.last_used.get())
                .map(|(k, _)| k.clone())
            else { break };
            self.slots.remove(&victim);
            *self.projection.get_mut() = None;
        }
    }

    fn shrink_slots(&mut self) -> bool {
        if self.slots.is_empty() {
            if self.slots.capacity() > 0 { self.slots.shrink_to_fit(); return true; }
            return false;
        }
        if self.slots.capacity() > self.slots.len().max(8).saturating_mul(2) {
            let len = self.slots.len();
            self.slots.shrink_to(len);
            return true;
        }
        false
    }

    /// Untracked pre-check whether maintenance pruning would drop dead server/directory slots or slack.
    pub fn has_prunable(&self, keep_server: &dyn Fn(&ServerKey) -> bool, keep_dir: &dyn Fn(&ServerKey, &str) -> bool) -> bool {
        let slack = (self.slots.is_empty() && self.slots.capacity() > 0)
            || self.slots.capacity() > self.slots.len().max(8).saturating_mul(2);
        slack || self.slots.iter().any(|(k, e)| !keep_server(&k.0) || (!matches!(e.state, SlotState::Loading { .. }) && !keep_dir(&k.0, &k.1)))
    }

    /// Drops cached command lists for removed servers and inactive directories while keeping active/loading slots.
    pub fn prune_maintenance(&mut self, keep_server: &dyn Fn(&ServerKey) -> bool, keep_dir: &dyn Fn(&ServerKey, &str) -> bool) -> bool {
        let before = self.slots.len();
        self.slots.retain(|k, e| keep_server(&k.0) && (matches!(e.state, SlotState::Loading { .. }) || keep_dir(&k.0, &k.1)));
        let removed = self.slots.len() != before;
        let shrunk = self.shrink_slots();
        if removed { *self.projection.get_mut() = None; }
        removed || shrunk
    }

    /// Approximate heap bytes retained by fixture commands, `/api/command` slots, and fuzzy projection.
    pub fn estimated_bytes(&self) -> usize {
        let mut total = wire::commands_bytes(&self.fixture, self.fixture.capacity())
            .saturating_add(self.slots.capacity().saturating_mul(size_of::<SlotKey>() + size_of::<SlotEntry>() + 1));
        for (k, e) in &self.slots {
            total = total.saturating_add(k.1.capacity()).saturating_add(wire::commands_bytes(e.state.commands(), e.state.commands_cap()));
        }
        if let Ok(guard) = self.projection.try_borrow()
            && let Some(proj) = guard.as_ref()
        {
            total = total.saturating_add(wire::projection_bytes(&proj.list, &proj.arena, &proj.owners));
            for item in &*proj.list {
                let caps_bytes = item.keycaps.iter().fold(item.keycaps.capacity().saturating_mul(size_of::<String>()), |acc, cap| acc.saturating_add(cap.capacity()));
                total = total.saturating_add(item.row_key.capacity()).saturating_add(item.label.capacity()).saturating_add(caps_bytes);
            }
            if let Some((query, ids)) = &proj.last_query {
                total = total.saturating_add(query.capacity()).saturating_add(ids.len().saturating_mul(size_of::<usize>()));
            }
        }
        total
    }

    fn active_commands(&self, live: bool, server: &ServerKey, dir: &str) -> &[Command] {
        if !live { return &self.fixture; }
        let Some(entry) = self.slots.get(&(server, dir) as &dyn SlotKeyRef) else { return &[] };
        touch_slot(&self.clock, entry);
        entry.state.commands()
    }
}

/// Object-safe host boundary for `/` slash commands: catalog lookup, fuzzy ranking, server command
/// fetching, execution, and popover rendering.
pub trait SlashHost {
    /// Read-only access to the slash command cache/fetcher (must not dirty `Tracked` cells).
    fn slash(&self) -> &Slash;
    /// Mutable access to the slash command cache/fetcher.
    fn slash_mut(&mut self) -> &mut Slash;

    /// Read-only access to the composer suggestion state (used to read the active `/` query and
    /// highlight).
    fn slash_suggest(&self) -> &Suggest;

    /// Active composer editor (write), cleared or filled with `/name ` when a command is picked.
    fn slash_composer_mut(&mut self) -> &mut TextEdit;

    /// Active server key that cached slash commands belong to.
    fn slash_server_key(&self) -> ServerKey {
        ServerKey::sidecar()
    }
    /// Directory of the active session or draft for `/api/command` queries.
    fn slash_directory(&self) -> String;
    /// Whether the host is backed by a live server (rather than an offline fixture).
    fn slash_is_live(&self) -> bool {
        self.slash_live_server().is_some()
    }
    /// Whether the active view has a live composer ready to prefetch `/api/command` for its folder.
    fn slash_prefetch_ready(&self) -> bool {
        false
    }
    /// Live OpenCode server connection, when connected.
    fn slash_live_server(&self) -> Option<Server> {
        None
    }

    /// Monotonic version stamp covering built-in/plugin slash commands, keybinds, locale, and
    /// active composer session/directory context. Returning `0` disables stamp-gated reuse.
    fn builtin_slash_stamp(&self) -> u64 {
        0
    }
    /// Built-in app and plugin `/` commands currently offered by the host.
    fn builtin_slash_commands(&self) -> Vec<BuiltinSlashCommand> {
        Vec::new()
    }
    /// Executes a no-argument built-in or plugin command by `id`.
    fn run_builtin_command(&mut self, id: &str, tx: &mut Tx) {
        let _ = (id, tx);
    }
    /// Executes an argument-taking command by `id` with trimmed `args`.
    fn run_slash_command(&mut self, id: &str, args: &str, tx: &mut Tx) {
        let _ = (id, args, tx);
    }
    /// Refreshes suggestion list highlights after server slash commands land.
    fn refresh_slash_suggestions(&mut self, tx: &mut Tx) {
        let _ = tx;
    }
}


/// `parseSlashCommand`: the name after a leading `/` and the trimmed rest.
pub fn parse_slash(text: &str) -> Option<(&str, &str)> {
    let rest = text.strip_prefix('/')?;
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    Some((&rest[..end], rest[end..].trim()))
}

/// The query the open commands list filters by: the word after a draft's `/`, or what the
/// commands menu's search field holds.
pub fn slash_query(host: &dyn SlashHost) -> Option<String> {
    host.slash_suggest().state.commands().map(|l| l.query.clone())
}

/// Every `/` command, as Desktop lists them (`composer/model.ts:261-291`): the server's, then
/// the app's in Desktop's order ([`ORDER`]), each with its description only (none for
/// `/new` and `/terminal`) and its keys.
pub fn slash_list(host: &dyn SlashHost) -> Vec<Item> {
    let server_key = host.slash_server_key();
    let dir = host.slash_directory();
    let server = host.slash().active_commands(host.slash_is_live(), &server_key, &dir).iter().map(|c| Item {
        id: c.name.clone(),
        name: c.name.clone(),
        aliases: Vec::new(),
        title: c.name.clone(),
        description: rune::text::collapse_whitespace(&c.description).into_owned(),
        keys: Vec::new(),
        builtin: None,
        args: false,
        row_key: String::new(),
        label: String::new(),
        keycaps: Vec::new(),
    });
    let mut own: Vec<Item> = host
        .builtin_slash_commands()
        .into_iter()
        .map(|c| Item {
            id: format!("builtin.{}", c.id),
            name: c.name,
            aliases: c.aliases,
            title: c.title,
            description: rune::text::collapse_whitespace_owned(c.description),
            keys: c.keys,
            builtin: Some(c.id),
            args: c.args,
            row_key: String::new(),
            label: String::new(),
            keycaps: Vec::new(),
        })
        .collect();
    own.sort_by_key(|c| ORDER.iter().position(|n| *n == c.name).unwrap_or(ORDER.len()));
    server.chain(own).collect()
}

fn ensure_projection(host: &dyn SlashHost) {
    let stamp = host.builtin_slash_stamp();
    let locale = opencode_i18n::locale().id();
    let overrides = opencode_ui::keymap::overrides::version();
    #[cfg(target_arch = "wasm32")]
    let unicode_ready = opencode_search::has_unicode_ops();
    if stamp != 0 && host.slash().projection.borrow().as_ref().is_some_and(|p| {
        #[cfg(target_arch = "wasm32")]
        if p.unicode_ready != unicode_ready { return false; }
        p.stamp == stamp && p.locale == locale && p.overrides == overrides
    }) {
        return;
    }
    let mut list = slash_list(host);
    let mut cache = host.slash().projection.borrow_mut();
    if stamp == 0 && cache.as_ref().is_some_and(|p| {
        #[cfg(target_arch = "wasm32")]
        if p.unicode_ready != unicode_ready { return false; }
        p.locale == locale && p.list.as_ref() == list.as_slice()
    }) {
        return;
    }
    // Each key on its own row (name, aliases, title), so a fuzzy match never runs from one into the
    // other, and a command ranks by its better key; `owners` maps each arena row back to its command.
    let mut arena = opencode_search::SearchArena::default();
    let mut owners = Vec::with_capacity(list.iter().map(|row| 2 + row.aliases.len()).sum());
    #[cfg(target_arch = "wasm32")] let mut non_ascii = false;
    for (index, row) in list.iter_mut().enumerate() {
        row.row_key = format!("command-{}", row.id);
        row.label = format!("/{}", row.name);
        row.keycaps = opencode_ui::keymap::sequence::caps(&row.keys);
        #[cfg(target_arch = "wasm32")] if !non_ascii { non_ascii = !row.name.is_ascii() || !row.title.is_ascii() || row.aliases.iter().any(|alias| !alias.is_ascii()); }
        arena.push(&row.name);
        owners.push(index);
        for alias in &row.aliases { arena.push(alias); owners.push(index); }
        arena.push(&row.title);
        owners.push(index);
    }
    let (list, arena, owners) = (Rc::from(list), arena, owners);
    *cache = Some(Projection { stamp, locale, overrides, #[cfg(target_arch = "wasm32")] unicode_ready, #[cfg(target_arch = "wasm32")] non_ascii, list, arena, owners, last_query: None });
}

fn matched_indices(query: &str, list: &[Item], arena: &opencode_search::SearchArena, owners: &[usize]) -> Vec<usize> {
    let mut seen = vec![false; list.len()];
    arena
        .query(query, owners.len())
        .into_iter()
        .filter_map(|row| owners.get(row).copied())
        .filter(|&i| !std::mem::replace(&mut seen[i], true))
        .collect()
}

pub(super) type ProjectionMatches = (Rc<[Item]>, Option<Rc<[usize]>>);

/// Returns the shared command projection and, when `query` is non-empty, its cached ranked match
/// indices (`None` means every entry in `list` matches in order).
pub(super) fn resolve_matches(host: &dyn SlashHost, query: &str) -> Option<ProjectionMatches> {
    ensure_projection(host);
    let mut cache = host.slash().projection.borrow_mut();
    let proj = cache.as_mut()?;
    if query.is_empty() {
        return Some((Rc::clone(&proj.list), None));
    }
    if proj.last_query.as_ref().is_none_or(|(q, _)| q != query) {
        let indices = Rc::<[usize]>::from(matched_indices(query, &proj.list, &proj.arena, &proj.owners));
        proj.last_query = Some((query.to_owned(), indices));
    }
    #[cfg(target_arch = "wasm32")]
    let trimmed = query.trim();
    #[cfg(target_arch = "wasm32")]
    let need_unicode = !proj.unicode_ready && !trimmed.is_empty() && (proj.non_ascii || !trimmed.is_ascii());
    let indices = proj.last_query.as_ref().map(|(_, ids)| Rc::clone(ids));
    let out = (Rc::clone(&proj.list), indices);
    drop(cache);
    #[cfg(target_arch = "wasm32")]
    if need_unicode && let Some(request) = UNICODE_REQUESTER.with(Cell::get) { request(); }
    Some(out)
}

/// Cached full `/` command list shared via `Rc<[Item]>`, reusing `Slash::projection` while
/// `SlashHost::builtin_slash_stamp` and server commands stay unchanged.
pub fn slash_list_shared(host: &dyn SlashHost) -> Rc<[Item]> {
    ensure_projection(host);
    host.slash()
        .projection
        .borrow()
        .as_ref()
        .map_or_else(|| Rc::<[Item]>::from([]), |p| Rc::clone(&p.list))
}

/// The commands the query finds by name or title, best first, as Desktop's `commandList`
/// filters them (`editor/interaction.ts:336-340`: fuzzysort over `trigger` and `title`); all
/// of them, in order, for no query.
pub fn slash_items(host: &dyn SlashHost) -> Vec<Item> {
    let Some(query) = host.slash_suggest().state.commands().map(|l| l.query.as_str()) else {
        return Vec::new();
    };
    let Some((list, indices)) = resolve_matches(host, query) else { return Vec::new() };
    match indices {
        None => list.to_vec(),
        Some(ids) => ids.iter().map(|&i| list[i].clone()).collect(),
    }
}

/// Matching `/` command row IDs for the active query without cloning full `Item` metadata.
pub fn slash_item_ids(host: &dyn SlashHost) -> Vec<String> {
    let Some(query) = host.slash_suggest().state.commands().map(|l| l.query.as_str()) else {
        return Vec::new();
    };
    let Some((list, indices)) = resolve_matches(host, query) else { return Vec::new() };
    match indices {
        None => list.iter().map(|c| c.id.clone()).collect(),
        Some(ids) => ids.iter().map(|&i| list[i].id.clone()).collect(),
    }
}

pub fn slash_active(host: &dyn SlashHost) -> Option<String> {
    host.slash_suggest().state.commands().and_then(|l| l.active.id()).map(str::to_owned)
}

/// A picked command (`onSuggestionSelect`, then `draft.setText`): an app command that takes
/// no words clears the draft, unless it came from the commands menu, and runs; any other
/// fills in `/name `, before the draft's words when the menu picked it.
pub fn pick_command(host: &mut dyn SlashHost, id: &str, menu: bool, tx: &mut Tx) {
    let Some(item) = slash_list_shared(host).iter().find(|c| c.id == id).cloned() else { return };
    if let Some(command) = item.builtin.filter(|_| !item.args) {
        if !menu {
            let composer = host.slash_composer_mut();
            let len = composer.text.len();
            composer.set_selection(0, len);
            composer.insert("");
        }
        host.run_builtin_command(command, tx);
        return;
    }
    let composer = host.slash_composer_mut();
    let len = composer.text.len();
    let trimmed_start = composer.text.trim_start();
    let trim_start = len - trimmed_start.len();
    let trimmed = trimmed_start.trim_end();
    let trim_end = trim_start + trimmed.len();
    let prefix = format!("/{} ", item.name);
    let (text, shifted_marks) = if menu && trim_start < trim_end {
        let marks: Vec<MarkRange> = composer
            .pills()
            .filter(|(r, _)| r.start >= trim_start && r.end <= trim_end)
            .map(|(r, id)| {
                let start = prefix.len() + (r.start - trim_start);
                let end = prefix.len() + (r.end - trim_start);
                MarkRange::new(start..end, Mark::Pill(id.to_owned()))
            })
            .collect();
        (format!("{prefix}{trimmed}"), marks)
    } else {
        (prefix, Vec::new())
    };
    composer.undo_group(|c| {
        c.set_selection(0, len);
        c.insert(&text);
        if !shifted_marks.is_empty() {
            c.set_marks(shifted_marks);
        }
    });
}

/// A sent `/name` naming an app command and no server one runs it, and the draft clears; a
/// command that takes words runs with the rest (`parseClientSlashCommand`).
pub fn run_slash(host: &mut dyn SlashHost, text: &str, tx: &mut Tx) -> bool {
    let Some((name, words)) = parse_slash(text.trim()) else { return false };
    let server_key = host.slash_server_key();
    let dir = host.slash_directory();
    if host.slash().active_commands(host.slash_is_live(), &server_key, &dir).iter().any(|c| c.name == name) {
        return false;
    }
    let item = slash_list_shared(host).iter().find(|c| c.builtin.is_some() && (c.name == name || c.aliases.iter().any(|alias| alias == name))).cloned();
    let Some(item) = item else { return false };
    if item.args {
        let Some(command) = item.builtin else { return false };
        let composer = host.slash_composer_mut();
        let len = composer.text.len();
        composer.set_selection(0, len);
        composer.insert("");
        host.run_slash_command(command, words, tx);
        return true;
    }
    if !words.is_empty() {
        return false;
    }
    pick_command(host, &item.id, false, tx);
    true
}

/// Takes in fetched commands and prefetches `/api/command?location[directory]=…` whenever the
/// composer enters a directory or `/` opens, so both the popover and pasted/submitted `/commands`
/// dispatch accurately (`packages/client/src/solid/data.ts:1522-1540, 2541-2544`).
pub fn poll_commands(host: &mut dyn SlashHost, tx: &mut Tx) -> bool {
    let mut changed = false;
    let open = host.slash_suggest().state.commands().is_some();
    let landed = match host.slash().fetch_gate.get() {
        FetchGate::Idle => None,
        FetchGate::InFlight => {
            let slash = host.slash();
            let mut got = slash.fetch.take();
            if got.is_some() {
                slash.step_gate(FetchGateEvent::Settled);
            } else if !slash.fetch.is_pending() {
                // Re-check `take()` after observing `!is_pending()` so a worker completing between
                // the first `take()` and `is_pending()` is never dropped in `SlotState::Loading`.
                got = slash.fetch.take();
                slash.step_gate(FetchGateEvent::Settled);
            }
            got
        }
    };
    let mut active_key: Option<(ServerKey, String)> = None;
    if let Some((srv, directory, attempt, result)) = landed {
        let updated = result.is_some();
        let matched = {
            let slash = host.slash_mut();
            if let Some(entry) = slash.slots.get_mut(&(&srv, directory.as_str()) as &dyn SlotKeyRef) {
                let matched = matches!(entry.state, SlotState::Loading { attempt: a, .. } if a == attempt);
                step_slot(&mut slash.seq, &mut entry.state, SlotEvent::Answered { attempt, result });
                touch_slot(&slash.clock, entry);
                if matched && updated { *slash.projection.get_mut() = None; }
                matched
            } else {
                false
            }
        };
        if matched && updated {
            let (active_server, active_dir) =
                active_key.get_or_insert_with(|| (host.slash_server_key(), host.slash_directory()));
            if srv == *active_server && directory == *active_dir {
                changed = true;
                if open {
                    tx.instant();
                    host.refresh_slash_suggestions(tx);
                }
            }
        }
    }
    let just_opened = if open != (host.slash().popover == PopoverState::Open) {
        host.slash_mut().popover.observe(open)
    } else {
        false
    };
    if !host.slash_is_live() || (!open && !host.slash_prefetch_ready()) {
        return changed;
    }
    let (active_server, active_dir) =
        active_key.unwrap_or_else(|| (host.slash_server_key(), host.slash_directory()));
    let needs_fetch = {
        let slash = host.slash();
        match slash.slots.get(&(&active_server, active_dir.as_str()) as &dyn SlotKeyRef) {
            None => true,
            Some(entry) => {
                touch_slot(&slash.clock, entry);
                match entry.state {
                    SlotState::Idle | SlotState::Stale { .. } => true,
                    SlotState::Failed { .. } => just_opened,
                    SlotState::Loading { .. } | SlotState::Loaded { .. } => false,
                }
            }
        }
    };
    if !needs_fetch { return changed; }
    let Some(server) = host.slash_live_server() else { return changed };
    let key = SlotKey(active_server.clone(), active_dir.clone());
    let slash = host.slash_mut();
    for (k, entry) in &mut slash.slots {
        if *k != key { step_slot(&mut slash.seq, &mut entry.state, SlotEvent::Superseded); }
    }
    let inserted = !slash.slots.contains_key(&key);
    let tick = next_tick(&slash.clock);
    let entry = slash.slots.entry(key.clone()).or_default();
    entry.last_used.set(tick);
    let attempt = step_slot(&mut slash.seq, &mut entry.state, SlotEvent::Ensure { retry_failed: just_opened });
    if inserted { slash.evict_lru(&key); }
    let Some(attempt) = attempt else { return changed };
    slash.step_gate(FetchGateEvent::Armed);
    slash.fetch.request(active_dir, move |directory| async move {
        let path = format!("/api/command{}", location_query((!directory.is_empty()).then_some(directory.as_str())));
        let result = server.get_json_within_with(&path, wire::COMMANDS_TIMEOUT, wire::parse_commands_bytes).await.ok();
        (active_server, directory, attempt, result)
    });
    changed
}

/// A `/name args` draft naming a known command: the name and the arguments.
pub fn slash_command(host: &dyn SlashHost, text: &str) -> Option<(String, String)> {
    let (name, args) = parse_slash(text)?;
    let server_key = host.slash_server_key();
    let dir = host.slash_directory();
    host.slash()
        .active_commands(host.slash_is_live(), &server_key, &dir)
        .iter()
        .any(|c| c.name == name)
        .then(|| (name.to_owned(), args.to_owned()))
}
