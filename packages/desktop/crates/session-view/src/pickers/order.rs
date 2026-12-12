//! The model picker's order: newest models first, and collapsing duplicate alias rows.

use std::collections::hash_map::Entry;

use opencode_kit::model::Model;
use rustc_hash::{FxHashMap, FxHashSet};

use super::ModelPrefs;

fn strip_ascii_suffix_ci<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    let split = s.len().checked_sub(suffix.len())?;
    let (head, tail) = s.split_at_checked(split)?;
    tail.eq_ignore_ascii_case(suffix).then_some(head)
}

fn is_digits(b: &[u8]) -> bool {
    !b.is_empty() && b.iter().all(u8::is_ascii_digit)
}

fn strip_trailing_snapshot(s: &str) -> Option<&str> {
    if let Some(head) = strip_ascii_suffix_ci(s, "-latest").filter(|h| !h.is_empty()) {
        return Some(head);
    }
    let bytes = s.as_bytes();
    // `-YYYY-MM-DD` (11 bytes)
    if let Some(split) = bytes.len().checked_sub(11)
        && split > 0
        && bytes[split] == b'-'
        && is_digits(&bytes[split + 1..split + 5])
        && bytes[split + 5] == b'-'
        && is_digits(&bytes[split + 6..split + 8])
        && bytes[split + 8] == b'-'
        && is_digits(&bytes[split + 9..split + 11])
    {
        return s.get(..split);
    }
    // `-YYYYMMDD` (9 bytes)
    if let Some(split) = bytes.len().checked_sub(9)
        && split > 0
        && bytes[split] == b'-'
        && is_digits(&bytes[split + 1..split + 9])
    {
        return s.get(..split);
    }
    // `-MM-DD` (6 bytes)
    if let Some(split) = bytes.len().checked_sub(6)
        && split > 0
        && bytes[split] == b'-'
        && is_digits(&bytes[split + 1..split + 3])
        && bytes[split + 3] == b'-'
        && is_digits(&bytes[split + 4..split + 6])
    {
        return s.get(..split);
    }
    // `-MMDD` / `-YYMM` (5 bytes)
    if let Some(split) = bytes.len().checked_sub(5)
        && split > 0
        && bytes[split] == b'-'
        && is_digits(&bytes[split + 1..split + 5])
    {
        return s.get(..split);
    }
    None
}

/// Speed-tier suffix inferred from a model ID after stripping trailing `-latest` or dated
/// snapshot suffixes (`-YYYY-MM-DD`, `-YYYYMMDD`, `-MM-DD`, `-MMDD`), or `""` for standard.
pub(super) fn speed_tier_of_id(id: &str) -> &'static str {
    const SUFFIXES: &[(&str, &str)] = &[
        ("-ultra-fast", "ultrafast"),
        (":ultra-fast", "ultrafast"),
        ("-ultrafast", "ultrafast"),
        (":ultrafast", "ultrafast"),
        ("-ultra-speed", "ultraspeed"),
        (":ultra-speed", "ultraspeed"),
        ("-ultraspeed", "ultraspeed"),
        (":ultraspeed", "ultraspeed"),
        ("-high-speed", "highspeed"),
        (":high-speed", "highspeed"),
        ("-highspeed", "highspeed"),
        (":highspeed", "highspeed"),
        ("-fast", "fast"),
        (":fast", "fast"),
        ("-priority", "priority"),
        (":priority", "priority"),
        ("-flex", "flex"),
        (":flex", "flex"),
        ("-standby", "standby"),
        (":standby", "standby"),
    ];
    let mut stem = id.rsplit('/').next().unwrap_or(id);
    while let Some(next) = strip_trailing_snapshot(stem) {
        stem = next;
    }
    for &(suffix, tier) in SUFFIXES {
        if let Some(prefix) = strip_ascii_suffix_ci(stem, suffix)
            && !prefix.is_empty()
        {
            return tier;
        }
    }
    ""
}

/// Whether two entries belong to the same provider, share a display name, and share a speed tier
/// (so an alias and its version collapse, while a standard model and its speed variant stay apart).
pub(super) fn same_name(a: &Model, b: &Model) -> bool {
    a.provider() == b.provider() && a.name == b.name && speed_tier_of_id(a.id()) == speed_tier_of_id(b.id())
}

/// The row to keep when a provider lists one model under two ids: the session's model, then a
/// favorite, then a recent pick, then the better search match.
fn row_pref(m: &Model, score: i64, current: &str, prefs: &ModelPrefs) -> (u8, i64) {
    let rank = if m.key.as_ref() == current { 3 } else if prefs.is_favorite(&m.key) { 2 }
        else if prefs.recent.iter().any(|r| r.as_str() == m.key.as_ref()) { 1 } else { 0 };
    (rank, score)
}

/// Collapses scored models that share `(provider, name, speed_tier)` to one row each, keeping the
/// one [`row_pref`] prefers (or the first seen on a tie).
pub(super) fn collapse_aliases<'a>(
    hits: impl IntoIterator<Item = (i64, &'a Model)>,
    current: &str,
    prefs: &ModelPrefs,
) -> Vec<(i64, &'a Model)> {
    let mut kept: Vec<(i64, &'a Model)> = Vec::new();
    let mut at: FxHashMap<(&'a str, &'a str, &'static str), usize> = FxHashMap::default();
    for (score, m) in hits {
        let name = (m.provider(), m.name.as_ref(), speed_tier_of_id(m.id()));
        match at.entry(name) {
            Entry::Occupied(e) => {
                let i = *e.get();
                if row_pref(m, score, current, prefs) > row_pref(kept[i].1, kept[i].0, current, prefs) {
                    kept[i] = (score, m);
                }
            }
            Entry::Vacant(v) => {
                v.insert(kept.len());
                kept.push((score, m));
            }
        }
    }
    kept
}

/// Collapses unscored models that share `(provider, name)` to one row each via [`collapse_aliases`].
pub(super) fn dedup_aliases<'a>(
    models: impl IntoIterator<Item = &'a Model>,
    current: &str,
    prefs: &ModelPrefs,
) -> Vec<&'a Model> {
    collapse_aliases(models.into_iter().map(|m| (0, m)), current, prefs)
        .into_iter()
        .map(|(_, m)| m)
        .collect()
}

/// Newest first: the server's release date when it gives one (0 is no date), else the versions
/// the names spell out. Model names in order: families by name, each family's newest version
/// first, so "Opus 5.5" leads "Opus 5" and "Opus 4.8". Versions are runs of digits and dots.
pub(super) fn newest_first(a: &Model, b: &Model) -> std::cmp::Ordering {
    if a.released != b.released {
        return b.released.cmp(&a.released);
    }
    name_version_first(&a.name, &b.name)
}

fn name_version_first(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    #[derive(PartialEq)]
    enum Tok { Text(String), Num(Vec<u64>) }
    fn toks(s: &str) -> Vec<Tok> {
        let mut out = Vec::new();
        let mut chars = s.chars().peekable();
        while let Some(&c) = chars.peek() {
            if c.is_ascii_digit() {
                let mut run = String::new();
                while let Some(&d) = chars.peek() {
                    if !(d.is_ascii_digit() || d == '.') { break; }
                    run.push(d);
                    chars.next();
                }
                out.push(Tok::Num(run.split('.').filter(|p| !p.is_empty()).filter_map(|p| p.parse().ok()).collect()));
            } else {
                let mut run = String::new();
                while let Some(&d) = chars.peek() {
                    if d.is_ascii_digit() { break; }
                    run.extend(d.to_lowercase());
                    chars.next();
                }
                out.push(Tok::Text(run));
            }
        }
        out
    }
    let (ta, tb) = (toks(a), toks(b));
    for (x, y) in ta.iter().zip(&tb) {
        let o = match (x, y) {
            (Tok::Text(x), Tok::Text(y)) => x.cmp(y),
            (Tok::Num(x), Tok::Num(y)) => y.cmp(x),
            (Tok::Num(_), Tok::Text(_)) => Ordering::Less,
            (Tok::Text(_), Tok::Num(_)) => Ordering::Greater,
        };
        if o != Ordering::Equal { return o; }
    }
    ta.len().cmp(&tb.len()).then_with(|| rune::text::compare_names(a, b))
}

/// IDs of OpenCode's pay-as-you-go models that OpenCode Go also serves (`packages/util/src/go-models.ts`
/// `balanceTwins`, `opencode#70491`). Both copies share a name, but the OpenCode copy always bills
/// the balance, so with Go connected the model picker labels it. Free models are left out, and
/// without Go models the set is empty.
pub(super) fn balance_twins(models: &[Model]) -> FxHashSet<&str> {
    let go: FxHashSet<&str> = models
        .iter()
        .filter(|m| !m.is_speed() && m.provider() == "opencode-go")
        .map(Model::id)
        .collect();
    if go.is_empty() {
        return go;
    }
    models
        .iter()
        .filter(|m| !m.is_speed() && m.provider() == "opencode" && !m.free() && go.contains(m.id()))
        .map(Model::id)
        .collect()
}

/// Lists each `opencode-go` model directly ahead of its `opencode` copy where `models` holds
/// both, keeping every other position (`packages/util/src/go-models.ts` `goFirst`, `opencode#70491`).
pub(super) fn go_first<'a>(models: Vec<&'a Model>) -> Vec<&'a Model> {
    if models.len() < 2 {
        return models;
    }
    let index: FxHashMap<(&'a str, &'a str), usize> = models
        .iter()
        .enumerate()
        .map(|(pos, &m)| ((m.provider(), m.id()), pos))
        .collect();
    let mut ranked: Vec<(usize, bool, usize, &'a Model)> = models
        .into_iter()
        .enumerate()
        .map(|(pos, m)| {
            let twin = match m.provider() {
                "opencode" => index.get(&("opencode-go", m.id())).copied(),
                "opencode-go" => index.get(&("opencode", m.id())).copied(),
                _ => None,
            };
            let rank = twin.map_or(pos, |t| pos.min(t));
            (rank, m.provider() != "opencode-go", pos, m)
        })
        .collect();
    ranked.sort_unstable_by_key(|&(rank, not_go, pos, _)| (rank, not_go, pos));
    ranked.into_iter().map(|(_, _, _, m)| m).collect()
}
