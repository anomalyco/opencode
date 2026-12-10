//! Side tab groups saved state and computed sections
//! (`packages/app/src/shell/titlebar/tab-groups.ts`, #64407).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::{Map, Value, json};

/// Automatic grouping mode (`TAB_GROUP_MODES`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    None,
    #[default]
    Server,
    Project,
}

impl Mode {
    pub const ALL: [Mode; 3] = [Mode::None, Mode::Server, Mode::Project];

    pub fn name(self) -> &'static str {
        match self {
            Mode::None => "none",
            Mode::Server => "server",
            Mode::Project => "project",
        }
    }

    /// Unknown saved mode reads as `None` (`Schema.catchDecoding(() => "none")`).
    pub fn parse(v: Option<&str>) -> Mode {
        Mode::ALL.into_iter().find(|m| Some(m.name()) == v).unwrap_or(Mode::None)
    }
}

/// Group color palette (`TAB_GROUP_COLORS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Color {
    Blue,
    Green,
    Orange,
    Purple,
    Pink,
    Cyan,
    Gray,
}

pub const AUTO_COLORS: [Color; 6] = [Color::Blue, Color::Green, Color::Orange, Color::Purple, Color::Cyan, Color::Pink];
const ALL_COLORS: [Color; 7] = [Color::Blue, Color::Green, Color::Orange, Color::Purple, Color::Pink, Color::Cyan, Color::Gray];

impl Color {
    pub fn name(self) -> &'static str {
        match self {
            Color::Blue => "blue",
            Color::Green => "green",
            Color::Orange => "orange",
            Color::Purple => "purple",
            Color::Pink => "pink",
            Color::Cyan => "cyan",
            Color::Gray => "gray",
        }
    }

    pub fn parse(v: Option<&str>) -> Option<Color> {
        ALL_COLORS.into_iter().find(|c| Some(c.name()) == v)
    }
}

/// User-created manual group (`ManualTabGroupSchema`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManualGroup {
    pub id: String,
    pub name: String,
    pub color: Color,
}

/// Name/color override on an automatic server or project group (`TabGroupOverrideSchema`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Override {
    pub name: Option<String>,
    pub color: Option<Color>,
}

/// Window `tabs.groups` document (`TabGroupsStateSchema`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Doc {
    pub mode: Mode,
    pub group_order: Vec<String>,
    pub collapsed: BTreeMap<String, bool>,
    pub overrides: BTreeMap<String, Override>,
    pub manual_groups: Vec<ManualGroup>,
    pub manual_assignments: BTreeMap<String, String>,
    /// Default color remembered for each automatic group when it first appears (`colors`, #65165).
    pub colors: BTreeMap<String, Color>,
}

impl Default for Doc {
    /// `DEFAULT_TAB_GROUPS_STATE`: grouped by server.
    fn default() -> Doc {
        Doc {
            mode: Mode::Server,
            group_order: Vec::new(),
            collapsed: BTreeMap::new(),
            overrides: BTreeMap::new(),
            manual_groups: Vec::new(),
            manual_assignments: BTreeMap::new(),
            colors: BTreeMap::new(),
        }
    }
}

impl Doc {
    pub fn to_json(&self) -> Value {
        let overrides: Map<String, Value> = self
            .overrides
            .iter()
            .map(|(k, o)| {
                let mut v = Map::new();
                if let Some(n) = &o.name {
                    v.insert("name".into(), json!(n));
                }
                if let Some(c) = o.color {
                    v.insert("color".into(), json!(c.name()));
                }
                (k.clone(), Value::Object(v))
            })
            .collect();
        let colors: Map<String, Value> = self.colors.iter().map(|(k, c)| (k.clone(), json!(c.name()))).collect();
        json!({
            "mode": self.mode.name(),
            "groupOrder": self.group_order,
            "collapsed": self.collapsed,
            "overrides": overrides,
            "manualGroups": self.manual_groups.iter().map(|g| json!({
                "id": g.id,
                "name": g.name,
                "color": g.color.name(),
            })).collect::<Vec<_>>(),
            "manualAssignments": self.manual_assignments,
            "colors": colors,
        })
    }

    pub fn from_json(v: &Value) -> Doc {
        if !v.is_object() {
            return Doc::default();
        }
        let obj = |k: &str| v[k].as_object().into_iter().flatten();
        Doc {
            mode: Mode::parse(v["mode"].as_str()),
            group_order: v["groupOrder"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect(),
            collapsed: obj("collapsed").filter_map(|(k, x)| Some((k.clone(), x.as_bool()?))).collect(),
            overrides: obj("overrides")
                .map(|(k, o)| {
                    (
                        k.clone(),
                        Override {
                            name: o["name"].as_str().map(str::to_owned),
                            color: Color::parse(o["color"].as_str()),
                        },
                    )
                })
                .collect(),
            manual_groups: v["manualGroups"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|g| {
                    Some(ManualGroup {
                        id: g["id"].as_str()?.to_owned(),
                        name: g["name"].as_str()?.to_owned(),
                        color: Color::parse(g["color"].as_str())?,
                    })
                })
                .collect(),
            manual_assignments: obj("manualAssignments")
                .filter_map(|(k, x)| Some((k.clone(), x.as_str()?.to_owned())))
                .collect(),
            colors: obj("colors")
                .filter_map(|(k, x)| Some((k.clone(), Color::parse(x.as_str())?)))
                .collect(),
        }
    }
}

/// Tab metadata resolved for grouping & filtering (`ResolvedTabMeta`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meta {
    pub key: String,
    pub title: String,
    pub server: String,
    pub server_label: String,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    pub directory: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Ungrouped,
    Manual(String),
    Server,
    Project,
}

/// Computed section (`ComputedTabGroup`): `all` and `visible` hold indices into the window's tabs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub key: String,
    pub kind: Kind,
    pub default_name: String,
    pub name: String,
    pub color: Color,
    pub default_color: Color,
    pub collapsed: bool,
    pub all: Vec<usize>,
    pub visible: Vec<usize>,
}

impl Group {
    pub fn manual_id(&self) -> Option<&str> {
        match &self.kind {
            Kind::Manual(id) => Some(id),
            _ => None,
        }
    }
}

/// Server grouping separates tabs only when more than one server is known.
pub fn effective_mode(mode: Mode, servers: usize) -> Mode {
    if mode == Mode::Server && servers <= 1 { Mode::None } else { mode }
}

#[inline]
fn color_bit(c: Color) -> u8 {
    match c {
        Color::Blue => 1 << 0,
        Color::Green => 1 << 1,
        Color::Orange => 1 << 2,
        Color::Purple => 1 << 3,
        Color::Cyan => 1 << 4,
        Color::Pink => 1 << 5,
        Color::Gray => 1 << 6,
    }
}

fn hash_color_mask(seed: &str, used_mask: u8) -> Color {
    let hash = seed.encode_utf16().fold(0i32, |h, c| h.wrapping_mul(31).wrapping_add(i32::from(c)));
    let mut free = [Color::Blue; AUTO_COLORS.len()];
    let mut len = 0usize;
    for c in AUTO_COLORS {
        if used_mask & color_bit(c) == 0 {
            free[len] = c;
            len += 1;
        }
    }
    let pool: &[Color] = if len == 0 { &AUTO_COLORS } else { &free[..len] };
    pool[(i64::from(hash).unsigned_abs() % pool.len() as u64) as usize]
}

/// `hashGroupColor`: Java string hash over UTF-16 code units, choosing among unused colors first.
pub fn hash_color(seed: &str, used: &BTreeSet<&'static str>) -> Color {
    let mut mask = 0u8;
    for c in AUTO_COLORS {
        if used.contains(c.name()) {
            mask |= color_bit(c);
        }
    }
    hash_color_mask(seed, mask)
}

pub fn next_manual_color(existing: &[ManualGroup]) -> Color {
    AUTO_COLORS
        .into_iter()
        .find(|c| !existing.iter().any(|g| g.color == *c))
        .unwrap_or(AUTO_COLORS[existing.len() % AUTO_COLORS.len()])
}

pub fn next_manual_number(existing: &[ManualGroup], format: &dyn Fn(usize) -> String) -> usize {
    let taken: BTreeSet<String> = existing.iter().map(|g| g.name.trim().to_lowercase()).collect();
    (1..=existing.len() + 1)
        .find(|&n| !taken.contains(&format(n).trim().to_lowercase()))
        .unwrap_or(existing.len() + 1)
}

/// Keeps the default color each group was first given (`remembered`), and picks one for a new
/// group in sorted seed order, avoiding colors the other present groups already use. Recoloring,
/// reordering, filtering or closing one group never changes another group's color (`#65165`).
fn stable_colors<'a>(
    seeds: impl IntoIterator<Item = &'a str>,
    prefix: &str,
    remembered: &BTreeMap<String, Color>,
) -> HashMap<&'a str, Color> {
    let unique: BTreeSet<&'a str> = seeds.into_iter().collect();
    let mut key_buf = String::with_capacity(prefix.len() + 24);
    let mut used_mask = 0u8;
    let mut out = HashMap::with_capacity(unique.len());
    for &seed in &unique {
        key_buf.clear();
        key_buf.push_str(prefix);
        key_buf.push_str(seed);
        if let Some(&saved) = remembered.get(&key_buf) {
            used_mask |= color_bit(saved);
            if !(prefix == "project:" && seed == "other") {
                out.insert(seed, saved);
            }
        }
    }
    for seed in unique {
        if prefix == "project:" && seed == "other" {
            out.insert(seed, Color::Gray);
            continue;
        }
        if out.contains_key(seed) {
            continue;
        }
        let picked = hash_color_mask(seed, used_mask);
        used_mask |= color_bit(picked);
        out.insert(seed, picked);
    }
    out
}

/// Records the position and default color of each automatic group the first time it appears
/// (`rememberAutoGroups`, #65165). Without this, group order follows the first tab of each group
/// in tab order and colors depend on which groups are open, so closing one tab could reorder or
/// recolor the groups that remain.
pub fn remember_auto_groups(groups: &[Group], doc: &Doc) -> Option<(Vec<String>, BTreeMap<String, Color>)> {
    let any_missing = groups.iter().any(|g| {
        matches!(g.kind, Kind::Server | Kind::Project)
            && (!doc.group_order.iter().any(|k| k == &g.key) || !doc.colors.contains_key(&g.key))
    });
    if !any_missing {
        return None;
    }
    let known: BTreeSet<&str> = doc.group_order.iter().map(String::as_str).collect();
    let mut group_order = doc.group_order.clone();
    let mut colors = doc.colors.clone();
    for g in groups.iter().filter(|g| matches!(g.kind, Kind::Server | Kind::Project)) {
        if !known.contains(g.key.as_str()) {
            group_order.push(g.key.clone());
        }
        colors.entry(g.key.clone()).or_insert(g.default_color);
    }
    Some((group_order, colors))
}

fn matches_lower(meta: &Meta, q: &str) -> bool {
    let has = |s: &str| s.to_lowercase().contains(q);
    has(&meta.title)
        || has(&meta.server_label)
        || meta.project_name.as_deref().is_some_and(has)
        || meta.directory.as_deref().is_some_and(has)
}

pub fn matches(meta: &Meta, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    q.is_empty() || matches_lower(meta, &q)
}

fn apply_saved_order(mut groups: Vec<Group>, order: &[String]) -> Vec<Group> {
    if order.is_empty() || groups.len() <= 1 {
        return groups;
    }
    if order.len() <= 16 {
        groups.sort_by_key(|g| order.iter().rposition(|k| k == &g.key).unwrap_or(usize::MAX));
    } else {
        let rank: HashMap<&str, usize> = order.iter().enumerate().map(|(i, k)| (k.as_str(), i)).collect();
        groups.sort_by_key(|g| rank.get(g.key.as_str()).copied().unwrap_or(usize::MAX));
    }
    groups
}

pub fn prune_empty(groups: &[ManualGroup], assignments: &BTreeMap<String, String>) -> Vec<ManualGroup> {
    let populated: BTreeSet<&String> = assignments.values().collect();
    groups.iter().filter(|g| populated.contains(&g.id)).cloned().collect()
}

/// `canonicalizeManualTabOrder`: keeps every manual group's tabs contiguous at the first tab's slot.
pub fn canonical_order(keys: &[String], assignments: &BTreeMap<String, String>) -> Vec<String> {
    if assignments.is_empty() {
        return keys.to_vec();
    }
    let mut by_group: HashMap<&str, Vec<&str>> = HashMap::new();
    for k in keys {
        if let Some(g) = assignments.get(k) {
            by_group.entry(g.as_str()).or_default().push(k.as_str());
        }
    }
    let mut emitted = BTreeSet::new();
    let mut out = Vec::with_capacity(keys.len());
    for k in keys {
        match assignments.get(k) {
            None => out.push(k.clone()),
            Some(g) if emitted.insert(g.as_str()) => {
                if let Some(group_keys) = by_group.remove(g.as_str()) {
                    out.extend(group_keys.into_iter().map(str::to_owned));
                }
            }
            Some(_) => {}
        }
    }
    out
}

/// `reconcileManualAssignments`: carries a promoted draft's group to its new session tab and drops
/// assignments for closed tabs.
pub fn reconcile(previous: &[String], next: &[String], assignments: &BTreeMap<String, String>) -> Option<BTreeMap<String, String>> {
    if assignments.is_empty() || next.is_empty() {
        return None;
    }
    let has_promotion = previous.len() == next.len()
        && previous.iter().zip(next).any(|(p, n)| {
            p != n && p.starts_with("draft:") && assignments.contains_key(p) && !previous.contains(n)
        });
    let has_removed = assignments.keys().any(|k| !next.contains(k));
    if !has_promotion && !has_removed {
        return None;
    }
    let prev_set: BTreeSet<&String> = previous.iter().collect();
    let next_set: BTreeSet<&String> = next.iter().collect();
    let mut updated = assignments.clone();
    let mut changed = false;
    if previous.len() == next.len() {
        for (p, n) in previous.iter().zip(next) {
            if p == n || !p.starts_with("draft:") || prev_set.contains(n) {
                continue;
            }
            if let Some(g) = updated.remove(p) {
                updated.insert(n.clone(), g);
                changed = true;
            }
        }
    }
    let before = updated.len();
    updated.retain(|k, _| next_set.contains(k));
    changed |= updated.len() != before;
    changed.then_some(updated)
}

/// `buildComputedTabGroups`: returns `None` when the strip renders as a plain ungrouped list.
pub fn build(items: &[Meta], doc: &Doc, servers: usize, known_servers: &[String], query: &str, other: &str) -> Option<Vec<Group>> {
    let q = query.trim().to_lowercase();
    let searching = !q.is_empty();
    let filtered: Vec<usize> = (0..items.len()).filter(|&i| !searching || matches_lower(&items[i], &q)).collect();
    let collapsed = |key: &str| !searching && doc.collapsed.get(key).copied().unwrap_or(false);
    match effective_mode(doc.mode, servers) {
        Mode::None if !doc.manual_groups.is_empty() => Some(manual(items, &filtered, doc, searching)),
        Mode::None if !searching => None,
        Mode::None => Some(vec![Group {
            key: "ungrouped:search".into(),
            kind: Kind::Ungrouped,
            default_name: String::new(),
            name: String::new(),
            color: Color::Gray,
            default_color: Color::Gray,
            collapsed: false,
            all: filtered.clone(),
            visible: filtered,
        }]),
        mode => {
            let (prefix, kind) = if mode == Mode::Server { ("server:", Kind::Server) } else { ("project:", Kind::Project) };
            fn seed_of(mode: Mode, m: &Meta) -> &str {
                match mode {
                    Mode::Server => m.server.as_str(),
                    _ => m.project_id.as_deref().or(m.directory.as_deref()).unwrap_or("other"),
                }
            }
            let colors = if mode == Mode::Server {
                stable_colors(known_servers.iter().map(String::as_str).chain(items.iter().map(|m| seed_of(mode, m))), prefix, &doc.colors)
            } else {
                stable_colors(items.iter().map(|m| seed_of(mode, m)), prefix, &doc.colors)
            };
            let mut buckets: Vec<(&str, Vec<usize>)> = Vec::new();
            for &i in &filtered {
                let s = seed_of(mode, &items[i]);
                match buckets.iter_mut().find(|(k, _)| *k == s) {
                    Some((_, rows)) => rows.push(i),
                    None => buckets.push((s, vec![i])),
                }
            }
            let groups = buckets
                .into_iter()
                .map(|(seed, rows)| {
                    let key = format!("{prefix}{seed}");
                    let first = &items[rows[0]];
                    let default_name = if mode == Mode::Server {
                        first.server_label.clone()
                    } else {
                        first.project_name.clone().unwrap_or_else(|| other.to_owned())
                    };
                    let override_entry = doc.overrides.get(&key);
                    let name = override_entry
                        .and_then(|o| o.name.as_deref())
                        .map(str::trim)
                        .filter(|n| !n.is_empty())
                        .map_or_else(|| default_name.clone(), str::to_owned);
                    let fallback = if mode == Mode::Server { Color::Blue } else { Color::Gray };
                    let default_color = colors.get(seed).copied().unwrap_or(fallback);
                    let color = override_entry.and_then(|o| o.color).unwrap_or(default_color);
                    let c = collapsed(&key);
                    Group {
                        color,
                        default_color,
                        collapsed: c,
                        visible: if c { Vec::new() } else { rows.clone() },
                        all: rows,
                        key,
                        kind: kind.clone(),
                        default_name,
                        name,
                    }
                })
                .collect();
            Some(apply_saved_order(groups, &doc.group_order))
        }
    }
}

fn manual(items: &[Meta], filtered: &[usize], doc: &Doc, searching: bool) -> Vec<Group> {
    let group_of = |i: usize| {
        doc.manual_assignments
            .get(&items[i].key)
            .and_then(|id| doc.manual_groups.iter().find(|g| g.id == *id))
    };
    let mut out = Vec::new();
    let mut run: Vec<usize> = Vec::new();
    let mut emitted: BTreeSet<&str> = BTreeSet::new();
    let flush = |run: &mut Vec<usize>, out: &mut Vec<Group>, before_id: Option<&str>| {
        if !run.is_empty() {
            let all = std::mem::take(run);
            let key = match before_id {
                Some(id) => format!("ungrouped:before:{id}"),
                None => "ungrouped:tail".to_owned(),
            };
            out.push(Group {
                key,
                kind: Kind::Ungrouped,
                default_name: String::new(),
                name: String::new(),
                color: Color::Gray,
                default_color: Color::Gray,
                collapsed: false,
                visible: all.clone(),
                all,
            });
        }
    };
    for &i in filtered {
        let Some(g) = group_of(i) else {
            run.push(i);
            continue;
        };
        if !emitted.insert(g.id.as_str()) {
            continue;
        }
        flush(&mut run, &mut out, Some(&g.id));
        let rows: Vec<usize> = filtered.iter().copied().filter(|&j| group_of(j).is_some_and(|x| x.id == g.id)).collect();
        let key = format!("manual:{}", g.id);
        let collapsed = !searching && doc.collapsed.get(&key).copied().unwrap_or(false);
        out.push(Group {
            key,
            kind: Kind::Manual(g.id.clone()),
            default_name: g.name.clone(),
            name: g.name.clone(),
            color: g.color,
            default_color: g.color,
            collapsed,
            visible: if collapsed { Vec::new() } else { rows.clone() },
            all: rows,
        });
    }
    flush(&mut run, &mut out, None);
    out
}
