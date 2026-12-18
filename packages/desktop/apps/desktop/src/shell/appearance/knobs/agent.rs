//! The ⌥⇧⌘K knobs for agents: `knobs_list`, `knobs_set` and `knobs_reset` read and move the
//! same `s.diag.knobs` the panel edits. An Experimental knob is a mirror of `Settings`, so a
//! change writes through its Settings row and reads the value back exactly as the panel's `sync`
//! does after a click, then overrides are saved and the window repaints the way a drag leaves it.

#![forbid(unsafe_code)]

use opencode_search::case_fold::{LowerQuery, contains_fold, lower_query};
use rune::Tx;
use rune_knobs::{Group, Knob};
use serde_json::{Value, json};

use super::{
    EXPERIMENTAL_GROUP, find_mirror, groups, mirror_set, persist_host as persist,
    pull_settings_host as pull_settings, reseed_mirrors_host as reseed_mirrors, visible_groups,
};
use super::super::host::AppearanceHost;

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

fn current_value(host: &dyn AppearanceHost, knob: &Knob) -> f32 {
    find_mirror(knob.name).map_or_else(|| host.knobs().get(knob), |m| m.read(host.settings()))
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
fn selected(host: &dyn AppearanceHost, group: Option<&str>) -> Result<Vec<&'static Group>, String> {
    selected_from(visible_groups(host), group)
}

fn knob_matches(query: &LowerQuery<'_>, knob: &Knob) -> bool {
    [knob.name, knob.title(), knob.describe()].iter().any(|text| query.matches(text))
}

/// The live panel's groups and knobs, with each knob's kind, value and range.
pub(crate) fn list(host: &dyn AppearanceHost, group: Option<&str>, query: Option<&str>, modified_only: bool) -> Result<Value, String> {
    let groups = selected(host, group)?;
    let query = query.map(LowerQuery::new);
    let mut out = Vec::with_capacity(groups.len());
    let (mut total, mut modified) = (0usize, 0usize);
    for group in groups {
        let group_matches = query.as_ref().is_none_or(|q| q.matches(group.name));
        let mut rows = Vec::new();
        for knob in group.knobs {
            if !group_matches && query.as_ref().is_some_and(|q| !knob_matches(q, knob)) {
                continue;
            }
            let value = current_value(host, knob);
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
    let needle = lower_query(name);
    let matched = |key: &str| contains_fold(key, &needle) || contains_fold(&needle, &lower_query(key));
    let pairs = groups.iter().flat_map(|group| group.knobs.iter().map(move |knob| (group, knob)));
    pairs.filter(|(_, knob)| matched(knob.name)).take(5).map(|(group, knob)| [group.name, "/", knob.name].concat()).collect()
}

/// The one knob `name` names, in `group` when given; an error lists the groups when it can't
/// say which.
fn resolve(host: &dyn AppearanceHost, group: Option<&str>, name: &str) -> Result<(&'static Group, &'static Knob), String> {
    let groups = selected(host, group)?;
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
    let pairs: Vec<String> = many.iter().map(|(group, knob)| [group.name, "/", knob.name].concat()).collect();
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
fn write_knob(host: &mut dyn AppearanceHost, knob: &Knob, want: f32, checkpointed: &mut bool, tx: &mut Tx) -> f32 {
    let next = snap(knob, want);
    let before = host.knobs().get(knob);
    if (before - next).abs() <= 1e-4 {
        return before;
    }
    if !*checkpointed {
        tx.instant();
        host.knobs_mut().checkpoint();
        *checkpointed = true;
    }
    if (next - knob.default).abs() <= 1e-4 {
        host.knobs_mut().values.remove(knob.name);
    } else {
        host.knobs_mut().set(knob, next);
    }
    if let Some(mirror) = find_mirror(knob.name)
        && mirror.is_visible(host)
    {
        let kept = host.knobs().get(knob);
        mirror.write(host, kept, tx);
        let after = mirror.read(host.settings());
        mirror_set(host, &mirror.knob, after);
    }
    host.knobs().get(knob)
}

/// Syncs mirror tracking in `SAVED_KNOBS`, readability thread-locals, and persisted knob overrides.
fn finish(host: &mut dyn AppearanceHost) {
    reseed_mirrors(host);
    session_view::knobs::sync_tables(host.knobs());
    if host.persists() {
        persist(host);
    }
}

fn changed_row(group: &Group, knob: &Knob, before: f32, after: f32) -> Value {
    json!({ "group": group.name, "name": knob.name, "value": value_json(knob, after), "previous": value_json(knob, before) })
}

/// Applies each change, answering the ones that don't resolve and leaving the rest untouched.
pub(crate) fn set(host: &mut dyn AppearanceHost, changes: &[Change<'_>], tx: &mut Tx) -> Value {
    pull_settings(host);
    let mut checkpointed = false;
    let mut applied = Vec::with_capacity(changes.len());
    let mut errors = Vec::new();
    for change in changes {
        let result = resolve(host, change.group, change.name).and_then(|(group, knob)| {
            let value = parse(knob, change.value)?;
            let before = host.knobs().get(knob);
            let after = write_knob(host, knob, value, &mut checkpointed, tx);
            Ok(changed_row(group, knob, before, after))
        });
        match result {
            Ok(row) => applied.push(row),
            Err(error) => errors.push(json!({ "group": change.group, "name": change.name, "error": error })),
        }
    }
    if checkpointed {
        super::super::fonts::ensure_for_knobs(host.knobs_untracked(), Some(tx));
        finish(host);
    }
    json!({ "applied": applied, "errors": errors })
}

/// Puts one knob, every knob in a group, or every knob back to its default.
pub(crate) fn reset(host: &mut dyn AppearanceHost, group: Option<&str>, name: Option<&str>, all: bool, tx: &mut Tx) -> Result<Value, String> {
    if all && name.is_some() {
        return Err("Pass all: true on its own, or a name.".to_owned());
    }
    pull_settings(host);
    let targets = if all {
        every_knob(selected_from(groups(), group)?)
    } else if let Some(name) = name {
        vec![resolve(host, group, name)?]
    } else if let Some(want) = group {
        let pool = if want.eq_ignore_ascii_case(EXPERIMENTAL_GROUP) { groups() } else { visible_groups(host) };
        every_knob(selected_from(pool, Some(want))?)
    } else {
        return Err("Nothing to reset: pass name, group, or all: true.".to_owned());
    };
    let mut checkpointed = false;
    let mut reset = Vec::new();
    for (group, knob) in targets {
        let before = host.knobs().get(knob);
        if (before - knob.default).abs() <= 1e-4 {
            continue;
        }
        let after = write_knob(host, knob, knob.default, &mut checkpointed, tx);
        if (before - after).abs() > 1e-4 {
            reset.push(changed_row(group, knob, before, after));
        }
    }
    if checkpointed {
        finish(host);
    }
    Ok(json!({ "reset": reset }))
}
