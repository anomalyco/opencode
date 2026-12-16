//! Live look-and-feel sliders: ⌥⇧⌘K, pick a region, drag a knob, and Copy puts the values on the
//! clipboard to paste back to an agent.

use rune::{El, KeyEvent, Tx};
use rune_knobs::{Group, Knob};

use crate::App;
use crate::settings::pages::experimental;
use crate::settings::preferences::{
    ChoiceControl, ChoiceCurrent, PreferenceControl, PreferenceRow, SwitchControl, SwitchWrite,
};
use crate::settings::{Choice as _, Organize, Settings};

/// The panel's knobs as agents read and move them (`knobs_list`, `knobs_set`, `knobs_reset`).
#[cfg(feature = "knobs")]
pub(crate) mod agent;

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

// ---- Settings › Experimental live mirrors -----------------------------------------------------
// Single source of truth stays in `Settings` (`settings.json`), derived from
// `experimental::PREFERENCES` plus the host developer `Rewind` row. These knobs are skipped by
// `persists_knob` and kept in two-way sync via `sync` when `Tracked::version` changes.

const EXPERIMENTAL_GROUP: &str = "Experimental";
const ON_OFF: &[&str] = &["Off", "On"];
const ORGANIZE_LABELS: &[&str] = &["One list", "Customize", "Recent", "Consolidated"];
const ORGANIZE_LABELS_BASIC: &[&str] = &["One list", "Customize"];

const fn exp_switch(name: &'static str, about: &'static str) -> Knob {
    Knob::choice(name, ON_OFF, 0).about(about).hints(ON_OFF)
}

const EXP_REWIND: Knob = exp_switch("Rewind", "Record the last minute for glitch rewind");

const MIRRORED_LEN: usize = experimental::PREFERENCES.len() + 1;
const UNDO_STACK_CAP: usize = 100;
const _: () = assert!(MIRRORED_LEN <= 64);

struct Mirror {
    knob: Knob,
    /// `None` for the host developer `Rewind` row (`record_glitches`), outside `PREFERENCES`.
    row: Option<&'static PreferenceRow>,
}

const fn bool_f32(on: bool) -> f32 { if on { 1.0 } else { 0.0 } }
fn is_on(v: f32) -> bool { v > 0.5 }

fn resolve_organize(v: f32) -> Option<Organize> {
    let opts = Organize::options();
    opts.get((v.round().max(0.0) as usize).min(opts.len().saturating_sub(1))).copied()
}

fn read_pref(row: &PreferenceRow, st: &Settings) -> f32 {
    match row.control {
        PreferenceControl::Switch(sw) => bool_f32((sw.get)(st)),
        PreferenceControl::Choice(ChoiceControl { current: ChoiceCurrent::Static(get), .. })
            if row.key.target == "settings-sidebar-organize" =>
        {
            Organize::options().iter().position(|o| o.name() == get(st)).unwrap_or(0) as f32
        }
        PreferenceControl::Choice(_) => 0.0,
    }
}

fn pref_knob(row: &PreferenceRow) -> Knob {
    match row.key.target {
        "settings-new-navigation" => exp_switch("New navigation", "Tabs or one customizable sessions list"),
        "settings-tab-groups" => exp_switch("Tab groups", "Group session tabs in vertical sidebar"),
        "settings-sidebar-sections" => exp_switch("Sidebar sections", "Multi-select side tabs into collapsible headers"),
        "settings-sidebar-organize" => {
            let labels = if Organize::options().len() > 2 { ORGANIZE_LABELS } else { ORGANIZE_LABELS_BASIC };
            Knob::choice("Organize vertical sidebar", labels, 0)
                .label("Vertical sidebar")
                .about("How side tabs organize sessions")
                .hints(labels)
        }
        "settings-question-composer" => exp_switch("New question UI", "Answer questions inline inside the composer"),
        "settings-new-code-mode-timeline" => exp_switch("New Code Mode timeline", "Flatten Code Mode scripts into timeline rows"),
        "settings-transcript-media" => exp_switch("Media in the timeline", "Show the images, video and audio a reply names"),
        "settings-timeline-tiles" => exp_switch("Timeline icon tiles", "Show 22 pt outline timeline icon tiles"),
        "settings-readability" => exp_switch("High-readability timeline", "Narrower prose measure and tuned typography"),
        "settings-snooze-tabs" => exp_switch("Snooze tabs", "Temporarily hide tabs from their menu"),
        "settings-sources" => SOURCES_ENABLED,
        #[cfg(target_os = "macos")]
        "settings-styled-menus" => exp_switch("Styled menus", "Draw themed menus instead of native macOS"),
        _ => exp_switch(row.title_text(), ""),
    }
}

fn write_new_nav_cli(s: &mut App, enable: bool) {
    if enable && !s.settings.new_navigation.seeded {
        s.settings.new_navigation = crate::settings::new_navigation::seed(
            s.settings.tab_layout,
            s.settings.sidebar_organize,
            s.settings.navigation,
            s.settings.tab_grouping,
            &s.settings.new_navigation,
        );
    } else {
        s.settings.new_navigation.enabled = enable;
    }
    *s.layout = crate::layout_state::Shell::at_rest(s.settings.effective_tab_layout());
}

impl Mirror {
    fn is_visible(&self, s: &App) -> bool {
        self.row.is_none_or(|row| row.is_visible(s))
    }

    fn read(&self, st: &Settings) -> f32 {
        self.row.map_or_else(|| bool_f32(st.record_glitches), |row| read_pref(row, st))
    }

    fn write(&self, s: &mut App, v: f32, tx: &mut Tx) {
        let Some(row) = self.row else {
            return s.change_settings(|x| x.record_glitches = is_on(v));
        };
        match row.control {
            PreferenceControl::Switch(sw) => match sw.set {
                SwitchWrite::Setting(write) => s.change_settings(|x| write(x, is_on(v))),
                SwitchWrite::Host(write) => write(s, is_on(v)),
                SwitchWrite::HostTx(write) => write(s, is_on(v), tx),
            },
            PreferenceControl::Choice(ch) if row.key.target == "settings-sidebar-organize" => {
                if let Some(opt) = resolve_organize(v) {
                    ch.set.apply(s, opt.name(), tx);
                }
            }
            PreferenceControl::Choice(_) => {}
        }
    }

    fn write_cli(&self, s: &mut App, v: f32) {
        let Some(row) = self.row else {
            s.settings.record_glitches = is_on(v);
            return;
        };
        match row.control {
            PreferenceControl::Switch(SwitchControl { set: SwitchWrite::Setting(write), .. }) => write(&mut s.settings, is_on(v)),
            PreferenceControl::Switch(_) if row.key.target == "settings-new-navigation" => write_new_nav_cli(s, is_on(v)),
            PreferenceControl::Choice(_) if row.key.target == "settings-sidebar-organize" => {
                if let Some(opt) = resolve_organize(v) {
                    s.settings.sidebar_organize = opt;
                    *s.layout = crate::layout_state::Shell::at_rest(s.settings.effective_tab_layout());
                }
            }
            _ => {}
        }
    }
}

/// Mirror descriptors in `experimental::PREFERENCES` order (`New navigation` precedes legacy
/// sidebar rows so disabling it unlocks them within the same tick), followed by `Rewind`.
fn mirrors() -> &'static [Mirror] {
    static ALL: std::sync::OnceLock<Vec<Mirror>> = std::sync::OnceLock::new();
    ALL.get_or_init(|| {
        let defaults = Settings::default();
        let mut out = Vec::with_capacity(MIRRORED_LEN);
        for row in experimental::PREFERENCES {
            let mut knob = pref_knob(row);
            knob.default = read_pref(row, &defaults);
            out.push(Mirror { knob, row: Some(row) });
        }
        let mut rewind = EXP_REWIND;
        rewind.default = bool_f32(defaults.record_glitches);
        out.push(Mirror { knob: rewind, row: None });
        out
    })
}

fn find_mirror(name: &str) -> Option<&'static Mirror> {
    mirrors().iter().find(|m| m.knob.name == name)
}

fn other_knobs_hash(knobs: &rune_knobs::Knobs) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for (name, val) in &knobs.values {
        if name != SOURCES_ICONS.name && find_mirror(name).is_none() {
            name.hash(&mut h);
            (if *val == 0.0 { 0u32 } else { val.to_bits() }).hash(&mut h);
        }
    }
    h.finish()
}

fn experimental_group(legacy: bool) -> Group {
    let mut list = Vec::with_capacity(MIRRORED_LEN + 1);
    for m in mirrors() {
        let include = match m.row.map(|r| r.key.target) {
            Some("settings-new-navigation") => crate::settings::new_navigation::available(),
            Some("settings-tab-groups" | "settings-sidebar-sections" | "settings-sidebar-organize") => legacy,
            Some("settings-question-composer") => crate::settings::question_composer_available(),
            _ => true,
        };
        if include {
            list.push(m.knob);
        }
    }
    // Keep `session_view::knobs::SOURCES_ICONS` in the Experimental group beside the mirrored Sources toggle.
    list.push(SOURCES_ICONS);
    Group::new(EXPERIMENTAL_GROUP, "window", Box::leak(list.into_boxed_slice()))
}

/// Per-window persistence and settings-mirror state for `s.diag.knobs`: last synced
/// `(cell_id, version)` stamps so idle frames do zero work, cross-group Undo guards, and launch
/// CLI overrides (`--knob`, `--preset`, `--table-look`) so one-shot launch flags never leak to
/// disk unless the user moves a knob off its CLI value.
#[derive(Default)]
pub(crate) struct SavedKnobs {
    synced: std::cell::Cell<(u64, u64)>,
    mirror_knobs: std::cell::Cell<(u64, u64)>,
    mirror_settings: std::cell::Cell<(u64, u64)>,
    mirrored: std::cell::Cell<Option<[f32; MIRRORED_LEN]>>,
    other_hash: std::cell::Cell<u64>,
    undo_allow: std::cell::RefCell<Vec<([f32; MIRRORED_LEN], u64)>>,
    cli: Vec<(&'static str, &'static str, f32)>,
}

pub(crate) static SAVED_KNOBS: opencode_kernel::Slot<SavedKnobs> = opencode_kernel::Slot::new();

const STORAGE_KEY: &str = "knobs";

/// What the window's animation clock runs at, from Speed and Slow motion.
pub fn time_scale(s: &App) -> f32 {
    s.diag.knobs.get(&SPEED) * if s.diag.knobs.get(&SLOW) > 0.5 { 0.25 } else { 1.0 }
}

const TABLES_GROUP: Group =
    Group::new("Tables", "timeline", &[TABLE_SURFACE, TABLE_WIDTH]).under(EXPERIMENTAL_GROUP);
const TILES_GROUP: Group =
    Group::new("Tiles", "timeline", &[TILE_STYLE, TILE_RUNNING]).under(EXPERIMENTAL_GROUP);

/// Every knob group in canonical panel order. Listing them explicitly instead of using
/// `rune_register` keeps the registry populated on `wasm32` too, where `linkme` falls back to an
/// empty slice.
const GROUPS: &[Group] = &[
    Group::new("Global", "window", &[SPEED, SLOW]),
    session_view::jump::GROUP,
    session_view::knobs::CHROME,
    TABLES_GROUP,
    TILES_GROUP,
    session_view::media::knobs::GROUP,
    crate::view::tab_preview::TAB_PREVIEW_KNOBS,
];

fn build_groups(legacy_sidebar: bool) -> Vec<Group> {
    let mut all = Vec::with_capacity(GROUPS.len() + 1);
    all.push(GROUPS[0]);
    all.push(experimental_group(legacy_sidebar));
    all.extend_from_slice(&GROUPS[1..]);
    all
}

/// The knob groups the panel shows, in order. Each is defined in the module it tunes.
pub fn groups() -> &'static [Group] {
    static ALL: std::sync::OnceLock<Vec<Group>> = std::sync::OnceLock::new();
    ALL.get_or_init(|| build_groups(true))
}

/// Active knob groups for `s`: hides legacy sidebar experiments while `New navigation` is on,
/// matching `Settings › Experimental`.
fn visible_groups(s: &App) -> &'static [Group] {
    if !s.settings.new_navigation_enabled() {
        return groups();
    }
    static NEW_NAV: std::sync::OnceLock<Vec<Group>> = std::sync::OnceLock::new();
    NEW_NAV.get_or_init(|| build_groups(false))
}

fn persists_knob(group: &Group, knob: &Knob) -> bool {
    group.name != "Global"
        && knob.name != crate::view::tab_preview::TAB_PREVIEW_SURFACE.name
        && find_mirror(knob.name).is_none()
}

fn synced_mark(s: &App) -> (u64, u64) {
    (rune::Tracked::id(&s.diag.knobs), rune::Tracked::version(&s.diag.knobs))
}

fn settings_mark(s: &App) -> (u64, u64) {
    (rune::Tracked::id(&s.settings), rune::Tracked::version(&s.settings))
}

fn read_mirrored(st: &Settings) -> [f32; MIRRORED_LEN] {
    let list = mirrors();
    std::array::from_fn(|i| list[i].read(st))
}

fn mirror_set(s: &mut App, knob: &Knob, want: f32) -> bool {
    let want = want.clamp(knob.min, knob.max);
    if (rune::Tracked::untracked(&s.diag.knobs).get(knob) - want).abs() <= 1e-4 {
        return false;
    }
    if (want - knob.default).abs() <= 1e-4 {
        s.diag.knobs.values.remove(knob.name);
    } else {
        s.diag.knobs.set(knob, want);
    }
    true
}

/// Copies `Settings › Experimental` values into `s.diag.knobs` without touching disk.
pub fn pull_settings(s: &mut App) -> bool {
    if !cfg!(feature = "knobs") {
        return false;
    }
    let vals = read_mirrored(rune::Tracked::untracked(&s.settings));
    let mut changed = false;
    for (entry, val) in mirrors().iter().zip(vals) {
        if mirror_set(s, &entry.knob, val) {
            changed = true;
        }
    }
    changed
}

fn mark_mirror_synced(s: &App) {
    if !cfg!(feature = "knobs") {
        return;
    }
    let knobs = rune::Tracked::untracked(&s.diag.knobs);
    let saved = s.kernel.slots.untracked(&SAVED_KNOBS);
    saved.mirror_knobs.set(synced_mark(s));
    saved.mirror_settings.set(settings_mark(s));
    saved.mirrored.set(Some(read_mirrored(rune::Tracked::untracked(&s.settings))));
    saved.other_hash.set(other_knobs_hash(knobs));
    saved.undo_allow.borrow_mut().clear();
}

/// Restores mirrored `Settings › Experimental` keys from `s.settings` and updates mirror tracking
/// without advancing `saved.synced`, so non-mirrored knob edits (e.g. from the playground side
/// column) still persist.
pub fn reseed_mirrors(s: &mut App) -> bool {
    if !cfg!(feature = "knobs") {
        return false;
    }
    let changed = pull_settings(s);
    mark_mirror_synced(s);
    changed
}

/// Two-way sync between the `Experimental` knob group and `s.settings`. Zero idle-frame cost:
/// returns immediately when neither `s.diag.knobs` nor `s.settings` changed version.
pub fn sync(s: &mut App, tx: &mut Tx) -> bool {
    if !cfg!(feature = "knobs") {
        return false;
    }
    let km = synced_mark(s);
    let sm = settings_mark(s);
    let saved = s.kernel.slots.untracked(&SAVED_KNOBS);
    let Some(mut prev) = saved.mirrored.get() else {
        return reseed_mirrors(s);
    };
    if saved.mirror_knobs.get().0 != km.0 {
        return reseed_mirrors(s);
    }
    let knobs_dirty = saved.mirror_knobs.get() != km;
    let settings_dirty = saved.mirror_settings.get() != sm;
    if !knobs_dirty && !settings_dirty {
        return false;
    }

    let (in_experimental, can_undo, can_redo, cur_other_hash) = {
        let k = rune::Tracked::untracked(&s.diag.knobs);
        (
            k.open && !k.picking && k.group.as_deref() == Some(EXPERIMENTAL_GROUP),
            k.can_undo(),
            k.can_redo(),
            if knobs_dirty { other_knobs_hash(k) } else { saved.other_hash.get() },
        )
    };
    let other_group_moved = knobs_dirty && cur_other_hash != saved.other_hash.get();
    // `Knobs::undo` always leaves `can_redo() == true`, whereas forward edits (`change`, `step`,
    // `reset`, `random`, `apply`, drag) call `checkpoint()` and clear `redo`.
    let is_undo = knobs_dirty && can_redo;
    let before_loop_prev = prev;
    let undo_top = (is_undo && !other_group_moved)
        .then(|| saved.undo_allow.borrow().last().copied())
        .flatten();

    let mut changed = false;
    let persist_was_clean = saved.synced.get() == km;
    let mut st_moved_mask = 0u64;
    let mut frame_mask = 0u64;
    let mut any_k_moved = false;
    let mut any_undo_matched = false;

    for (i, entry) in mirrors().iter().enumerate() {
        let st_val = entry.read(rune::Tracked::untracked(&s.settings));
        let k_val = rune::Tracked::untracked(&s.diag.knobs).get(&entry.knob);
        let st_moved = settings_dirty && (st_val - prev[i]).abs() > 1e-4;
        let k_moved = knobs_dirty && (k_val - prev[i]).abs() > 1e-4;

        if st_moved {
            if mirror_set(s, &entry.knob, st_val) {
                changed = true;
            }
            st_moved_mask |= 1u64 << i;
            prev[i] = st_val;
        } else if k_moved {
            any_k_moved = true;
            let bit = 1u64 << i;
            let matches_top = undo_top
                .is_some_and(|(snap, mask)| (mask & bit) != 0 && (k_val - snap[i]).abs() <= 1e-4);
            any_undo_matched |= matches_top;
            let allowed = in_experimental && !other_group_moved && (!is_undo || matches_top);
            if allowed && entry.is_visible(s) {
                entry.write(s, k_val, tx);
                let after = entry.read(rune::Tracked::untracked(&s.settings));
                if (after - k_val).abs() > 1e-4 {
                    mirror_set(s, &entry.knob, after);
                }
                if !is_undo {
                    frame_mask |= bit;
                }
                prev[i] = after;
                changed = true;
            } else {
                if is_undo && !other_group_moved && matches_top {
                    st_moved_mask |= bit;
                }
                if mirror_set(s, &entry.knob, st_val) {
                    changed = true;
                }
                prev[i] = st_val;
            }
        }
    }

    let final_km = synced_mark(s);
    let final_sm = settings_mark(s);
    let saved = s.kernel.slots.untracked(&SAVED_KNOBS);
    saved.mirror_knobs.set(final_km);
    saved.mirror_settings.set(final_sm);
    saved.mirrored.set(Some(prev));
    saved.other_hash.set(cur_other_hash);
    {
        let mut stack = saved.undo_allow.borrow_mut();
        if !can_undo {
            stack.clear();
        } else {
            if is_undo && !other_group_moved && any_undo_matched {
                stack.pop();
            }
            if st_moved_mask != 0 {
                for (_, mask) in stack.iter_mut() {
                    *mask &= !st_moved_mask;
                }
                stack.retain(|(_, mask)| *mask != 0);
            }
            if !is_undo && in_experimental && !other_group_moved {
                let mask = frame_mask & !st_moved_mask;
                if mask != 0 {
                    if stack.len() >= UNDO_STACK_CAP {
                        stack.remove(0);
                    }
                    stack.push((before_loop_prev, mask));
                }
            }
        }
    }
    if persist_was_clean && !any_k_moved {
        saved.synced.set(final_km);
    }
    changed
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
    if let Some(entry) = find_mirror(knob.name) {
        if cfg!(feature = "knobs") && entry.is_visible(s) {
            entry.write_cli(s, value);
            let after = entry.read(rune::Tracked::untracked(&s.settings));
            mirror_set(s, &entry.knob, after);
        }
        return;
    }
    s.diag.knobs.set(knob, value);
    note_cli_override(s, group, knob);
}

/// Restores saved non-default ⌥⇧⌘K knob overrides from `rune.dev` (`knobs`) on live launches.
/// Out-of-range choice indices (such as options pruned after a bakeoff) stay at `knob.default`
/// instead of clamping to the last surviving option.
pub fn restore(s: &mut App) {
    if let Some(serde_json::Value::Object(mut map)) = crate::storage::json(crate::storage::DEV, STORAGE_KEY) {
        let legacy_sources = map.remove(SOURCES_ENABLED.name);
        if let Some(raw) = &legacy_sources
            && s.settings.sources.is_none()
            && let Some(v) = raw.as_f64().map(|v| v as f32)
            && v.is_finite()
            && (SOURCES_ENABLED.min..=SOURCES_ENABLED.max).contains(&v)
        {
            s.change_settings(|x| x.sources = Some(is_on(v)));
        }
        for g in groups() {
            for knob in g.knobs {
                if persists_knob(g, knob)
                    && let Some(v) = map.get(knob.name).and_then(serde_json::Value::as_f64)
                {
                    let v = v as f32;
                    if !v.is_finite()
                        || (!knob.labels.is_empty() && !(knob.min..=knob.max).contains(&v))
                    {
                        continue;
                    }
                    s.diag.knobs.set(knob, v);
                }
            }
        }
        if legacy_sources.is_some() {
            if map.is_empty() {
                crate::storage::delete(crate::storage::DEV, STORAGE_KEY);
            } else {
                crate::storage::set_json_owned(crate::storage::DEV, STORAGE_KEY, serde_json::Value::Object(map));
            }
        }
    }
    mark_synced(s);
}

/// Marks the current `s.diag.knobs` and `s.settings` versions as synced so startup CLI overrides
/// apply only to this run without overwriting saved overrides on disk.
pub fn mark_synced(s: &App) {
    s.kernel.slots.untracked(&SAVED_KNOBS).synced.set(synced_mark(s));
    mark_mirror_synced(s);
}

/// Saves non-default ⌥⇧⌘K knob overrides to `rune.dev` (`knobs`) when `s.diag.knobs` changes,
/// skipping Settings-mirrored experimental knobs and any knob still at its launch CLI override
/// (`--knob`, `--preset`, `--table-look`). `Reset` (returning knobs to defaults) deletes the
/// stored entry cleanly.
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
        crate::storage::set_json_owned(crate::storage::DEV, STORAGE_KEY, serde_json::Value::Object(out));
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
    set_cli_knob(s, &TABLES_GROUP, &TABLE_SURFACE, idx);
}

/// Applies a preset by name (`--preset` on the command line) when an active group declares one.
pub fn apply_preset(s: &mut App, name: &str) {
    let name = if name.eq_ignore_ascii_case("desktop") { "Default" } else { name };
    let Some(g) = groups().iter().find(|g| !g.presets.is_empty() && s.diag.knobs.preset(g, name).is_some()) else {
        return;
    };
    s.diag.knobs.apply(g, name);
    for knob in g.knobs {
        note_cli_override(s, g, knob);
    }
}

/// A knob one of the stories declares for its own stage, which the panel doesn't hold.
#[cfg(any(not(target_arch = "wasm32"), feature = "web-preview"))]
fn story_knob(name: &str) -> Option<(&'static Group, &'static Knob)> {
    let matches_name = |k: &Knob| k.name.eq_ignore_ascii_case(name) || k.label.eq_ignore_ascii_case(name);
    crate::stories::scenes_needed().then(|| {
        crate::stories::stories()
            .iter()
            .flat_map(|st| st.knobs)
            .flat_map(|g| g.knobs.iter().map(move |k| (g, k)))
            .find(|(_, k)| matches_name(k))
    })?
}

/// The browser playground is opened on a story, never from the command line.
#[cfg(all(target_arch = "wasm32", not(feature = "web-preview")))]
fn story_knob(_: &str) -> Option<(&'static Group, &'static Knob)> {
    None
}

/// Sets one knob from `--knob <name>=<value>`: `name` is its key (`Sources`) or its panel label,
/// `value` a choice's label (`On`) or a number. An unknown knob or value changes nothing.
pub fn apply_arg(s: &mut App, pair: &str) {
    let Some((name, value)) = pair.split_once('=') else { return };
    let matches_name = |k: &Knob| k.name.eq_ignore_ascii_case(name) || k.label.eq_ignore_ascii_case(name);
    let found = groups()
        .iter()
        .flat_map(|g| g.knobs.iter().map(move |k| (g, k)))
        .find(|(_, k)| matches_name(k))
        .or_else(|| story_knob(name));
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

/// Toggles the ⌥⇧⌘K tuning layer when built with the `knobs` feature.
pub fn toggle(s: &mut App, tx: &mut Tx) -> bool {
    if !cfg!(feature = "knobs") {
        return false;
    }
    sync(s, tx);
    s.diag.knobs.toggle();
    tx.instant();
    true
}

fn plain_escape(ev: &KeyEvent) -> bool {
    ev.key == rune::Key::Escape && ev.mods == rune::Mods::default()
}

/// What an open tuning layer takes besides its own panel: unmodified `Escape` closes an open
/// knobs menu first, then the layer, and `⌃⌥[` / `⌃⌥]` (`Ctrl+Alt+Shift+[` /
/// `Ctrl+Alt+Shift+]` on Windows and Linux) cycles through visible groups. Focused inputs own
/// their keys, so they call this too.
pub fn open_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !cfg!(feature = "knobs") || !s.diag.knobs.open {
        return false;
    }
    // `rune_knobs::key` closes the menu or the layer; its slide motion is not wanted here.
    if plain_escape(ev) {
        if !rune_knobs::key(&mut s.diag.knobs, ev) {
            return false;
        }
        tx.instant();
        return true;
    }
    if !(ev.mods.ctrl || ev.mods.cmd) || !ev.mods.alt || tx.key_modifier_state().alt_graph() {
        return false;
    }
    // A focused host input's IME composition owns these chords: `[` and `]` are text there.
    if (s.composer.focused && s.composer.is_composing())
        || (s.search.focused && s.search.is_composing())
    {
        return false;
    }
    static KEYBINDS: std::sync::OnceLock<(rune::Keybind, rune::Keybind, rune::Keybind)> =
        std::sync::OnceLock::new();
    let (prev, next, toggle) = KEYBINDS.get_or_init(|| {
        (rune_knobs::prev_group_keybind(), rune_knobs::next_group_keybind(), rune_knobs::keybind())
    });
    if toggle.matches_tx(ev, tx) || !(prev.matches_tx(ev, tx) || next.matches_tx(ev, tx)) {
        return false;
    }
    let groups = visible_groups(s);
    rune_knobs::key_groups(&mut s.diag.knobs, groups, ev, tx)
}

/// ⌥⇧⌘K (`Ctrl+Alt+Shift+K` on Windows and Linux) toggles the layer; while open it also takes
/// the keys [`open_key`] handles.
pub fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !cfg!(feature = "knobs") {
        return false;
    }
    if !tx.key_modifier_state().alt_graph() && crate::keymap::Bind::Knobs.matches_tx(ev, tx) {
        return toggle(s, tx);
    }
    open_key(s, ev, tx)
}

pub fn layer(s: &App, dark: bool) -> El {
    if !cfg!(feature = "knobs") {
        return rune::el().key("knobs-layer");
    }
    let style = if dark { rune_knobs::Style::dark() } else { rune_knobs::Style::light() };
    let groups = if s.diag.knobs.open { visible_groups(s) } else { &[] };
    rune_knobs::layer(&s.diag.knobs, groups, style, |s: &mut App| &mut s.diag.knobs)
}

