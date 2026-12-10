//! The ⌥⇧⌘K knobs for agents: `knobs_list`, `knobs_set` and `knobs_reset` read and move the
//! same `s.diag.knobs` the panel edits. An Experimental knob is a mirror of `Settings`, so a
//! change writes through its Settings row and reads the value back exactly as the panel's `sync`
//! does after a click, then overrides are saved and the window repaints the way a drag leaves it.

use rune::Tx;
use rune_knobs::{Group, Knob};
use serde_json::{Value, json};

use super::{
    EXPERIMENTAL_GROUP, find_mirror, groups, mirror_set, persist, pull_settings, reseed_mirrors,
    visible_groups,
};
use crate::App;

/// What a knob takes, from its labels and range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Number,
    Bool,
    Choice,
}

fn kind(knob: &Knob) -> Kind {
    match knob.labels {
        ["Off", "On"] => Kind::Bool,
        [] => Kind::Number,
        _ => Kind::Choice,
    }
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Number => "number",
            Kind::Bool => "bool",
            Kind::Choice => "choice",
        }
    }
}

/// A number as JSON, without the float noise a slider's f32 carries.
fn number(value: f32) -> Value {
    let rounded = (f64::from(value) * 10_000.0).round() / 10_000.0;
    serde_json::Number::from_f64(rounded).map_or(Value::Null, Value::Number)
}

fn choice_index(knob: &Knob, value: f32) -> usize {
    (value.round().max(0.0) as usize).min(knob.labels.len().saturating_sub(1))
}

/// `items` joined by ", ", each between `quote`s.
fn join<'a>(items: impl IntoIterator<Item = &'a str>, quote: &str) -> String {
    let mut out = String::new();
    for (i, item) in items.into_iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        out.extend([quote, item, quote]);
    }
    out
}

fn choice_labels(knob: &Knob) -> String {
    join(knob.labels.iter().copied(), "\"")
}

/// A knob's value in its own kind: a switch is a bool and a choice its label.
fn value_json(knob: &Knob, value: f32) -> Value {
    match kind(knob) {
        Kind::Bool => json!(value > 0.5),
        Kind::Choice => json!(knob.labels.get(choice_index(knob, value)).copied().unwrap_or_default()),
        Kind::Number => number(value),
    }
}

fn snap(knob: &Knob, v: f32) -> f32 {
    if knob.min.is_nan() || knob.max.is_nan() || knob.min >= knob.max {
        return knob.default;
    }
    let clamped = if v.is_nan() { knob.min } else { v.clamp(knob.min, knob.max) };
    if knob.step > 0.0 && knob.step.is_finite() {
        let snapped = knob.min + ((clamped - knob.min) / knob.step).round() * knob.step;
        if snapped.is_finite() {
            return snapped.min(knob.max);
        }
    }
    clamped
}

fn current_value(app: &App, knob: &Knob) -> f32 {
    find_mirror(knob.name).map_or_else(|| app.diag.knobs.get(knob), |m| m.read(&app.settings))
}

/// One knob as `knobs_list` reports it.
fn row_for(group: &Group, knob: &Knob, value: f32, moved: bool) -> Value {
    let kind = kind(knob);
    let mut out = json!({
        "group": group.name, "name": knob.name, "label": knob.title(), "kind": kind.name(),
        "value": value_json(knob, value), "default": value_json(knob, knob.default), "modified": moved,
    });
    match kind {
        Kind::Number => {
            out["min"] = number(knob.min);
            out["max"] = number(knob.max);
            if knob.step > 0.0 {
                out["step"] = number(knob.step);
            }
        }
        Kind::Choice => out["choices"] = json!(knob.labels),
        Kind::Bool => {}
    }
    let description = knob.describe();
    if !description.is_empty() {
        out["description"] = json!(description);
    }
    out
}

fn listed<'a>(groups: impl IntoIterator<Item = &'a Group>) -> String {
    join(groups.into_iter().map(|group| group.name), "")
}

/// Every knob of `groups`, each with its group.
fn every_knob(groups: Vec<&'static Group>) -> Vec<(&'static Group, &'static Knob)> {
    groups.into_iter().flat_map(|group| group.knobs.iter().map(move |knob| (group, knob))).collect()
}

/// Selects all groups in `pool`, or the one named by `group` (case-insensitive).
fn selected_from(pool: &'static [Group], group: Option<&str>) -> Result<Vec<&'static Group>, String> {
    let Some(want) = group else { return Ok(pool.iter().collect()) };
    let found: Vec<&'static Group> = pool.iter().filter(|group| group.name.eq_ignore_ascii_case(want)).collect();
    if found.is_empty() {
        return Err(no_group(want, pool));
    }
    Ok(found)
}

#[cold]
#[inline(never)]
fn no_group(want: &str, pool: &'static [Group]) -> String {
    format!("No knob group {want:?}. Groups: {}.", listed(pool))
}

/// The panel's visible groups, or the one named by `group` (case-insensitive).
fn selected(app: &App, group: Option<&str>) -> Result<Vec<&'static Group>, String> {
    selected_from(visible_groups(app), group)
}

#[inline]
fn contains_ascii_icase(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.as_bytes().windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
}

fn contains_icase(haystack: &str, needle_lower: &str) -> bool {
    if haystack.is_ascii() && needle_lower.is_ascii() {
        contains_ascii_icase(haystack, needle_lower)
    } else {
        haystack.to_lowercase().contains(needle_lower)
    }
}

fn knob_matches(query_lower: &str, knob: &Knob) -> bool {
    [knob.name, knob.title(), knob.describe()].iter().any(|text| contains_icase(text, query_lower))
}

/// The live panel's groups and knobs, with each knob's kind, value and range.
pub(crate) fn list(app: &App, group: Option<&str>, query: Option<&str>, modified_only: bool) -> Result<Value, String> {
    let groups = selected(app, group)?;
    let query_lower = query.map(str::to_lowercase);
    let mut out = Vec::with_capacity(groups.len());
    let (mut total, mut modified) = (0usize, 0usize);
    for group in groups {
        let group_matches = query_lower.as_deref().is_none_or(|q| contains_icase(group.name, q));
        let mut rows = Vec::new();
        for knob in group.knobs {
            if !group_matches && query_lower.as_deref().is_some_and(|q| !knob_matches(q, knob)) {
                continue;
            }
            let value = current_value(app, knob);
            let moved = (value - knob.default).abs() > 1e-4;
            total += 1;
            modified += usize::from(moved);
            if !modified_only || moved {
                rows.push(row_for(group, knob, value, moved));
            }
        }
        if rows.is_empty() {
            continue;
        }
        let mut entry = json!({ "name": group.name });
        if !group.under.is_empty() {
            entry["parent"] = json!(group.under);
        }
        entry["knobs"] = Value::Array(rows);
        out.push(entry);
    }
    Ok(json!({ "groups": out, "totalCount": total, "modifiedCount": modified }))
}

/// One change to apply: its group when the knob's name isn't unique, its name, and the value asked.
pub(crate) struct Change<'a> {
    pub group: Option<&'a str>,
    pub name: &'a str,
    pub value: &'a Value,
}

/// Knob names or panel labels that name `name` among `groups`; exact names win over labels and
/// case-insensitive matches so `Sources` never picks a knob merely labelled that.
fn candidates(groups: &[&'static Group], name: &str, exact: bool) -> Vec<(&'static Group, &'static Knob)> {
    groups
        .iter()
        .flat_map(|group| group.knobs.iter().map(move |knob| (*group, knob)))
        .filter(|(_, knob)| if exact { knob.name == name } else { knob.name.eq_ignore_ascii_case(name) || knob.title().eq_ignore_ascii_case(name) })
        .collect()
}

/// Knobs whose names nearly match, for a not-found error an agent can act on.
fn near(groups: &[&'static Group], name: &str) -> Vec<String> {
    let needle = name.to_lowercase();
    let needle_ascii = needle.is_ascii();
    let matched = |key: &str| {
        if needle_ascii && key.is_ascii() {
            return contains_ascii_icase(key, &needle) || contains_ascii_icase(&needle, key);
        }
        let key = key.to_lowercase();
        key.contains(&needle) || needle.contains(&key)
    };
    let pairs = groups.iter().flat_map(|group| group.knobs.iter().map(move |knob| (group, knob)));
    pairs.filter(|(_, knob)| matched(knob.name)).take(5).map(|(group, knob)| format!("{}/{}", group.name, knob.name)).collect()
}

/// The one knob `name` names, in `group` when given; an error lists the groups when it can't
/// say which.
fn resolve(app: &App, group: Option<&str>, name: &str) -> Result<(&'static Group, &'static Knob), String> {
    let groups = selected(app, group)?;
    let exact = candidates(&groups, name, true);
    let found = if exact.is_empty() { candidates(&groups, name, false) } else { exact };
    match found.as_slice() {
        [pair] => Ok(*pair),
        [] => Err(not_found(&groups, group, name)),
        many => Err(ambiguous(name, many)),
    }
}

/// The error for a name no knob has: where it looked, near names and the groups. Outlined, as
/// only a miss builds it.
#[cold]
#[inline(never)]
fn not_found(groups: &[&'static Group], group: Option<&str>, name: &str) -> String {
    let place = group.map_or_else(|| "in any group".to_owned(), |group| format!("in group {group:?}"));
    let close = near(groups, name);
    let close = if close.is_empty() { String::new() } else { format!(" Close: {}.", join(close.iter().map(String::as_str), "")) };
    format!("No knob named {name:?} {place}.{close} Groups: {}.", listed(groups.iter().copied()))
}

/// The error for a name more than one knob has, listing each as `group/name`.
#[cold]
#[inline(never)]
fn ambiguous(name: &str, many: &[(&'static Group, &'static Knob)]) -> String {
    let pairs: Vec<String> = many.iter().map(|(group, knob)| format!("{}/{}", group.name, knob.name)).collect();
    format!("Which {name:?}? {}; pass one as group.", join(pairs.iter().map(String::as_str), ""))
}

fn parse_bool(knob: &Knob, value: &Value) -> Result<f32, String> {
    let any = |text: &str, words: [&str; 3]| words.iter().any(|word| text.eq_ignore_ascii_case(word));
    match value {
        Value::Bool(on) => Ok(if *on { 1.0 } else { 0.0 }),
        Value::Number(n) if n.as_f64() == Some(1.0) => Ok(1.0),
        Value::Number(n) if n.as_f64() == Some(0.0) => Ok(0.0),
        Value::String(text) if any(text, ["on", "true", "yes"]) => Ok(1.0),
        Value::String(text) if any(text, ["off", "false", "no"]) => Ok(0.0),
        _ => Err(format!("{} is a switch: pass true or false.", knob.name)),
    }
}

fn parse_choice(knob: &Knob, value: &Value) -> Result<f32, String> {
    let wrong = || format!("{} is a choice of {}: pass a label or an index.", knob.name, choice_labels(knob));
    match value {
        Value::Number(n) => {
            let index = n.as_f64().filter(|n| n.is_finite() && n.fract() == 0.0).ok_or_else(wrong)?;
            if index < 0.0 || index >= knob.labels.len() as f64 {
                let last = knob.labels.len().saturating_sub(1);
                return Err(format!("{} has no option {index} (0-{last}): {}.", knob.name, choice_labels(knob)));
            }
            Ok(index as f32)
        }
        Value::String(text) => knob.labels.iter().position(|label| label.eq_ignore_ascii_case(text.trim())).map(|index| index as f32)
            .ok_or_else(|| format!("{} has no option {text:?}: {}.", knob.name, choice_labels(knob))),
        _ => Err(wrong()),
    }
}

fn parse(knob: &Knob, value: &Value) -> Result<f32, String> {
    match kind(knob) {
        Kind::Bool => parse_bool(knob, value),
        Kind::Choice => parse_choice(knob, value),
        // `Value::as_f64` is `None` for anything but a number.
        Kind::Number => value.as_f64().map(|n| n as f32).filter(|n| n.is_finite())
            .ok_or_else(|| format!("{} takes a number between {} and {}.", knob.name, knob.min, knob.max)),
    }
}

/// Moves one knob toward `want` with at most one Undo checkpoint across the batch MCP call,
/// writing through its `Settings` row when it mirrors an Experimental preference.
fn write_knob(app: &mut App, knob: &Knob, want: f32, checkpointed: &mut bool, tx: &mut Tx) -> f32 {
    let next = snap(knob, want);
    let before = app.diag.knobs.get(knob);
    if (before - next).abs() <= 1e-4 {
        return before;
    }
    if !*checkpointed {
        tx.instant();
        app.diag.knobs.checkpoint();
        *checkpointed = true;
    }
    if (next - knob.default).abs() <= 1e-4 {
        app.diag.knobs.values.remove(knob.name);
    } else {
        app.diag.knobs.set(knob, next);
    }
    if let Some(mirror) = find_mirror(knob.name)
        && mirror.is_visible(app)
    {
        let kept = app.diag.knobs.get(knob);
        mirror.write(app, kept, tx);
        let after = mirror.read(&app.settings);
        mirror_set(app, &mirror.knob, after);
    }
    app.diag.knobs.get(knob)
}

/// Syncs mirror tracking in `SAVED_KNOBS`, readability thread-locals, and persisted knob overrides.
fn finish(app: &mut App) {
    reseed_mirrors(app);
    session_view::knobs::sync_tables(&app.diag.knobs);
    if app.persists() {
        persist(app);
    }
}

fn changed_row(group: &Group, knob: &Knob, before: f32, after: f32) -> Value {
    json!({ "group": group.name, "name": knob.name, "value": value_json(knob, after), "previous": value_json(knob, before) })
}

/// Applies each change, answering the ones that don't resolve and leaving the rest untouched.
pub(crate) fn set(app: &mut App, changes: &[Change<'_>], tx: &mut Tx) -> Value {
    pull_settings(app);
    let mut checkpointed = false;
    let mut applied = Vec::with_capacity(changes.len());
    let mut errors = Vec::new();
    for change in changes {
        let result = resolve(app, change.group, change.name).and_then(|(group, knob)| {
            let value = parse(knob, change.value)?;
            let before = app.diag.knobs.get(knob);
            let after = write_knob(app, knob, value, &mut checkpointed, tx);
            Ok(changed_row(group, knob, before, after))
        });
        match result {
            Ok(row) => applied.push(row),
            Err(error) => errors.push(json!({ "group": change.group, "name": change.name, "error": error })),
        }
    }
    if checkpointed {
        crate::appearance::fonts::ensure_for_knobs(rune::Tracked::untracked(&app.diag.knobs).as_ref(), Some(tx));
        finish(app);
    }
    json!({ "applied": applied, "errors": errors })
}

/// Puts one knob, every knob in a group, or every knob back to its default.
pub(crate) fn reset(app: &mut App, group: Option<&str>, name: Option<&str>, all: bool, tx: &mut Tx) -> Result<Value, String> {
    if all && name.is_some() {
        return Err("Pass all: true on its own, or a name.".to_owned());
    }
    pull_settings(app);
    let targets = if all {
        every_knob(selected_from(groups(), group)?)
    } else if let Some(name) = name {
        vec![resolve(app, group, name)?]
    } else if let Some(want) = group {
        let pool = if want.eq_ignore_ascii_case(EXPERIMENTAL_GROUP) { groups() } else { visible_groups(app) };
        every_knob(selected_from(pool, Some(want))?)
    } else {
        return Err("Nothing to reset: pass name, group, or all: true.".to_owned());
    };
    let mut checkpointed = false;
    let mut reset = Vec::new();
    for (group, knob) in targets {
        let before = app.diag.knobs.get(knob);
        if (before - knob.default).abs() <= 1e-4 {
            continue;
        }
        let after = write_knob(app, knob, knob.default, &mut checkpointed, tx);
        if (before - after).abs() > 1e-4 {
            reset.push(changed_row(group, knob, before, after));
        }
    }
    if checkpointed {
        finish(app);
    }
    Ok(json!({ "reset": reset }))
}
