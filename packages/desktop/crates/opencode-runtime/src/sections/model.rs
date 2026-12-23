//! Sections' saved shape (`sidebar.sections`, one doc every window shares): named, collapsible sections
//! of sessions (`tabs::session_uid`, the uid of a session's tab) and drafts, each in at most one.
//! Side tabs and the Recent sidebar share them: Recent lists a section's sessions whether or not
//! they're open, so a session keeps its section while its tab is closed; a draft's goes with it.
//!
//! In side tabs the list is one order: tabs in no section and sections stand anywhere in it, a section where
//! its first tab is in the window's tab order. Every change writes the tab order back as the list
//! shows it (`items`, then `split`), so a section's tabs stay together and ⌘1–9, Ctrl+Tab and top
//! tabs keep the order a person sees.

use std::collections::{HashMap, HashSet};

use rustc_hash::FxHashMap;
use serde_json::{Value, json};

/// Minimum size on both sides before building a transient SipHash index.
pub(super) const INDEX_THRESHOLD: usize = 8;

enum StrLookup<'a> { Slice(&'a [String]), Set(HashSet<&'a str>) }
impl<'a> StrLookup<'a> {
    fn for_len(items: &'a [String], probes: usize) -> Self {
        if items.len() > INDEX_THRESHOLD && probes > INDEX_THRESHOLD { Self::Set(items.iter().map(String::as_str).collect()) } else { Self::Slice(items) }
    }
    fn contains(&self, value: &str) -> bool {
        match self { Self::Slice(items) => items.iter().any(|s| s.as_str() == value), Self::Set(set) => set.contains(value) }
    }
}

enum StrSeen<'a> { Vec(Vec<&'a str>), Set(HashSet<&'a str>) }
impl<'a> StrSeen<'a> {
    fn new(cap: usize) -> Self { if cap > INDEX_THRESHOLD { Self::Set(HashSet::new()) } else { Self::Vec(Vec::new()) } }
    fn insert(&mut self, value: &'a str) -> bool {
        match self { Self::Vec(seen) => if seen.contains(&value) { false } else { seen.push(value); true }, Self::Set(set) => set.insert(value) }
    }
}

/// Shared vertical geometry of the sections list (matching `TabStrip`'s 28 pt rows and 3 pt gap).
pub const ROW_H: f32 = 28.0;
pub const REACH: f32 = 1.5;
pub const SLOT_H: f32 = ROW_H + REACH * 2.0;
/// A header's height: matches `view::sidebar::section_head::H` (asserted in `opencode-desktop`).
pub const HEAD_H: f32 = 28.0;
/// Two-line session row pill height: matches `shell::navigation::row::TWO_LINE_H` (asserted in `opencode-desktop`).
pub const TWO_LINE_H: f32 = 47.0;
pub const SECTION_GAP: f32 = 18.0;

/// Settled section framing, shared by the view, overlay drag preview, and hit-testing
/// (`measure`): 18 pt clear spacing around section headers, nothing drawn, and how many
/// lines a session's row takes (Show on row adds a second; drafts keep one).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SectionStyle {
    /// Rows outside a project's group.
    pub loose: Lines,
    /// Rows under a project's group, which leave the project off.
    pub grouped: Lines,
}

/// How many lines a session's row takes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Lines {
    #[default]
    One,
    Two,
}

impl SectionStyle {
    /// The pill height of tab `uid`'s row, `grouped` under a project's group.
    pub fn row_h(self, uid: &str, grouped: bool) -> f32 {
        match (if grouped { self.grouped } else { self.loose }, lasting(uid)) {
            (Lines::Two, true) => TWO_LINE_H,
            _ => ROW_H,
        }
    }

    /// The slot height (pill plus `REACH` above and below) of tab `uid`'s row.
    pub fn slot_h(self, uid: &str, grouped: bool) -> f32 {
        self.row_h(uid, grouped) + REACH * 2.0
    }

    /// Top margin above a section block, given how far the preceding entry's box extended past
    /// its last visual ground (`below`).
    pub fn above(self, below: Option<f32>) -> f32 {
        below.map_or(REACH, |b| SECTION_GAP - b)
    }

    /// Distance from the section's last visual ground to `block[1]`.
    pub fn trail(self, collapsed: bool) -> f32 {
        if collapsed { 0.0 } else { REACH }
    }

    /// Bottom margin after a section's block, whose box extends `trail` past its last visual
    /// ground, before loose tabs (`next_tab`) or the next section.
    pub fn after(self, next_tab: bool, trail: f32) -> f32 {
        if next_tab { SECTION_GAP - trail - REACH } else { 0.0 }
    }
}

/// A section: its name, whether it's folded, and its tabs (`Tab::uid`) in the order it shows them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Section {
    pub id: String,
    pub name: String,
    pub collapsed: bool,
    pub members: Vec<String>,
}

/// Every section of a window, top to bottom.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Doc {
    pub sections: Vec<Section>,
}

impl Doc {
    pub fn from_json(v: &Value) -> Doc {
        let sections = v["sections"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|s| {
                        let id = s["id"].as_str()?.to_owned();
                        let members: Vec<String> = s["tabs"].as_array()?.iter().filter_map(|t| t.as_str().map(str::to_owned)).collect();
                        let name = s["name"].as_str().unwrap_or_default().to_owned();
                        Some(Section { id, name, collapsed: s["collapsed"].as_bool().unwrap_or(false), members })
                    })
                    .filter(|s| !s.members.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let mut doc = Doc { sections };
        doc.dedupe();
        doc
    }

    pub fn to_json(&self) -> Value {
        let sections: Vec<Value> = self.sections.iter().map(|s| json!({ "id": s.id, "name": s.name, "collapsed": s.collapsed, "tabs": s.members })).collect();
        json!({ "v": 2, "sections": sections })
    }

    pub fn get(&self, id: &str) -> Option<&Section> {
        self.sections.iter().find(|s| s.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Section> {
        self.sections.iter_mut().find(|s| s.id == id)
    }

    /// The section tab `uid` is in.
    pub fn section_of(&self, uid: &str) -> Option<&Section> {
        self.sections.iter().find(|s| s.members.iter().any(|m| m == uid))
    }

    /// Takes `uids` out of every section; a section left empty goes.
    pub fn pull(&mut self, uids: &[String]) {
        if !uids.is_empty() {
            let remove = StrLookup::for_len(uids, doc_members(self));
            for s in &mut self.sections { s.members.retain(|m| !remove.contains(m.as_str())); }
        }
        self.sections.retain(|s| !s.members.is_empty());
    }

    /// Keeps the sessions and the drafts still open; whether anything went.
    pub fn retain_open(&mut self, open: &[String]) -> bool {
        let drafts = self.sections.iter().flat_map(|s| &s.members).filter(|m| !lasting(m.as_str())).count();
        if drafts == 0 && !self.sections.iter().any(|s| s.members.is_empty()) { return false; }
        let mut changed = false;
        if drafts > 0 {
            let open = StrLookup::for_len(open, drafts);
            for s in &mut self.sections {
                let before_len = s.members.len();
                s.members.retain(|m| lasting(m.as_str()) || open.contains(m.as_str()));
                changed |= s.members.len() != before_len;
            }
        }
        let before_sections = self.sections.len();
        self.sections.retain(|s| !s.members.is_empty());
        changed || self.sections.len() != before_sections
    }

    /// `name`, or with " 2", " 3"… after it while another section has it (case aside).
    pub fn unique_name(&self, name: &str, own: &str) -> String {
        let taken = |n: &str| self.sections.iter().any(|s| s.id != own && s.name.eq_ignore_ascii_case(n));
        if !taken(name) {
            return name.to_owned();
        }
        (2..).map(|i| format!("{name} {i}")).find(|n| !taken(n)).unwrap_or_else(|| name.to_owned())
    }

    /// A file edited by hand could list a tab twice: it stays in its first section.
    fn dedupe(&mut self) {
        let mut seen: Vec<String> = Vec::new();
        for s in &mut self.sections {
            s.members.retain(|m| {
                let fresh = !seen.contains(m);
                seen.push(m.clone());
                fresh
            });
        }
        self.sections.retain(|s| !s.members.is_empty());
    }
}

/// Whether member `uid` stays in its section when its tab closes: a session does, a draft doesn't.
pub fn lasting(uid: &str) -> bool {
    !uid.starts_with("draft_")
}

fn doc_members(doc: &Doc) -> usize { doc.sections.iter().map(|s| s.members.len()).sum() }
pub(super) fn section_members(items: &[Item]) -> usize { items.iter().map(|it| match it { Item::Tab(_) => 0, Item::Section(s) => s.members.len() }).sum() }
fn item_members(items: &[Item]) -> usize { items.iter().map(|it| match it { Item::Tab(_) => 1, Item::Section(s) => s.members.len() }).sum() }

fn member_index(doc: &Doc, total: usize, probes: usize) -> Option<HashMap<&str, &Section>> {
    (total > INDEX_THRESHOLD && probes > INDEX_THRESHOLD).then(|| {
        let mut map = HashMap::with_capacity(total);
        for sec in &doc.sections { for m in &sec.members { map.entry(m.as_str()).or_insert(sec); } }
        map
    })
}

fn shown_index(shown: &[(usize, String)], probes: usize) -> Option<HashMap<&str, usize>> {
    (shown.len() > INDEX_THRESHOLD && probes > INDEX_THRESHOLD).then(|| {
        let mut map = HashMap::with_capacity(shown.len());
        for (i, u) in shown { map.entry(u.as_str()).or_insert(*i); }
        map
    })
}

fn section_pos(doc: &Doc, index: Option<&HashMap<String, usize>>, id: &str) -> Option<usize> {
    index.map_or_else(|| doc.sections.iter().position(|s| s.id == id), |m| m.get(id).copied())
}

/// Puts back into `doc` (from `split`, which only saw the `listed` tabs) every member of
/// `before` that wasn't listed, a closed session's tab say. A section only they hold stays where
/// it stood among the sections, unless it's `dropped`.
pub fn keep_unlisted(doc: &mut Doc, before: &Doc, listed: &[String], dropped: Option<&str>) {
    let before_total = doc_members(before);
    let listed = StrLookup::for_len(listed, before_total);
    let mut in_doc: Option<HashSet<String>> = (before_total > INDEX_THRESHOLD && (doc_members(doc) > INDEX_THRESHOLD || before.sections.len() > 1))
        .then(|| doc.sections.iter().flat_map(|s| s.members.iter().cloned()).collect());
    let mut sec_pos: Option<HashMap<String, usize>> = (before.sections.len() > INDEX_THRESHOLD).then(|| {
        let mut map = HashMap::with_capacity(doc.sections.len());
        for (i, s) in doc.sections.iter().enumerate() { map.entry(s.id.clone()).or_insert(i); }
        map
    });
    for (n, sec) in before.sections.iter().enumerate() {
        if dropped == Some(sec.id.as_str()) { continue; }
        let unlisted: Vec<String> = sec.members.iter().filter(|m| {
            !listed.contains(m.as_str()) && in_doc.as_ref().map_or_else(|| doc.section_of(m.as_str()).is_none(), |s| !s.contains(m.as_str()))
        }).cloned().collect();
        if unlisted.is_empty() { continue; }
        if let Some(set) = &mut in_doc { set.extend(unlisted.iter().cloned()); }
        if let Some(idx) = section_pos(doc, sec_pos.as_ref(), &sec.id) {
            // Each after the member it followed, so its place in the section stays.
            let members = &mut doc.sections[idx].members;
            let mut at = 0;
            for m in &sec.members {
                if let Some(i) = members.iter().position(|x| x == m) {
                    at = i + 1;
                } else if unlisted.contains(m) {
                    members.insert(at, m.clone());
                    at += 1;
                }
            }
            continue;
        }
        let at = before.sections[..n].iter().rev().find_map(|p| section_pos(doc, sec_pos.as_ref(), &p.id)).map_or(0, |i| i + 1);
        doc.sections.insert(at, Section { members: unlisted, ..sec.clone() });
        if let Some(map) = &mut sec_pos {
            for idx in map.values_mut() { if *idx >= at { *idx += 1; } }
            map.insert(sec.id.clone(), at);
        }
    }
}

/// Where dragged tab(s) land.
#[derive(Clone, Debug, PartialEq)]
pub enum Drop {
    /// Into section `id`: at its start when open (`prepend`), at its end when folded or from menu.
    Into { id: String, prepend: bool },
    /// Just before or after a tab, in whatever holds it (a section or the list).
    Before(String),
    After(String),
    /// In no section, just above a section's header.
    BeforeSection(String),
    /// In no section, at the end.
    End,
}

/// One thing at the list's top level: a tab in no section (`Tab::uid`), or a section.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Tab(String),
    Section(Section),
}

impl Item {
    /// Whether tab `uid` is this or in it.
    pub fn holds(&self, uid: &str) -> bool {
        match self {
            Item::Tab(u) => u == uid,
            Item::Section(s) => s.members.iter().any(|m| m == uid),
        }
    }

    pub fn is_section(&self, id: &str) -> bool {
        matches!(self, Item::Section(s) if s.id == id)
    }
}

/// The list's top level from `order` (every shown tab's uid in tab order): a section where its
/// first tab is, its tabs in its own order.
pub fn items(doc: &Doc, order: &[String]) -> Vec<Item> {
    let total = doc_members(doc);
    let by_member = member_index(doc, total, order.len());
    let in_order = StrLookup::for_len(order, total);
    let mut out = Vec::new();
    let mut placed = StrSeen::new(doc.sections.len().min(order.len()));
    for u in order {
        match by_member.as_ref().map_or_else(|| doc.section_of(u), |m| m.get(u.as_str()).copied()) {
            Some(sec) if placed.insert(sec.id.as_str()) => {
                let mut sec = sec.clone();
                sec.members.retain(|m| in_order.contains(m.as_str()));
                out.push(Item::Section(sec));
            }
            Some(_) => {}
            None => out.push(Item::Tab(u.clone())),
        }
    }
    out
}

/// `items` back to a doc (sections in list order, an empty one gone, a project's group only its
/// tabs) and the tab order.
pub fn split(items: Vec<Item>) -> (Doc, Vec<String>) {
    let mut doc = Doc::default();
    let mut order = Vec::new();
    for it in items {
        match it {
            Item::Tab(u) => order.push(u),
            Item::Section(s) if is_group(&s.id) => order.extend(s.members),
            Item::Section(s) if !s.members.is_empty() => {
                order.extend(s.members.iter().cloned());
                doc.sections.push(s);
            }
            Item::Section(_) => {}
        }
    }
    (doc, order)
}

/// Removes empty sections in place so previewing `land` compares cleanly against `items`.
pub fn compact(items: &mut Vec<Item>) {
    items.retain(|it| !matches!(it, Item::Section(s) if s.members.is_empty()));
}

/// `uids` (in list order) leave where they were and land at `drop`.
pub fn land(items: &mut Vec<Item>, uids: &[String], drop: &Drop) {
    enum At {
        Top(usize),
        In(String, usize),
    }
    let carried_set = StrLookup::for_len(uids, item_members(items));
    let carried = |it: &Item| matches!(it, Item::Tab(u) if carried_set.contains(u.as_str()));
    // A place among what stays: the carried bare tabs before it no longer count.
    let top = |items: &[Item], i: usize| At::Top(i - items[..i].iter().filter(|it| carried(it)).count());
    let after = usize::from(matches!(drop, Drop::After(_)));
    let at = match drop {
        Drop::Into { id, prepend } => items.iter().any(|it| it.is_section(id)).then(|| At::In(id.clone(), if *prepend { 0 } else { usize::MAX })),
        Drop::Before(u) | Drop::After(u) => items.iter().enumerate().find_map(|(i, it)| match it {
            Item::Tab(t) if t == u => Some(top(items, i + after)),
            Item::Section(s) => s.members.iter().position(|m| m == u).map(|k| {
                let k = k + after;
                At::In(s.id.clone(), k - s.members[..k].iter().filter(|m| carried_set.contains(m.as_str())).count())
            }),
            Item::Tab(_) => None,
        }),
        Drop::BeforeSection(id) => items.iter().position(|it| it.is_section(id)).map(|i| top(items, i)),
        Drop::End => None,
    };
    items.retain(|it| !carried(it));
    for it in items.iter_mut() {
        if let Item::Section(s) = it {
            s.members.retain(|m| !carried_set.contains(m.as_str()));
        }
    }
    match at {
        Some(At::In(id, k)) => {
            if let Some(Item::Section(s)) = items.iter_mut().find(|it| it.is_section(&id)) {
                let k = k.min(s.members.len());
                s.members.splice(k..k, uids.iter().cloned());
            }
        }
        Some(At::Top(i)) => {
            let i = i.min(items.len());
            items.splice(i..i, uids.iter().cloned().map(Item::Tab));
        }
        None => items.extend(uids.iter().cloned().map(Item::Tab)),
    }
    compact(items);
}

/// A new section `sec` of `uids` (in list order) where the first of them is: in its place, or
/// just after the section that held it.
pub fn gather(items: &mut Vec<Item>, uids: &[String], sec: Section) {
    let Some(first) = uids.first() else { return };
    let carried = StrLookup::for_len(uids, item_members(items));
    let at = items.iter().position(|it| it.holds(first)).map_or(items.len(), |i| if matches!(items[i], Item::Section(_)) { i + 1 } else { i });
    let at = at - items[..at].iter().filter(|it| matches!(it, Item::Tab(u) if carried.contains(u.as_str()))).count();
    items.retain(|it| !matches!(it, Item::Tab(u) if carried.contains(u.as_str())));
    for it in items.iter_mut() {
        if let Item::Section(s) = it {
            s.members.retain(|m| !carried.contains(m.as_str()));
        }
    }
    items.insert(at.min(items.len()), Item::Section(Section { members: uids.to_vec(), ..sec }));
    compact(items);
}

/// Section `id` goes, its tabs left in its place.
pub fn dissolve(items: &mut Vec<Item>, id: &str) {
    if let Some(i) = items.iter().position(|it| it.is_section(id))
        && let Item::Section(s) = items.remove(i)
    {
        items.splice(i..i, s.members.into_iter().map(Item::Tab));
    }
}

/// `uids` out of their sections, each just below the section it left.
pub fn ungroup(items: &mut Vec<Item>, uids: &[String]) {
    let target = StrLookup::for_len(uids, section_members(items));
    let mut out = Vec::with_capacity(items.len());
    for it in std::mem::take(items) {
        match it {
            Item::Section(mut s) => {
                let (out_of, keep): (Vec<String>, Vec<String>) = s.members.into_iter().partition(|m| target.contains(m.as_str()));
                s.members = keep;
                if !s.members.is_empty() {
                    out.push(Item::Section(s));
                }
                out.extend(out_of.into_iter().map(Item::Tab));
            }
            tab => out.push(tab),
        }
    }
    *items = out;
}

/// Puts the sections in `doc`'s order, in the places sections stand in now.
pub fn sort_sections(items: &mut [Item], doc: &Doc) {
    let is_own = |it: &Item| matches!(it, Item::Section(s) if !is_group(&s.id));
    let places: Vec<usize> = (0..items.len()).filter(|i| is_own(&items[*i])).collect();
    let mut sections: Vec<Item> = places.iter().map(|i| items[*i].clone()).collect();
    sections.sort_by_key(|it| doc.sections.iter().position(|s| it.is_section(&s.id)));
    for (place, section) in places.into_iter().zip(sections) {
        items[place] = section;
    }
}

/// Section `id` moved to index `to` among the list's top-level items (`0..items.len()`).
pub fn place_section(items: &mut Vec<Item>, id: &str, to: usize) {
    let Some(from) = items.iter().position(|it| it.is_section(id)) else { return };
    if from != to {
        let sec = items.remove(from);
        items.insert(to.min(items.len()), sec);
    }
}

/// Group by Project's group ids: this, then `<server>\0<project id>`; bare for tabs with no project.
pub const GROUP: &str = "project:";

/// Whether section `id` is a project's group (Group by Project), not one a person made.
pub fn is_group(id: &str) -> bool {
    id.starts_with(GROUP)
}

/// Group by Project in side tabs: the tabs no section holds go under a header per project, in tab
/// order, after the sections; the groups where they were dragged to, else by name. Empty when off.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Grouping {
    /// Each open tab's group (`Tab::uid` to group id).
    pub of: FxHashMap<String, String>,
    /// Every group, id and name, in the order they show.
    pub groups: Vec<(String, String)>,
    /// The groups folded.
    pub folded: Vec<String>,
}

impl Grouping {
    /// Tab `uid`'s group.
    pub fn group_of(&self, uid: &str) -> &str {
        self.of.get(uid).map_or(GROUP, String::as_str)
    }
}

/// The tabs no section holds (loose, or in a project's group) into their projects' groups, after
/// the sections, each group's tabs in list order.
pub fn regroup(items: &mut Vec<Item>, g: &Grouping) {
    if g.groups.is_empty() {
        return;
    }
    let mut loose = Vec::new();
    let mut kept = Vec::with_capacity(items.len() + g.groups.len());
    for it in std::mem::take(items) {
        match it {
            Item::Tab(u) => loose.push(u),
            Item::Section(s) if is_group(&s.id) => loose.extend(s.members),
            sec => kept.push(sec),
        }
    }
    if loose.is_empty() { *items = kept; return; }
    let folded = StrLookup::for_len(&g.folded, g.groups.len());
    let buckets: Option<HashMap<&str, Vec<&str>>> = (g.groups.len() > INDEX_THRESHOLD && loose.len() > INDEX_THRESHOLD).then(|| {
        let mut map: HashMap<&str, Vec<&str>> = HashMap::with_capacity(g.groups.len().min(loose.len()));
        for u in &loose { map.entry(g.group_of(u)).or_default().push(u.as_str()); }
        map
    });
    for (id, name) in &g.groups {
        let members: Vec<String> = match &buckets {
            Some(map) => {
                let Some(list) = map.get(id.as_str()) else { continue };
                list.iter().copied().map(str::to_owned).collect()
            }
            None => loose.iter().filter(|u| g.group_of(u) == id).cloned().collect(),
        };
        if !members.is_empty() {
            kept.push(Item::Section(Section { id: id.clone(), name: name.clone(), collapsed: folded.contains(id.as_str()), members }));
        }
    }
    *items = kept;
}

/// One visible tab's resting position in `sidebar-sections-items` points.
#[derive(Clone, Debug, PartialEq)]
pub struct RowPos {
    pub uid: String,
    pub slot_top: f32,
    pub pill: [f32; 2],
    /// Under a project's group, whose rows leave the project off.
    pub grouped: bool,
}

/// One top-level block's resting position in `sidebar-sections-items` points.
#[derive(Clone, Debug, PartialEq)]
pub enum BlockPos {
    Tab(RowPos),
    Section {
        id: String,
        collapsed: bool,
        members: Vec<String>,
        block: [f32; 2],
        head: [f32; 2],
        rows: Vec<RowPos>,
    },
}

impl BlockPos {
    pub fn span(&self) -> [f32; 2] {
        match self {
            BlockPos::Tab(r) => r.pill,
            BlockPos::Section { block, rows, collapsed, .. } => {
                if *collapsed { *block } else { [block[0], rows.last().map_or(block[1], |r| r.pill[1])] }
            }
        }
    }

    /// Visual bounds `[top, bottom]` (excluding non-collapsed row trailing `REACH`).
    pub fn visual_span(&self, style: SectionStyle) -> [f32; 2] {
        match self {
            BlockPos::Tab(r) => r.pill,
            BlockPos::Section { block, collapsed, .. } => {
                [block[0], block[1] - style.trail(*collapsed)]
            }
        }
    }
}

/// Exact laid-out positions of every block, header and visible row in `items`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub blocks: Vec<BlockPos>,
    pub total_h: f32,
}

impl Layout {
    pub fn tab(&self, uid: &str) -> Option<&RowPos> {
        self.blocks.iter().find_map(|b| match b {
            BlockPos::Tab(r) if r.uid == uid => Some(r),
            BlockPos::Section { rows, .. } => rows.iter().find(|r| r.uid == uid),
            BlockPos::Tab(_) => None,
        })
    }

    pub fn head_top(&self, id: &str) -> Option<f32> {
        self.blocks.iter().find_map(|b| match b {
            BlockPos::Section { id: s, head, .. } if s == id => Some(head[0]),
            _ => None,
        })
    }

    pub fn block_span(&self, id: &str) -> Option<[f32; 2]> {
        self.blocks.iter().find_map(|b| match b {
            BlockPos::Section { id: s, .. } if s == id => Some(b.span()),
            _ => None,
        })
    }

    pub fn visual_block_span(&self, id: &str, style: SectionStyle) -> Option<[f32; 2]> {
        self.blocks.iter().find_map(|b| match b {
            BlockPos::Section { id: s, .. } if s == id => Some(b.visual_span(style)),
            _ => None,
        })
    }
}

/// Exact positions of `items` inside `sidebar-sections-items`, matching `view/sidebar/sections`.
pub fn measure(items: &[Item], style: SectionStyle) -> Layout {
    let mut blocks = Vec::with_capacity(items.len());
    let mut y = 0.0;
    let mut below: Option<f32> = None;
    for (n, it) in items.iter().enumerate() {
        match it {
            Item::Tab(uid) => {
                let slot_top = y;
                let pill = [y + REACH, y + REACH + style.row_h(uid, false)];
                y = pill[1] + REACH;
                below = Some(REACH);
                blocks.push(BlockPos::Tab(RowPos { uid: uid.clone(), slot_top, pill, grouped: false }));
            }
            Item::Section(sec) => {
                y += style.above(below);
                let block_top = y;
                let head = [y, y + HEAD_H];
                y += HEAD_H;
                let mut rows = Vec::new();
                if !sec.collapsed {
                    y += REACH;
                    let grouped = is_group(&sec.id);
                    for m in &sec.members {
                        let slot_top = y;
                        let pill = [y + REACH, y + REACH + style.row_h(m, grouped)];
                        y = pill[1] + REACH;
                        rows.push(RowPos { uid: m.clone(), slot_top, pill, grouped });
                    }
                }
                let block_bottom = y;
                let trail = style.trail(sec.collapsed);
                if let Some(next) = items.get(n + 1) {
                    y += style.after(matches!(next, Item::Tab(_)), trail);
                }
                below = Some(trail);
                blocks.push(BlockPos::Section {
                    id: sec.id.clone(),
                    collapsed: sec.collapsed,
                    members: sec.members.clone(),
                    block: [block_top, block_bottom],
                    head,
                    rows,
                });
            }
        }
    }
    Layout { blocks, total_h: y }
}

/// One thing the list shows at its top level, as indices into the window's tabs.
pub enum Entry {
    Tab(usize),
    Section(Section, Vec<usize>),
}

/// The tabs as the sidebar lists them, top to bottom.
pub struct Laid {
    pub entries: Vec<Entry>,
}

impl Laid {
    /// The tabs a reader sees, in order: a folded section's are hidden.
    pub fn visible(&self) -> impl Iterator<Item = usize> + '_ {
        self.entries.iter().flat_map(|e| match e {
            Entry::Tab(i) => std::slice::from_ref(i),
            Entry::Section(s, _) if s.collapsed => &[],
            Entry::Section(_, t) => t.as_slice(),
        }).copied()
    }

    /// Every listed tab, a folded section's too.
    pub fn all(&self) -> impl Iterator<Item = usize> + '_ {
        self.entries.iter().flat_map(|e| match e {
            Entry::Tab(i) => std::slice::from_ref(i),
            Entry::Section(_, t) => t.as_slice(),
        }).copied()
    }
}

/// Lays `items` (from `shown`'s uids) out as `shown`'s indices.
pub fn lay_items(items: Vec<Item>, shown: &[(usize, String)]) -> Laid {
    let index = shown_index(shown, item_members(&items));
    let at = |uid: &str| index.as_ref().map_or_else(|| shown.iter().find(|(_, u)| u == uid).map(|(i, _)| *i), |m| m.get(uid).copied());
    let entries = items
        .into_iter()
        .filter_map(|it| match it {
            Item::Tab(u) => at(&u).map(Entry::Tab),
            Item::Section(sec) => {
                let tabs = sec.members.iter().filter_map(|m| at(m)).collect();
                Some(Entry::Section(sec, tabs))
            }
        })
        .collect();
    Laid { entries }
}

/// Lays `shown` (the tabs the sidebar lists: their index and uid, in tab order) out by `doc`.
pub fn lay(doc: &Doc, shown: &[(usize, String)]) -> Laid {
    let total = doc_members(doc);
    let by_member = member_index(doc, total, shown.len());
    let index = shown_index(shown, total);
    let at = |uid: &str| index.as_ref().map_or_else(|| shown.iter().find(|(_, u)| u == uid).map(|(i, _)| *i), |m| m.get(uid).copied());
    let mut entries = Vec::new();
    let mut placed = StrSeen::new(doc.sections.len().min(shown.len()));
    for (i, u) in shown {
        match by_member.as_ref().map_or_else(|| doc.section_of(u), |m| m.get(u.as_str()).copied()) {
            Some(sec) if placed.insert(sec.id.as_str()) => {
                entries.push(Entry::Section(sec.clone(), sec.members.iter().filter_map(|m| at(m)).collect()));
            }
            Some(_) => {}
            None => entries.push(Entry::Tab(*i)),
        }
    }
    Laid { entries }
}

/// `shown`, each id of `saved` it lacks just above the shown id that came next in `saved`
/// (last when none did).
pub fn merged_order(saved: &[String], shown: &[String]) -> Vec<String> {
    let in_shown = StrLookup::for_len(shown, saved.len());
    let mut above: HashMap<&str, Vec<&String>> = HashMap::new();
    let mut pending = Vec::new();
    for id in saved {
        if in_shown.contains(id.as_str()) {
            above.insert(id.as_str(), std::mem::take(&mut pending));
        } else {
            pending.push(id);
        }
    }
    let mut out = Vec::with_capacity(saved.len() + shown.len());
    for id in shown {
        out.extend(above.remove(id.as_str()).into_iter().flatten().cloned());
        out.push(id.clone());
    }
    out.extend(pending.into_iter().cloned());
    out
}
