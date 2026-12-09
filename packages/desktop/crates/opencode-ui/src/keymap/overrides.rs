//! Settings › Shortcuts' changes over the table (Desktop's `settings.v3.keybinds`): a command id
//! and the keybind it takes instead ("mod+shift+l", "none" for unbound). [`apply`] installs them
//! for every key handler: the table's commands through [`get`] (so `Bind::keybind`, its labels
//! and its matching follow), the session view's through its own override, and the palette's
//! commands that have no row here through [`command`].

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use rune::Keybind;

use super::sequence::{self, Bound};
use super::{Bind, all};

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

/// Active override generation installed by [`apply`].
///
/// Owns every parsed [`Keybind`] via [`Arc`] so replaced or cleared overrides are dropped once no
/// reader holds a reference to them.
struct Snapshot {
    /// The table's overrides, by `Bind` (empty when no overrides are installed).
    table: Vec<Option<Arc<Keybind>>>,
    /// Commands without a row in the table, by id.
    commands: Vec<(String, Arc<Keybind>)>,
    /// The chords (keybinds of several strokes) among the saved keybinds, by command id.
    chords: Vec<Bound>,
}

impl Snapshot {
    const fn empty() -> Self {
        Self { table: Vec::new(), commands: Vec::new(), chords: Vec::new() }
    }
}

/// Currently installed shortcut overrides.
static STATE: RwLock<Snapshot> = RwLock::new(Snapshot::empty());
/// Optional host callback invoked after [`apply`] installs new overrides (e.g. menu bar refresh).
static ON_CHANGED: RwLock<Option<fn()>> = RwLock::new(None);
/// Monotonic counter bumped whenever [`apply`] installs overrides, so regions and memos reading
/// `Bind::keycaps()` / `Bind::label()` can track shortcut changes.
static VERSION: AtomicU64 = AtomicU64::new(0);

/// Changes whenever [`apply`] installs new shortcut overrides.
pub fn version() -> u64 {
    VERSION.load(Ordering::Acquire)
}

struct ParsedSpec {
    // Single strokes only: a chord ("mod+k mod+c") answers through `sequence` instead.
    keybind: Arc<Keybind>,
    chords: Vec<(Vec<rune::Chord>, bool)>,
}

fn parse_spec<'a, 'c>(cache: &'c mut HashMap<&'a str, Option<ParsedSpec>>, spec: &'a str) -> Option<&'c ParsedSpec> {
    cache
        .entry(spec)
        .or_insert_with(|| {
            let parsed = sequence::parse(spec)?;
            Some(ParsedSpec { keybind: Arc::new(parsed.keybind), chords: parsed.chords })
        })
        .as_ref()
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

/// Clears any hook registered with [`set_on_changed`].
pub fn clear_on_changed() {
    *ON_CHANGED.write().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Installs `map` (command id to keybind) over the defaults and notifies any registered
/// [`set_on_changed`] host hook.
pub fn apply(map: &BTreeMap<String, String>) {
    let rows = all();
    // A row's change, else one saved under the id it had before. Nothing saved is rewritten, so an
    // older build still reads its own id.
    let saved = |id: &str| map.get(id).or_else(|| RENAMES.iter().find(|(_, now)| *now == id).and_then(|(old, _)| map.get(*old)));
    let mut parsed: HashMap<&str, Option<ParsedSpec>> = HashMap::new();
    let mut table = Vec::with_capacity(if map.is_empty() { 0 } else { rows.len() });
    let mut chords = Vec::new();
    if !map.is_empty() {
        for b in rows {
            let entry = saved(b.id).and_then(|spec| parse_spec(&mut parsed, spec.as_str()));
            table.push(entry.map(|e| Arc::clone(&e.keybind)));
            if let Some(entry) = entry {
                for (strokes, first) in &entry.chords {
                    chords.push(Bound { id: b.id.to_owned(), strokes: strokes.clone(), first: *first });
                }
            }
        }
    }
    // A command saved under its old id keeps that keybind under its new one, unless the new one is
    // saved too (a renamed row reads its old id above).
    let mut commands = Vec::new();
    for (id, spec) in map {
        if rows.iter().any(|b| b.id == id.as_str()) {
            continue;
        }
        let resolved = match RENAMES.iter().find(|(old, _)| *old == id.as_str()).map(|(_, now)| *now) {
            Some(now) if map.contains_key(now) || rows.iter().any(|b| b.id == now) => continue,
            Some(now) => now.to_owned(),
            None => id.clone(),
        };
        let Some(entry) = parse_spec(&mut parsed, spec.as_str()) else {
            continue;
        };
        for (strokes, first) in &entry.chords {
            chords.push(Bound { id: resolved.clone(), strokes: strokes.clone(), first: *first });
        }
        commands.push((resolved, Arc::clone(&entry.keybind)));
    }
    drop(parsed);
    let previous = {
        let mut state = STATE.write().unwrap_or_else(|e| e.into_inner());
        for b in rows {
            if let Some(v) = view_bind(b.bind) {
                let override_kb = table.get(b.bind as usize).and_then(Option::as_ref).map(Arc::clone);
                super::base::set_override(v, override_kb);
            }
        }
        let previous = std::mem::replace(&mut *state, Snapshot { table, commands, chords });
        VERSION.fetch_add(1, Ordering::Release);
        previous
    };
    drop(previous);
    let hook = *ON_CHANGED.read().unwrap_or_else(|e| e.into_inner());
    if let Some(on_changed) = hook {
        on_changed();
    }
}

/// The keybind Settings gave table row `b`, if it changed it.
pub fn get(b: Bind) -> Option<Arc<Keybind>> {
    STATE.read().unwrap_or_else(|e| e.into_inner()).table.get(b as usize)?.clone()
}

/// The keybind Settings gave command `id`, which has no row in the table.
pub fn command(id: &str) -> Option<Arc<Keybind>> {
    STATE.read().unwrap_or_else(|e| e.into_inner()).commands.iter().find(|(c, _)| c == id).map(|(_, k)| Arc::clone(k))
}

/// Every command Settings bound that has no row in the table, with its keybind.
pub fn commands() -> Vec<(String, Arc<Keybind>)> {
    STATE.read().unwrap_or_else(|e| e.into_inner()).commands.clone()
}

/// Every chord (a keybind of several strokes) Settings bound, table rows' and other commands'.
pub fn chords() -> Vec<Bound> {
    STATE.read().unwrap_or_else(|e| e.into_inner()).chords.clone()
}

/// Whether Settings bound any chord.
pub fn has_chords() -> bool {
    !STATE.read().unwrap_or_else(|e| e.into_inner()).chords.is_empty()
}

/// The chord command `id`'s labels show: its keybind's first combo, when that is a chord.
pub fn first_chord(id: &str) -> Option<Vec<rune::Chord>> {
    STATE.read().unwrap_or_else(|e| e.into_inner()).chords.iter().find(|b| b.first && b.id == id).map(|b| b.strokes.clone())
}

/// A spec as Settings saves it: `chord`'s canonical form ("mod+shift+l").
pub fn spec(chord: rune::Chord) -> String {
    chord.to_string()
}
