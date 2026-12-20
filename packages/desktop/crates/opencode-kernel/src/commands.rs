//! Unified command registry shared across command palettes, slash menus, and shortcut sheets.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fmt;
use std::sync::OnceLock;

/// Localized or static label for a command title or description.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandTitle {
    /// Compile-time validated key resolved through `opencode-i18n`.
    Key(opencode_i18n::Key),
    /// Static literal for apps or dynamic features without a catalog key.
    Static(&'static str),
}

impl CommandTitle {
    /// Resolves this title in the active locale.
    pub fn resolve(self) -> &'static str {
        match self {
            Self::Key(key) => opencode_i18n::I18N.text(key),
            Self::Static(text) => text,
        }
    }
}

impl From<opencode_i18n::Key> for CommandTitle {
    fn from(key: opencode_i18n::Key) -> Self {
        Self::Key(key)
    }
}

impl From<&'static str> for CommandTitle {
    fn from(text: &'static str) -> Self {
        Self::Static(text)
    }
}

/// What a `/slash` command's argument completes as in the composer (Desktop's
/// `slashComplete`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlashComplete {
    /// A directory path (`/cd`): the composer lists the directories it matches.
    Directory,
}

/// One registered command entry targeting host state `S`.
pub struct CommandEntry<S> {
    pub id: &'static str,
    pub title: CommandTitle,
    pub description: Option<CommandTitle>,
    pub slash: Option<&'static str>,
    pub keybind: Option<&'static str>,
    /// Optional host keymap binding id (for example `"settings.open"` or `"mcp.toggle"`).
    pub bind_id: Option<&'static str>,
    pub section: Option<&'static str>,
    pub hidden: bool,
    /// Explicit ascending palette display order (ties preserve registration order).
    pub order: u16,
    /// Dynamic title resolver evaluated against live host state, overriding [`Self::title`].
    pub titled: Option<fn(&S) -> CommandTitle>,
    pub enabled: fn(&S) -> bool,
    pub run: fn(&mut S, &mut rune::Tx),
    /// What its `/slash` does with the words typed after it, trimmed and possibly none, when it
    /// takes any (Desktop's `slashArguments`).
    pub words: Option<fn(&mut S, &str, &mut rune::Tx)>,
    /// What its `/slash` argument completes as in the composer (Desktop's `slashComplete`).
    pub complete: Option<SlashComplete>,
}

impl<S> Clone for CommandEntry<S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S> Copy for CommandEntry<S> {}

impl<S> fmt::Debug for CommandEntry<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CommandEntry")
            .field("id", &self.id)
            .field("title", &self.title)
            .field("slash", &self.slash)
            .field("keybind", &self.keybind)
            .field("bind_id", &self.bind_id)
            .field("section", &self.section)
            .field("hidden", &self.hidden)
            .field("order", &self.order)
            .finish()
    }
}

fn always_enabled<S>(_: &S) -> bool {
    true
}

const fn canonical_slash(name: &'static str) -> Option<&'static str> {
    let mut bytes = name.as_bytes();
    while let [b'/', rest @ ..] = bytes {
        bytes = rest;
    }
    if bytes.is_empty() {
        return None;
    }
    match std::str::from_utf8(bytes) {
        Ok(stripped) => Some(stripped),
        Err(_) => None,
    }
}

impl<S> CommandEntry<S> {
    /// Creates an enabled command with a localized or static title and explicit palette `order`.
    pub fn new(
        id: &'static str,
        title: impl Into<CommandTitle>,
        order: u16,
        run: fn(&mut S, &mut rune::Tx),
    ) -> Self {
        Self {
            id,
            title: title.into(),
            description: None,
            slash: None,
            keybind: None,
            bind_id: None,
            section: None,
            hidden: false,
            order,
            titled: None,
            enabled: always_enabled,
            run,
            words: None,
            complete: None,
        }
    }

    /// Const constructor backed by an `opencode-i18n` key and explicit palette `order`.
    pub const fn from_key(
        id: &'static str,
        title: opencode_i18n::Key,
        order: u16,
        run: fn(&mut S, &mut rune::Tx),
    ) -> Self {
        Self {
            id,
            title: CommandTitle::Key(title),
            description: None,
            slash: None,
            keybind: None,
            bind_id: None,
            section: None,
            hidden: false,
            order,
            titled: None,
            enabled: always_enabled,
            run,
            words: None,
            complete: None,
        }
    }

    /// Attaches a description shown below the command title.
    pub fn describe(mut self, description: impl Into<CommandTitle>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Attaches a composer `/slash` trigger name (stripping any leading `/`).
    pub const fn slash(mut self, name: &'static str) -> Self {
        self.slash = canonical_slash(name);
        self
    }

    /// Makes the `/slash` trigger take the words typed after it (Desktop's `slashArguments`):
    /// picked from the list it types `/name ` instead of running, and sent it runs `words` with
    /// what follows the name.
    pub const fn slash_words(mut self, words: fn(&mut S, &str, &mut rune::Tx)) -> Self {
        self.words = Some(words);
        self
    }

    /// Makes the composer list directories for the `/slash` argument (Desktop's
    /// `slashComplete: "directory"`).
    pub const fn slash_complete(mut self, complete: SlashComplete) -> Self {
        self.complete = Some(complete);
        self
    }

    /// Attaches a default shortcut spec (for example `"alt+shift+mod+k"`), overridable by command id.
    pub const fn keybind(mut self, spec: &'static str) -> Self {
        self.keybind = Some(spec);
        self
    }

    /// Links the command to a host keymap binding id (for example `"settings.open"`).
    pub const fn bind_id(mut self, id: &'static str) -> Self {
        self.bind_id = Some(id);
        self
    }

    /// Assigns the command to a named palette/settings section.
    pub const fn section(mut self, section: &'static str) -> Self {
        self.section = Some(section);
        self
    }

    /// Marks the command as hidden from default palette listings while staying invokable.
    pub const fn hidden(mut self) -> Self {
        self.hidden = true;
        self
    }

    /// Attaches a dynamic title resolver evaluated against live host state, overriding [`Self::title`].
    pub const fn titled(mut self, titled: fn(&S) -> CommandTitle) -> Self {
        self.titled = Some(titled);
        self
    }

    /// Restricts when the command is listed and executable.
    pub const fn when(mut self, enabled: fn(&S) -> bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Resolves the command's static title in the active locale.
    pub fn title_text(&self) -> &'static str {
        self.title.resolve()
    }

    /// Resolves the command's title for `state` in the active locale.
    pub fn title_for(&self, state: &S) -> &'static str {
        self.titled.map_or(self.title, |f| f(state)).resolve()
    }

    /// Resolves the command's description in the active locale, if present.
    pub fn description_text(&self) -> Option<&'static str> {
        self.description.map(CommandTitle::resolve)
    }

    /// Parses the default [`Self::keybind`] spec into a non-empty [`rune::Keybind`], if set.
    pub fn parsed_keybind(&self) -> Option<rune::Keybind> {
        self.keybind
            .and_then(|spec| spec.parse::<rune::Keybind>().ok())
            .filter(|kb| !kb.chords().is_empty())
    }

    /// First default [`rune::Chord`] parsed from [`Self::keybind`], if any.
    pub fn chord(&self) -> Option<rune::Chord> {
        self.parsed_keybind().and_then(|kb| kb.chords().first().copied())
    }

    /// Evaluates whether this command is currently enabled for `state`.
    pub fn is_enabled(&self, state: &S) -> bool {
        (self.enabled)(state)
    }
}

fn initial_keybind<S>(entry: &CommandEntry<S>) -> OnceLock<Option<rune::Keybind>> {
    if entry.bind_id.is_some() || entry.keybind.is_none() {
        return OnceLock::new();
    }
    OnceLock::from(entry.parsed_keybind())
}

fn cached_keybind<'a, S>(
    entry: &CommandEntry<S>,
    slot: &'a OnceLock<Option<rune::Keybind>>,
) -> Option<&'a rune::Keybind> {
    if entry.keybind.is_none() {
        return None;
    }
    slot.get_or_init(|| entry.parsed_keybind()).as_ref()
}

/// Ordered registry of [`CommandEntry`] definitions indexed by id and slash trigger.
pub struct CommandRegistry<S> {
    entries: Vec<CommandEntry<S>>,
    keybinds: Vec<OnceLock<Option<rune::Keybind>>>,
    by_id: HashMap<&'static str, usize>,
    by_slash: HashMap<&'static str, usize>,
}

impl<S> Default for CommandRegistry<S> {
    fn default() -> Self {
        Self::new()
    }
}

impl<S> CommandRegistry<S> {
    /// Creates an empty command registry.
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            keybinds: Vec::new(),
            by_id: HashMap::new(),
            by_slash: HashMap::new(),
        }
    }

    /// Appends a command without sorting or updating indices.
    ///
    /// Used by [`crate::KernelBuilder`] to batch startup registrations into a single
    /// [`Self::resolve`] pass; callers must invoke [`Self::resolve`] before reading the registry
    /// or calling [`Self::register`] or [`Self::unregister`].
    pub(crate) fn push_deferred(&mut self, mut entry: CommandEntry<S>) {
        entry.slash = entry.slash.and_then(canonical_slash);
        self.entries.push(entry);
    }

    /// Deduplicates buffered entries by `id` (last registration wins, using its own registration
    /// position for equal-`order` ties), sorts by ascending [`CommandEntry::order`], initializes
    /// default keybind slots (lazily for entries with [`CommandEntry::bind_id`]), and builds the
    /// `id` and slash lookup tables once.
    pub(crate) fn resolve(&mut self) {
        let len = self.entries.len();
        if len == 0 {
            self.keybinds.clear();
            self.by_id.clear();
            self.by_slash.clear();
            return;
        }
        let mut order: Vec<usize> = (0..len).collect();
        order.sort_unstable_by_key(|&seq| (self.entries[seq].order, seq));

        self.by_id.clear();
        self.by_id.reserve(len);
        let mut has_dups = false;
        for (pos, &seq) in order.iter().enumerate() {
            match self.by_id.entry(self.entries[seq].id) {
                Entry::Vacant(slot) => {
                    slot.insert(pos);
                }
                Entry::Occupied(mut slot) => {
                    has_dups = true;
                    if seq > order[*slot.get()] {
                        *slot.get_mut() = pos;
                    }
                }
            }
        }

        if has_dups {
            let mut sorted = Vec::with_capacity(self.by_id.len());
            for (pos, &seq) in order.iter().enumerate() {
                let entry = self.entries[seq];
                if self.by_id.get(entry.id).copied() == Some(pos) {
                    sorted.push(entry);
                }
            }
            self.entries = sorted;
            self.rebuild_indices();
        } else {
            self.entries = order.into_iter().map(|seq| self.entries[seq]).collect();
            self.rebuild_slash_index();
        }

        self.keybinds.clear();
        self.keybinds.extend(self.entries.iter().map(initial_keybind));
    }

    /// Registers a command in ascending [`CommandEntry::order`] (ties preserve registration
    /// order), replacing any existing entry with the same `id`.
    pub fn register(&mut self, mut entry: CommandEntry<S>) {
        debug_assert_eq!(
            self.entries.len(),
            self.keybinds.len(),
            "CommandRegistry::resolve must be called after push_deferred",
        );
        entry.slash = entry.slash.and_then(canonical_slash);
        let parsed = initial_keybind(&entry);
        if let Some(&old_idx) = self.by_id.get(entry.id) {
            self.entries.remove(old_idx);
            self.keybinds.remove(old_idx);
        }
        let idx = self.entries.partition_point(|existing| existing.order <= entry.order);
        self.entries.insert(idx, entry);
        self.keybinds.insert(idx, parsed);
        self.rebuild_indices();
    }

    /// Removes a command by id, returning it if it was registered.
    pub fn unregister(&mut self, id: &str) -> Option<CommandEntry<S>> {
        debug_assert_eq!(
            self.entries.len(),
            self.keybinds.len(),
            "CommandRegistry::resolve must be called after push_deferred",
        );
        let idx = self.by_id.remove(id)?;
        let removed = self.entries.remove(idx);
        self.keybinds.remove(idx);
        self.rebuild_indices();
        Some(removed)
    }

    /// Looks up a command by its unique id.
    pub fn get(&self, id: &str) -> Option<&CommandEntry<S>> {
        let &idx = self.by_id.get(id)?;
        self.entries.get(idx)
    }

    /// Looks up a command by its slash trigger (accepts `"foo"` or `"/foo"`).
    pub fn by_slash(&self, slash: &str) -> Option<&CommandEntry<S>> {
        let key = slash.trim_start_matches('/');
        if key.is_empty() {
            return None;
        }
        let &idx = self.by_slash.get(key)?;
        self.entries.get(idx)
    }

    /// Executes the command with `id` if it exists and is enabled for `state`.
    pub fn execute(&self, id: &str, state: &mut S, tx: &mut rune::Tx) -> bool {
        let Some(entry) = self.get(id).copied() else {
            return false;
        };
        if !(entry.enabled)(state) {
            return false;
        }
        (entry.run)(state, tx);
        true
    }

    /// Iterates all registered commands in ascending [`CommandEntry::order`] (ties preserve
    /// registration order).
    pub fn iter(&self) -> std::slice::Iter<'_, CommandEntry<S>> {
        self.entries.iter()
    }

    /// Iterates registered commands in ascending [`CommandEntry::order`] together with their
    /// cached default first chord.
    pub fn iter_with_chords(&self) -> impl Iterator<Item = (&CommandEntry<S>, Option<rune::Chord>)> {
        self.entries.iter().zip(self.keybinds.iter()).map(|(entry, kb)| {
            (entry, cached_keybind(entry, kb).and_then(|k| k.chords().first().copied()))
        })
    }

    /// Iterates registered commands in ascending [`CommandEntry::order`] together with their full
    /// cached default [`rune::Keybind`] (preserving all comma-separated alternatives).
    pub fn iter_with_keybinds(&self) -> impl Iterator<Item = (&CommandEntry<S>, Option<&rune::Keybind>)> {
        self.entries
            .iter()
            .zip(self.keybinds.iter())
            .map(|(entry, kb)| (entry, cached_keybind(entry, kb)))
    }

    /// Finds the first command associated with host keymap `bind_id`, returning it when enabled.
    pub fn find_bind(&self, bind_id: &str, state: &S) -> Option<CommandEntry<S>> {
        let entry = self.entries.iter().find(|entry| entry.bind_id == Some(bind_id))?;
        entry.is_enabled(state).then_some(*entry)
    }

    /// Finds the first command matching `ev` against its default [`CommandEntry::keybind`],
    /// returning `None` if it is disabled or if no command matches.
    pub fn find_key(&self, state: &S, ev: &rune::KeyEvent, tx: &rune::Tx) -> Option<CommandEntry<S>> {
        self.find_default_key(state, ev, tx, |_| false)
    }

    /// Finds the first command whose default [`CommandEntry::keybind`] matches `ev`, skipping
    /// commands linked to a host keymap binding ([`CommandEntry::bind_id`]) and commands for
    /// which `has_override` returns `true` (those are dispatched by the host's override table).
    ///
    /// If the first matching command is disabled, returns `None` rather than firing a second
    /// command on the same chord.
    pub fn find_default_key(
        &self,
        state: &S,
        ev: &rune::KeyEvent,
        tx: &rune::Tx,
        has_override: impl Fn(&str) -> bool,
    ) -> Option<CommandEntry<S>> {
        let plain = !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo);
        if plain && tx.focused().is_some() {
            return None;
        }
        let (entry, _) = self
            .entries
            .iter()
            .zip(self.keybinds.iter())
            .find(|(entry, default_kb)| {
                entry.bind_id.is_none()
                    && !has_override(entry.id)
                    && cached_keybind(entry, default_kb).is_some_and(|kb| kb.matches_tx(ev, tx))
            })?;
        entry.is_enabled(state).then_some(*entry)
    }

    /// Iterates registered commands currently enabled for `state`.
    pub fn enabled<'a>(&'a self, state: &'a S) -> impl Iterator<Item = &'a CommandEntry<S>> {
        self.entries.iter().filter(move |entry| (entry.enabled)(state))
    }

    /// Number of registered commands.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when no commands are registered.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn rebuild_indices(&mut self) {
        self.by_id.clear();
        self.by_id.reserve(self.entries.len());
        for (idx, entry) in self.entries.iter().enumerate() {
            self.by_id.insert(entry.id, idx);
        }
        self.rebuild_slash_index();
    }

    fn rebuild_slash_index(&mut self) {
        self.by_slash.clear();
        let slash_count = self.entries.iter().filter(|entry| entry.slash.is_some()).count();
        self.by_slash.reserve(slash_count);
        for (idx, entry) in self.entries.iter().enumerate() {
            if let Some(key) = entry.slash.map(|s| s.trim_start_matches('/')).filter(|s| !s.is_empty()) {
                self.by_slash.insert(key, idx);
            }
        }
    }

    /// Approximate heap bytes retained by the command registry vectors and lookup tables.
    pub fn estimated_bytes(&self) -> usize {
        fn map_bytes(cap: usize) -> usize {
            if cap == 0 {
                return 0;
            }
            let raw = cap.saturating_mul(8).saturating_add(6).saturating_div(7).max(4);
            raw.checked_next_power_of_two()
                .unwrap_or(raw)
                .saturating_mul(size_of::<(&'static str, usize)>().saturating_add(1))
                .saturating_add(16)
        }
        self.entries
            .capacity()
            .saturating_mul(size_of::<CommandEntry<S>>())
            .saturating_add(
                self.keybinds
                    .capacity()
                    .saturating_mul(size_of::<OnceLock<Option<rune::Keybind>>>()),
            )
            .saturating_add(map_bytes(self.by_id.capacity()))
            .saturating_add(map_bytes(self.by_slash.capacity()))
    }
}

impl<S> fmt::Debug for CommandRegistry<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CommandRegistry").field("len", &self.entries.len()).finish()
    }
}
