//! Live look-and-feel sliders: ⌃⌥⌘K, pick a region, drag a knob, and Copy puts the values on the
//! clipboard to paste back to an agent.

use rune::{El, KeyEvent, Tx};
use rune_knobs::{Group, Knob};

use crate::App;

#[allow(unused_imports)]
pub use session_view::dock::knobs::{ARRIVE, ARRIVE_SLIDE, FACE_IN, FACE_RISE, FADE_OUT, MORPH_BOUNCE, MORPH_CURVE, MORPH_DURATION, QUESTION_DOCK, QUESTION_MAX};
#[allow(unused_imports)]
pub use session_view::knobs::*;

#[allow(unused_imports)]
pub use opencode_feature_subagents::{CAPSULE_FILL, CAPSULE_RING};

/// The window's animation clock (Desktop's `motionGlobals.speed`): below 1 every animation runs
/// slower. The debug bar's SPEED cell steps it through 0.5x and 0.25x.
pub const SPEED: Knob = Knob::new("Speed", 0.25, 4.0, 1.0).step(0.05).about("Global animation speed");
/// Every animation at a quarter of its speed, on top of Speed (`motionGlobals.slow`).
pub const SLOW: Knob = Knob::choice("Slow motion (0.25x)", &["Off", "On"], 0).about("Run every animation at a quarter speed")
    .hints(&["Use the selected speed", "Slow the selected speed fourfold"]);

/// Per-window persistence state for `s.diag.knobs`: last synced `(cell_id, version)` so idle
/// frames do zero work, plus launch CLI overrides (`--knob`, `--preset`, `--table-look`) so
/// one-shot launch flags never leak to disk unless the user moves a knob off its CLI value.
#[derive(Default)]
pub(crate) struct SavedKnobs {
    synced: std::cell::Cell<(u32, u64)>,
    cli: Vec<(&'static str, &'static str, f32)>,
}

pub(crate) static SAVED_KNOBS: opencode_kernel::Slot<SavedKnobs> = opencode_kernel::Slot::new();

const STORAGE_KEY: &str = "knobs";

/// What the window's animation clock runs at, from Speed and Slow motion.
pub fn time_scale(s: &App) -> f32 {
    s.diag.knobs.get(&SPEED) * if s.diag.knobs.get(&SLOW) > 0.5 { 0.25 } else { 1.0 }
}

/// Every knob group in canonical panel order. Each group stays defined in the module it tunes;
/// listing them explicitly instead of using `rune_register` keeps the registry populated on
/// `wasm32` too, where `linkme` falls back to an empty slice.
const GROUPS: &[Group] = &[
    Group::new("Global", "window", &[SPEED, SLOW]),
    Group::new("Composer", "composer", &[CAPSULE_FILL, CAPSULE_RADIUS, CAPSULE_RING, JUMP_PLACE, COMPOSER_FADE]),
    session_view::knobs::CHROME,
    QUESTION_DOCK,
    TIMELINE_GROUP,
    TILES,
    TABLES,
    crate::disclosure::GROUP,
    WORKING,
    crate::terminal::TERMINAL_GROUP,
    crate::title_change::TITLE,
    crate::compaction::GROUP,
    crate::copied::GROUP,
    crate::popover::motion::GROUP,
    crate::stream_pace::GROUP,
    crate::todos::GROUP,
    crate::plugin_host::ui::titlebar_pill::GROUP,
    crate::location_missing::faces::GROUP,
    crate::quote::place::GROUP,
    session_view::knobs::EXPERIMENTS,
    session_view::experiments::GROUP,
    crate::icons::GROUP,
    crate::view::sidebar::PEEK_KNOBS,
    crate::view::sidebar::tab_groups::look::SIDE_TABS,
];

/// The knob groups the panel shows, in order. Each is defined in the module it tunes.
pub fn groups() -> &'static [Group] {
    GROUPS
}

fn persists_knob(group: &Group, knob: &Knob) -> bool {
    group.name != "Global" && knob.name != crate::terminal::TERM_FONT.name
}

fn synced_mark(s: &App) -> (u32, u64) {
    (rune::Tracked::id(&s.diag.knobs), rune::Tracked::version(&s.diag.knobs))
}

fn stored_value(knobs: &rune_knobs::Knobs, knob: &Knob) -> f32 {
    if cfg!(feature = "knobs") {
        knobs.get(knob)
    } else {
        knobs.values.get(knob.name).copied().unwrap_or(knob.default)
    }
}

fn note_cli_override(s: &mut App, group: &Group, knob: &Knob) {
    if !persists_knob(group, knob) {
        return;
    }
    let knobs = rune::Tracked::untracked(&s.diag.knobs);
    let val = stored_value(knobs, knob);
    let cli = &mut s.kernel.slots.get_mut(&SAVED_KNOBS).cli;
    if let Some(entry) = cli.iter_mut().find(|(g, k, _)| *g == group.name && *k == knob.name) {
        entry.2 = val;
    } else {
        cli.push((group.name, knob.name, val));
    }
}

fn set_cli_knob(s: &mut App, group: &Group, knob: &Knob, value: f32) {
    s.diag.knobs.set(knob, value);
    note_cli_override(s, group, knob);
}

/// Restores saved non-default ⌃⌥⌘K knob overrides from `rune.dev` (`knobs`) on live launches.
pub fn restore(s: &mut App) {
    if let Some(serde_json::Value::Object(map)) = crate::storage::json(crate::storage::DEV, STORAGE_KEY) {
        for g in groups() {
            for knob in g.knobs {
                if persists_knob(g, knob)
                    && let Some(v) = map.get(knob.name).and_then(serde_json::Value::as_f64)
                {
                    s.diag.knobs.set(knob, v as f32);
                }
            }
        }
    }
    mark_synced(s);
}

/// Marks the current `s.diag.knobs` version as synced so startup CLI overrides apply only to
/// this run without overwriting saved overrides on disk.
pub fn mark_synced(s: &App) {
    s.kernel.slots.untracked(&SAVED_KNOBS).synced.set(synced_mark(s));
}

/// Saves non-default ⌃⌥⌘K knob overrides to `rune.dev` (`knobs`) when `s.diag.knobs` changes,
/// skipping any knob still at its launch CLI override (`--knob`, `--preset`, `--table-look`).
/// `Reset` (returning knobs to defaults) deletes the stored entry cleanly.
pub fn persist(s: &App) {
    let mark = synced_mark(s);
    let saved = s.kernel.slots.untracked(&SAVED_KNOBS);
    if saved.synced.get() == mark {
        return;
    }
    saved.synced.set(mark);
    let knobs = rune::Tracked::untracked(&s.diag.knobs);
    let mut out = serde_json::Map::new();
    for g in groups() {
        for knob in g.knobs {
            if !persists_knob(g, knob) {
                continue;
            }
            let v = stored_value(knobs, knob);
            if !v.is_finite()
                || (v - knob.default).abs() <= 1e-4
                || saved
                    .cli
                    .iter()
                    .any(|(cg, ck, cv)| *cg == g.name && *ck == knob.name && (v - *cv).abs() <= 1e-4)
            {
                continue;
            }
            if let Some(num) = serde_json::Number::from_f64(f64::from(v)) {
                out.insert(knob.name.to_owned(), serde_json::Value::Number(num));
            }
        }
    }
    if out.is_empty() {
        crate::storage::delete(crate::storage::DEV, STORAGE_KEY);
    } else {
        crate::storage::set_json(crate::storage::DEV, STORAGE_KEY, &serde_json::Value::Object(out));
    }
}

/// Applies `--table-look <name>` at launch without persisting the one-shot CLI choice.
pub fn apply_table_look(s: &mut App, name: &str) {
    use opencode_ui::readability::TableLook;
    let idx = match TableLook::parse(name) {
        TableLook::Flat => 0.0,
        TableLook::ConsoleV2 => 1.0,
        TableLook::TonalTray => 2.0,
        TableLook::Hairline => 3.0,
        TableLook::LegacyTray => {
            opencode_ui::readability::set_default_table_look(TableLook::LegacyTray);
            return;
        }
    };
    set_cli_knob(s, &TABLES, &TABLE_SURFACE, idx);
}

/// Applies a Question dock preset by name (`--preset` on the command line); "Desktop" is
/// the defaults.
pub fn apply_preset(s: &mut App, name: &str) {
    let Some(g) = groups().iter().find(|g| g.name == "Question dock") else { return };
    let name = if name.eq_ignore_ascii_case("desktop") { "Default" } else { name };
    if s.diag.knobs.preset(g, name).is_none() {
        return;
    }
    s.diag.knobs.apply(g, name);
    for knob in g.knobs {
        note_cli_override(s, g, knob);
    }
}

/// Sets one knob from `--knob <name>=<value>`: `name` is its key (`Sources`) or its panel label,
/// `value` a choice's label (`On`) or a number. An unknown knob or value changes nothing.
pub fn apply_arg(s: &mut App, pair: &str) {
    let Some((name, value)) = pair.split_once('=') else { return };
    let found = groups()
        .iter()
        .flat_map(|g| g.knobs.iter().map(move |k| (g, k)))
        .find(|(_, k)| k.name.eq_ignore_ascii_case(name) || k.label.eq_ignore_ascii_case(name));
    let Some((group, knob)) = found else { return };
    let v = knob
        .labels
        .iter()
        .position(|l| l.eq_ignore_ascii_case(value))
        .map(|i| i as f32)
        .or_else(|| value.parse::<f32>().ok().filter(|x| x.is_finite()));
    if let Some(v) = v {
        set_cli_knob(s, group, knob, v);
    }
}

/// Toggles the ⌃⌥⌘K tuning layer when built with the `knobs` feature.
pub fn toggle(s: &mut App, tx: &mut Tx) -> bool {
    if !cfg!(feature = "knobs") {
        return false;
    }
    s.diag.knobs.toggle();
    tx.instant();
    true
}

/// Closes an open knobs dropdown/picker menu first, then the tuning layer itself, on unmodified
/// `Escape`.
pub fn escape(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !cfg!(feature = "knobs")
        || ev.key != rune::Key::Escape
        || !s.diag.knobs.open
        || ev.mods.cmd
        || ev.mods.alt
        || ev.mods.ctrl
        || ev.mods.shift
    {
        return false;
    }
    if !rune_knobs::key(&mut s.diag.knobs, ev) {
        return false;
    }
    tx.instant();
    true
}

/// ⌃⌥⌘K (`Ctrl+Alt+Shift+K` on Windows and Linux) toggles the layer; Esc closes an open knobs
/// menu first, then the layer.
pub fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !cfg!(feature = "knobs") {
        return false;
    }
    if crate::keymap::Bind::Knobs.matches_tx(ev, tx) {
        return toggle(s, tx);
    }
    escape(s, ev, tx)
}

pub fn layer(s: &App, dark: bool) -> El {
    let style = if dark { rune_knobs::Style::dark() } else { rune_knobs::Style::light() };
    rune_knobs::layer(&s.diag.knobs, groups(), style, |s: &mut App| &mut s.diag.knobs)
}
