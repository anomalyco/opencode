//! Settings › Shortcuts' changes over the table (Desktop's `settings.v3.keybinds`): a command id
//! and the keybind it takes instead (`"mod+shift+l"`, `"mod+k mod+c"`, `"none"` for unbound).
//! [`apply`] parses every spec via `rune::KeyBindings::parse_alternatives`, installs single-stroke
//! overrides for `Bind::keybind` / `keymap::base` / [`command`], and publishes multi-stroke chords
//! in an authoritative `Arc<rune::Keymap>` reclaimed on replacement.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use rune::{Chord, KeyBinding, KeyBindings, Keybind, Keymap};

use super::{Bind, all, valid_prompt_first_stroke};

/// Shortcuts saved under another id before (old, now): `session.stop` became Desktop's
/// `prompt.stop` (opencode#64394), and the commands below took Desktop's own ids, so a keybind
/// written by Desktop or for it names the same command here.
const RENAMES: [(&str, &str); 10] = [
    ("session.stop", "prompt.stop"),
    ("new", "session.new"),
    ("reload", "config.reload"),
    ("compact", "session.compact"),
    ("copy-project", "project.copyID"),
    ("copy-session", "session.copyID"),
    ("export", "session.export"),
    ("undo", "session.undo"),
    ("redo", "session.redo"),
    ("fork", "session.fork"),
];

const HAS_TABLE: u8 = 1 << 0;
const HAS_COMMANDS: u8 = 1 << 1;
const HAS_CHORDS: u8 = 1 << 2;

type CommandOverrides = Arc<[(String, Arc<Keybind>)]>;
type IdIndex = HashMap<Box<str>, usize>;

/// Active override generation installed by [`apply`].
///
/// Owns every parsed [`Keybind`], [`KeyBindings`], and multi-stroke [`Keymap`] so replaced or
/// cleared overrides are reclaimed once active readers drop their reference.
struct Snapshot {
    /// The table's single-stroke overrides, by `Bind` (empty when no overrides are installed).
    table: Vec<Option<Arc<Keybind>>>,
    /// Single-stroke overrides for commands without a row in the table, by id (`None` when none).
    commands: Option<CommandOverrides>,
    /// SipHash index from command id to the first matching slot in `commands` (`None` when empty).
    command_index: Option<IdIndex>,
    /// Full ordered `KeyBindings` for every overridden command (preserving first-choice display
    /// order across mixed single-stroke and multi-stroke alternatives).
    bindings: Vec<(String, KeyBindings)>,
    /// SipHash index from command id to the first matching slot in `bindings` (`None` when empty).
    binding_index: Option<IdIndex>,
    /// Authoritative `rune::Keymap` of all multi-stroke (`len >= 2`) chord bindings (`None` when
    /// no multi-stroke chord is bound).
    chords: Option<Arc<Keymap>>,
}

impl Snapshot {
    const fn empty() -> Self {
        Self {
            table: Vec::new(),
            commands: None,
            command_index: None,
            bindings: Vec::new(),
            binding_index: None,
            chords: None,
        }
    }

    fn command(&self, id: &str) -> Option<&Arc<Keybind>> {
        let idx = *self.command_index.as_ref()?.get(id)?;
        self.commands.as_deref()?.get(idx).map(|(_, kb)| kb)
    }

    fn binding(&self, id: &str) -> Option<&KeyBindings> {
        let idx = *self.binding_index.as_ref()?.get(id)?;
        self.bindings.get(idx).map(|(_, kb)| kb)
    }
}

/// Builds a first-wins SipHash lookup index from command id to slice index (`None` when empty).
fn build_index<V>(entries: &[(String, V)]) -> Option<IdIndex> {
    if entries.is_empty() {
        return None;
    }
    let mut index = HashMap::with_capacity(entries.len());
    for (idx, (id, _)) in entries.iter().enumerate() {
        index.entry(Box::<str>::from(id.as_str())).or_insert(idx);
    }
    Some(index)
}

fn index_bytes(index: Option<&IdIndex>) -> usize {
    let Some(map) = index else {
        return 0;
    };
    let table = map.capacity().saturating_mul(size_of::<Box<str>>() + size_of::<usize>() + 1);
    map.keys().fold(table, |acc, key| acc.saturating_add(key.len()))
}

/// Currently installed shortcut overrides.
static STATE: RwLock<Snapshot> = RwLock::new(Snapshot::empty());
/// Presence bitmask (`HAS_TABLE | HAS_COMMANDS | HAS_CHORDS`) mirroring `STATE`, stored with
/// `Release` under `STATE`'s write lock inside [`apply`] so readers skip `STATE.read()` on empty
/// domains via an `Acquire` load.
static FLAGS: AtomicU8 = AtomicU8::new(0);
/// Optional host callback invoked after [`apply`] installs new overrides (e.g. menu bar refresh).
static ON_CHANGED: RwLock<Option<fn()>> = RwLock::new(None);
/// Non-table command ids ignored by [`apply`] (statically hidden, argument-taking slash-only
/// commands with no default binding); saved settings on disk remain untouched.
static IGNORED: RwLock<BTreeSet<String>> = RwLock::new(BTreeSet::new());
/// Monotonic counter bumped whenever [`apply`] installs overrides, so regions and memos reading
/// `Bind::keycaps()` / `Bind::label()` can track shortcut changes.
static VERSION: AtomicU64 = AtomicU64::new(0);

/// Returns the legacy saved keybind id for canonical command `id`, if it was renamed.
pub fn legacy_id_for(id: &str) -> Option<&'static str> {
    RENAMES.iter().find(|(_, now)| *now == id).map(|(old, _)| *old)
}

/// Whether Settings installed any parsed shortcut override (table row, extra command, or chord).
pub fn has_any() -> bool {
    FLAGS.load(Ordering::Acquire) & (HAS_TABLE | HAS_COMMANDS | HAS_CHORDS) != 0
}

/// Whether Settings installed an override for table row `b` (including `"none"` or a chord).
pub fn is_overridden(b: Bind) -> bool {
    if FLAGS.load(Ordering::Acquire) & HAS_TABLE == 0 {
        return false;
    }
    let state = STATE.read().unwrap_or_else(|e| e.into_inner());
    state.table.get(b as usize).is_some_and(Option::is_some)
}

/// Changes whenever [`apply`] installs new shortcut overrides.
pub fn version() -> u64 {
    VERSION.load(Ordering::Acquire)
}

fn single_keybind(kb: &KeyBindings, is_prompt: bool) -> Keybind {
    let singles: Vec<Chord> = kb
        .sequences()
        .iter()
        .filter(|seq| seq.len() == 1)
        .map(|seq| seq.chords()[0])
        .filter(|&chord| !is_prompt || valid_prompt_first_stroke(chord))
        .collect();
    Keybind::from(singles.as_slice())
}

fn push_chords(km: &mut Keymap, id: &str, kb: &KeyBindings, is_prompt: bool) {
    for seq in kb.sequences().iter().filter(|seq| seq.len() >= 2) {
        if is_prompt && seq.chords().first().is_some_and(|&c| !valid_prompt_first_stroke(c)) {
            continue;
        }
        let binding = KeyBinding::new(seq.clone(), id);
        let binding = if is_prompt {
            let Ok(scoped) = binding.when_str("prompt") else {
                continue;
            };
            scoped
        } else {
            binding
        };
        km.push(binding);
    }
}

/// The shared view shortcut a table row stands for, if any.
pub(super) fn view_bind(b: Bind) -> Option<super::base::Bind> {
    use super::base::Bind as V;
    Some(match b {
        Bind::OpenProject => V::OpenProject,
        Bind::ZoomIn => V::ZoomIn,
        Bind::ZoomOut => V::ZoomOut,
        Bind::ZoomReset => V::ZoomReset,
        Bind::Model => V::Model,
        Bind::Agent => V::Agent,
        Bind::AgentBack => V::AgentBack,
        Bind::Variant => V::Variant,
        Bind::Attach => V::Attach,
        Bind::SubmitAnswer => V::QuestionAdvance,
        Bind::QuestionBack => V::QuestionBack,
        Bind::Stop => V::Stop,
        _ => return None,
    })
}

/// Registers a host hook invoked after [`apply`] updates overrides (for example, to refresh a
/// native menu bar's key equivalents). Replaces any previously registered hook.
pub fn set_on_changed(hook: fn()) {
    *ON_CHANGED.write().unwrap_or_else(|e| e.into_inner()) = Some(hook);
}

/// Replaces the set of non-table command ids ignored by [`apply`], returning `true` if changed.
pub fn set_ignored(ids: BTreeSet<String>) -> bool {
    let mut guard = IGNORED.write().unwrap_or_else(|e| e.into_inner());
    if *guard == ids {
        return false;
    }
    *guard = ids;
    true
}

/// Adds non-table command ids ignored by [`apply`] without removing existing entries (used before
/// a window's deferred plugins finish booting), returning `true` if the set grew.
pub fn extend_ignored(ids: impl IntoIterator<Item = String>) -> bool {
    let mut guard = IGNORED.write().unwrap_or_else(|e| e.into_inner());
    let before = guard.len();
    guard.extend(ids);
    guard.len() != before
}

/// Installs `map` (command id to keybind) over the defaults and notifies any registered
/// [`set_on_changed`] host hook.
pub fn apply(map: &BTreeMap<String, String>) {
    let rows = all();
    // A row's change, else one saved under the id it had before. Nothing saved is rewritten, so an
    // older build still reads its own id.
    let saved = |id: &str| {
        map.get(id).or_else(|| {
            RENAMES.iter().find(|(_, now)| *now == id).and_then(|(old, _)| map.get(*old))
        })
    };
    let mut table = Vec::with_capacity(if map.is_empty() { 0 } else { rows.len() });
    let mut bindings = Vec::new();
    let mut chords = Keymap::new();
    if !map.is_empty() {
        for b in rows {
            let parsed = saved(b.id).and_then(|spec| KeyBindings::parse_alternatives(spec).ok());
            if let Some(kb) = parsed {
                let is_prompt = b.bind.is_prompt();
                table.push(Some(Arc::new(single_keybind(&kb, is_prompt))));
                push_chords(&mut chords, b.id, &kb, is_prompt);
                bindings.push((b.id.to_owned(), kb));
            } else {
                table.push(None);
            }
        }
    }
    // A command saved under its old id keeps that keybind under its new one, unless the new one is
    // saved too (a renamed row reads its old id above).
    // Pre-index built-in row ids only past tiny maps so 0..=4 overrides skip the set allocation.
    let row_ids: Option<HashSet<&'static str>> =
        (map.len() > 4).then(|| rows.iter().map(|b| b.id).collect());
    let is_row = |id: &str| match row_ids.as_ref() {
        Some(ids) => ids.contains(id),
        None => rows.iter().any(|b| b.id == id),
    };
    let mut commands = Vec::new();
    let ignored = (!map.is_empty()).then(|| IGNORED.read().unwrap_or_else(|e| e.into_inner()));
    for (id, spec) in map {
        if is_row(id.as_str()) {
            continue;
        }
        let resolved = match RENAMES.iter().find(|(old, _)| *old == id.as_str()).map(|(_, now)| *now) {
            Some(now) if map.contains_key(now) || is_row(now) => continue,
            Some(now) => now.to_owned(),
            None => id.clone(),
        };
        if ignored
            .as_ref()
            .is_some_and(|set| set.contains(id.as_str()) || set.contains(resolved.as_str()))
        {
            continue;
        }
        let Ok(kb) = KeyBindings::parse_alternatives(spec) else {
            continue;
        };
        push_chords(&mut chords, &resolved, &kb, false);
        commands.push((resolved.clone(), Arc::new(single_keybind(&kb, false))));
        bindings.push((resolved, kb));
    }
    drop(ignored);
    let has_table = table.iter().any(Option::is_some);
    if !has_table {
        table = Vec::new();
    }
    let commands: Option<CommandOverrides> =
        (!commands.is_empty()).then(|| Arc::from(commands));
    let command_index = commands.as_deref().and_then(build_index);
    let binding_index = build_index(&bindings);
    let chords = (!chords.is_empty()).then(|| Arc::new(chords));
    let mut flags = 0u8;
    if has_table {
        flags |= HAS_TABLE;
    }
    if commands.is_some() {
        flags |= HAS_COMMANDS;
    }
    if chords.is_some() {
        flags |= HAS_CHORDS;
    }
    let previous = {
        let mut state = STATE.write().unwrap_or_else(|e| e.into_inner());
        for b in rows {
            if let Some(v) = view_bind(b.bind) {
                let override_kb = table.get(b.bind as usize).and_then(Option::as_ref).map(Arc::clone);
                super::base::set_override(v, override_kb);
            }
        }
        let previous = std::mem::replace(
            &mut *state,
            Snapshot { table, commands, command_index, bindings, binding_index, chords },
        );
        FLAGS.store(flags, Ordering::Release);
        VERSION.fetch_add(1, Ordering::Release);
        previous
    };
    drop(previous);
    let hook = *ON_CHANGED.read().unwrap_or_else(|e| e.into_inner());
    if let Some(on_changed) = hook {
        on_changed();
    }
}

/// The single-stroke keybind Settings gave table row `b`, if it changed it.
pub fn get(b: Bind) -> Option<Arc<Keybind>> {
    if FLAGS.load(Ordering::Acquire) & HAS_TABLE == 0 {
        return None;
    }
    let state = STATE.read().unwrap_or_else(|e| e.into_inner());
    state.table.get(b as usize)?.clone()
}

/// The single-stroke keybind Settings gave command `id`, which has no row in the table.
pub fn command(id: &str) -> Option<Arc<Keybind>> {
    if FLAGS.load(Ordering::Acquire) & HAS_COMMANDS == 0 {
        return None;
    }
    let state = STATE.read().unwrap_or_else(|e| e.into_inner());
    state.command(id).map(Arc::clone)
}

/// Runs `f` with the single-stroke keybind Settings gave non-table command `id`, if any,
/// borrowing it without cloning the `Arc<Keybind>` or underlying chord lists.
///
/// Releases the `STATE` read lock before calling `f(None)` when `id` has no override.
/// Callers must not invoke [`apply`] from `f` when `Some` is passed.
pub(super) fn with_command<R>(id: &str, f: impl FnOnce(Option<&Keybind>) -> R) -> R {
    if FLAGS.load(Ordering::Acquire) & HAS_COMMANDS != 0 {
        let state = STATE.read().unwrap_or_else(|e| e.into_inner());
        if let Some(kb) = state.command(id) {
            return f(Some(kb.as_ref()));
        }
    }
    f(None)
}

rune::tls::thread_local! {
    static DEFAULT_KEYBIND_CACHE: RefCell<HashMap<&'static str, Rc<Keybind>>> =
        RefCell::new(HashMap::new());
    static DEFAULT_KEYBIND_REST_HOOK: Cell<bool> = const { Cell::new(false) };
}

fn clear_default_keybind_cache_on_rest() {
    let dropped = DEFAULT_KEYBIND_CACHE
        .try_with(|cell| {
            let mut map = cell.try_borrow_mut().ok()?;
            (map.capacity() > 0).then(|| std::mem::take(&mut *map))
        })
        .ok()
        .flatten();
    drop(dropped);
}

fn cached_default_keybind(spec: &'static str) -> Option<Rc<Keybind>> {
    const CAP: usize = 512;
    let (kb, inserted) = DEFAULT_KEYBIND_CACHE
        .try_with(|cell| {
            {
                let map = cell.borrow();
                if let Some(kb) = map.get(spec) {
                    return Some((Rc::clone(kb), false));
                }
                if map.len() >= CAP {
                    return None;
                }
            }
            let kb = Rc::new(Keybind::new(spec));
            cell.borrow_mut().insert(spec, Rc::clone(&kb));
            Some((kb, true))
        })
        .ok()
        .flatten()?;
    if inserted {
        DEFAULT_KEYBIND_REST_HOOK
            .try_with(|registered| {
                if !registered.replace(true) {
                    rune::register_thread_rest_hook(clear_default_keybind_cache_on_rest);
                }
            })
            .ok();
    }
    Some(kb)
}

/// Runs `f` with the parsed default [`Keybind`] for `spec`, reusing a bounded per-thread
/// SipHash cache (512 entries, cleared on thread rest) without holding the `RefCell` borrow across `f`.
/// Specs beyond the cap fall back to uncached [`Keybind::new`].
pub(super) fn with_default_keybind<R>(spec: &'static str, f: impl FnOnce(&Keybind) -> R) -> R {
    match cached_default_keybind(spec) {
        Some(kb) => f(&kb),
        None => f(&Keybind::new(spec)),
    }
}

/// Every command Settings bound that has no row in the table, with its single-stroke keybind.
pub fn commands() -> Vec<(String, Arc<Keybind>)> {
    if FLAGS.load(Ordering::Acquire) & HAS_COMMANDS == 0 {
        return Vec::new();
    }
    let commands = {
        let state = STATE.read().unwrap_or_else(|e| e.into_inner());
        state.commands.clone()
    };
    commands.as_deref().map_or_else(Vec::new, |entries| entries.to_vec())
}

/// Full ordered [`KeyBindings`] Settings gave command `id` (table row or extra command), if any.
pub fn bindings(id: &str) -> Option<KeyBindings> {
    if FLAGS.load(Ordering::Acquire) & (HAS_TABLE | HAS_COMMANDS | HAS_CHORDS) == 0 {
        return None;
    }
    let state = STATE.read().unwrap_or_else(|e| e.into_inner());
    state.binding(id).cloned()
}

fn with_bindings_first<R>(id: &str, mask: u8, f: impl FnOnce(Option<&[Chord]>) -> R) -> R {
    if FLAGS.load(Ordering::Acquire) & mask != 0 {
        let state = STATE.read().unwrap_or_else(|e| e.into_inner());
        if let Some(kb) = state.binding(id) {
            let strokes = match kb.first() {
                Some(seq) => seq.chords(),
                None => &[],
            };
            return f(Some(strokes));
        }
    }
    f(None)
}

/// Runs `f` with the first saved stroke slice for table row `id`, if overridden, without cloning
/// [`KeyBindings`].
pub(super) fn with_table_first_strokes<R>(id: &str, f: impl FnOnce(Option<&[Chord]>) -> R) -> R {
    with_bindings_first(id, HAS_TABLE, f)
}

/// Runs `f` with the first saved stroke slice for command `id`, if overridden, without cloning
/// [`KeyBindings`].
pub(super) fn with_first_strokes<R>(id: &str, f: impl FnOnce(Option<&[Chord]>) -> R) -> R {
    with_bindings_first(id, HAS_TABLE | HAS_COMMANDS | HAS_CHORDS, f)
}

/// Shared authoritative [`Keymap`] of all multi-stroke (`len >= 2`) chord overrides, if any.
pub fn chords_keymap() -> Option<Arc<Keymap>> {
    if FLAGS.load(Ordering::Acquire) & HAS_CHORDS == 0 {
        return None;
    }
    let state = STATE.read().unwrap_or_else(|e| e.into_inner());
    state.chords.clone()
}

/// Whether Settings bound any multi-stroke chord.
pub fn has_chords() -> bool {
    FLAGS.load(Ordering::Acquire) & HAS_CHORDS != 0
}

/// Approximate heap bytes retained by active shortcut overrides (lock-safe via `try_read`).
pub fn estimated_bytes() -> usize {
    if FLAGS.load(Ordering::Acquire) == 0 {
        return 0;
    }
    let Ok(state) = STATE.try_read() else {
        return 0;
    };
    let commands = state.commands.as_deref().unwrap_or(&[]);
    let mut total = state
        .table
        .capacity()
        .saturating_mul(size_of::<Option<Arc<Keybind>>>())
        .saturating_add(commands.len().saturating_mul(size_of::<(String, Arc<Keybind>)>()))
        .saturating_add(state.bindings.capacity().saturating_mul(size_of::<(String, KeyBindings)>()));
    let table_binds = state.table.iter().filter(|kb| kb.is_some()).count();
    total = total.saturating_add(table_binds.saturating_mul(size_of::<Keybind>()));
    for (id, _) in commands {
        total = total.saturating_add(id.capacity()).saturating_add(size_of::<Keybind>());
    }
    for (id, kb) in &state.bindings {
        total = total.saturating_add(id.capacity());
        for seq in kb.sequences() {
            total = total.saturating_add(seq.chords().len().saturating_mul(size_of::<Chord>()));
        }
    }
    total = total
        .saturating_add(index_bytes(state.command_index.as_ref()))
        .saturating_add(index_bytes(state.binding_index.as_ref()));
    if state.chords.is_some() {
        total = total.saturating_add(size_of::<Keymap>());
    }
    total
}

/// The chord command `id`'s labels show: its keybind's first combo, when that is a multi-stroke
/// sequence.
pub fn first_chord(id: &str) -> Option<Vec<Chord>> {
    if FLAGS.load(Ordering::Acquire) & HAS_CHORDS == 0 {
        return None;
    }
    let state = STATE.read().unwrap_or_else(|e| e.into_inner());
    state
        .binding(id)?
        .first()
        .filter(|seq| seq.len() >= 2)
        .map(|seq| seq.chords().to_vec())
}
