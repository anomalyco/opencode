//! Experimental › Sidebar sections' saved shape (`sidebar.sections`, one row per window): named,
//! collapsible sections of side tabs, each tab in at most one.
//!
//! The list is one order: tabs in no section and sections stand anywhere in it, a section where
//! its first tab is in the window's tab order. Every change writes the tab order back as the list
//! shows it (`items`, then `split`), so a section's tabs stay together and ⌘1–9, Ctrl+Tab and the
//! setting turned off keep the order a person sees.

use serde_json::{Value, json};

/// Shared vertical geometry of the sections list (matching `TabStrip`'s 28 pt rows and 3 pt gap).
pub const ROW_H: f32 = 28.0;
pub const REACH: f32 = 1.5;
pub const SLOT_H: f32 = ROW_H + REACH * 2.0;
pub const HEAD_H: f32 = 26.0;
pub const SECTION_GAP: f32 = 12.0;
/// Outer horizontal inset for `SoftTray` and `TrayPill` (`3.0 + 5.0 = 8.0 pt` avatar spine).
pub const TRAY_PAD_X: f32 = 3.0;
/// Outer corner radius for `SoftTray` and `TrayPill` blocks.
pub const TRAY_RADIUS: f32 = 8.0;
/// Concentric corner radius for pills nested inside `SoftTray` and `TrayPill`.
pub const TRAY_INNER_RADIUS: f32 = 5.5;
/// Height of the uppercase mono legend pill straddling `TrayPill`'s top edge.
pub const PILL_HEAD_H: f32 = 16.0;
/// How far `TrayPill`'s legend pill rises above the tray's top edge.
pub const PILL_HEAD_RISE: f32 = PILL_HEAD_H * 0.5;

/// How a section is framed and separated (`⌃⌥⌘K › Side tabs › Section style`): vertical margins,
/// inner tray padding, header layout, and bottom hairline, shared by the view, overlay drag
/// preview, and hit-testing (`measure`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SectionStyle {
    /// 12 pt clear on every side, nothing drawn (#2707).
    #[default]
    Spacing,
    /// Plain inset hairline centred in the same 12 pt gap (#2816).
    Divider,
    /// Full-width 1 pt hairline fading smoothly at both ends in an even 8/1/8 pt gap.
    FadedHairline,
    /// Quiet borderless recessed tray wrapping header and tabs with concentric 5.5 pt pills.
    SoftTray,
    /// Quiet borderless recessed tray around tabs with a crisp mono legend pill on top.
    TrayPill,
    /// Nothing after a section: the next header keeps its 12 pt, loose tabs follow at once.
    LabelOnly,
}

impl SectionStyle {
    /// Whether the section wraps its content in a quiet recessed tray fill.
    pub fn has_tray(self) -> bool {
        matches!(self, Self::SoftTray | Self::TrayPill)
    }

    /// Whether the section replaces the in-flow Whisper header with a straddling top pill.
    pub fn pill_header(self) -> bool {
        matches!(self, Self::TrayPill)
    }

    /// Whether a horizontal hairline marks the end of the section.
    pub fn line(self) -> bool {
        matches!(self, Self::Divider | Self::FadedHairline)
    }

    /// How far visual chrome (the straddling pill header) extends above `block[0]`.
    pub fn top_overhang(self) -> f32 {
        if self.pill_header() { PILL_HEAD_RISE } else { 0.0 }
    }

    /// Inner vertical padding `(top, bottom)` of the section's outer block.
    pub fn pad_y(self, collapsed: bool) -> (f32, f32) {
        match self {
            Self::SoftTray => (2.0, if collapsed { 2.0 } else { 1.5 }),
            Self::TrayPill => (if collapsed { 12.0 } else { 11.5 }, if collapsed { 6.0 } else { 2.0 }),
            _ => (0.0, 0.0),
        }
    }

    /// Resting `block[0]` when a section stands first in the list.
    pub fn first_section_top(self) -> f32 {
        REACH + self.top_overhang()
    }

    /// Top margin above a section block, given whether the preceding entry was also a section and
    /// how far that entry's box extended past its last visual ground (`below`).
    pub fn above(self, prev_is_section: bool, below: Option<f32>) -> f32 {
        let Some(b) = below else {
            return self.first_section_top();
        };
        match self {
            Self::FadedHairline if prev_is_section => 0.0,
            Self::SoftTray => if prev_is_section { 8.0 - b } else { 10.0 - b },
            Self::TrayPill => 16.0 - b,
            _ => SECTION_GAP - b,
        }
    }

    /// Distance from the section's last visual ground to `block[1]`.
    pub fn trail(self, collapsed: bool) -> f32 {
        if collapsed || self.has_tray() { 0.0 } else { REACH }
    }

    /// Bottom margin after a section's block, whose box extends `trail` past its last visual
    /// ground, before loose tabs (`next_tab`) or the next section.
    pub fn after(self, next_tab: bool, trail: f32) -> f32 {
        match (self, next_tab) {
            (Self::LabelOnly, true) => (REACH - trail).max(0.0),
            (Self::FadedHairline, true) => 17.0 - trail - REACH,
            (Self::FadedHairline, false) => 15.0 - trail,
            (Self::SoftTray | Self::TrayPill, true) => 10.0 - REACH,
            (Self::SoftTray | Self::TrayPill, false) => 0.0,
            (_, true) => SECTION_GAP - trail - REACH,
            (_, false) => 0.0,
        }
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
        for s in &mut self.sections {
            s.members.retain(|m| !uids.contains(m));
        }
        self.sections.retain(|s| !s.members.is_empty());
    }

    /// Keeps only the tabs still open; whether anything went.
    pub fn retain_open(&mut self, open: &[String]) -> bool {
        let before = self.clone();
        for s in &mut self.sections {
            s.members.retain(|m| open.contains(m));
        }
        self.sections.retain(|s| !s.members.is_empty());
        *self != before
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
    let mut out = Vec::new();
    let mut placed: Vec<&str> = Vec::new();
    for u in order {
        match doc.section_of(u) {
            Some(sec) if !placed.contains(&sec.id.as_str()) => {
                placed.push(&sec.id);
                let mut sec = sec.clone();
                sec.members.retain(|m| order.contains(m));
                out.push(Item::Section(sec));
            }
            Some(_) => {}
            None => out.push(Item::Tab(u.clone())),
        }
    }
    out
}

/// `items` back to a doc (sections in list order, an empty one gone) and the tab order.
pub fn split(items: Vec<Item>) -> (Doc, Vec<String>) {
    let mut doc = Doc::default();
    let mut order = Vec::new();
    for it in items {
        match it {
            Item::Tab(u) => order.push(u),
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
    let carried = |it: &Item| matches!(it, Item::Tab(u) if uids.contains(u));
    // A place among what stays: the carried bare tabs before it no longer count.
    let top = |items: &[Item], i: usize| At::Top(i - items[..i].iter().filter(|it| carried(it)).count());
    let after = usize::from(matches!(drop, Drop::After(_)));
    let at = match drop {
        Drop::Into { id, prepend } => items.iter().any(|it| it.is_section(id)).then(|| At::In(id.clone(), if *prepend { 0 } else { usize::MAX })),
        Drop::Before(u) | Drop::After(u) => items.iter().enumerate().find_map(|(i, it)| match it {
            Item::Tab(t) if t == u => Some(top(items, i + after)),
            Item::Section(s) => s.members.iter().position(|m| m == u).map(|k| {
                let k = k + after;
                At::In(s.id.clone(), k - s.members[..k].iter().filter(|m| uids.contains(m)).count())
            }),
            Item::Tab(_) => None,
        }),
        Drop::BeforeSection(id) => items.iter().position(|it| it.is_section(id)).map(|i| top(items, i)),
        Drop::End => None,
    };
    items.retain(|it| !carried(it));
    for it in items.iter_mut() {
        if let Item::Section(s) = it {
            s.members.retain(|m| !uids.contains(m));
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
    let at = items.iter().position(|it| it.holds(first)).map_or(items.len(), |i| if matches!(items[i], Item::Section(_)) { i + 1 } else { i });
    let at = at - items[..at].iter().filter(|it| matches!(it, Item::Tab(u) if uids.contains(u))).count();
    items.retain(|it| !matches!(it, Item::Tab(u) if uids.contains(u)));
    for it in items.iter_mut() {
        if let Item::Section(s) = it {
            s.members.retain(|m| !uids.contains(m));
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
    let mut out = Vec::with_capacity(items.len());
    for it in std::mem::take(items) {
        match it {
            Item::Section(mut s) => {
                let (out_of, keep): (Vec<String>, Vec<String>) = s.members.into_iter().partition(|m| uids.contains(m));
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

/// Section `id` moved to index `to` among the list's top-level items (`0..items.len()`).
pub fn place_section(items: &mut Vec<Item>, id: &str, to: usize) {
    let Some(from) = items.iter().position(|it| it.is_section(id)) else { return };
    if from != to {
        let sec = items.remove(from);
        items.insert(to.min(items.len()), sec);
    }
}

/// One visible tab's resting position in `sidebar-sections-items` points.
#[derive(Clone, Debug, PartialEq)]
pub struct RowPos {
    pub uid: String,
    pub slot_top: f32,
    pub pill: [f32; 2],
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

    /// Style-aware visual bounds `[top, bottom]`, including any straddling top pill overhang and
    /// recessed tray bottom padding (excluding non-tray row trailing `REACH`).
    pub fn visual_span(&self, style: SectionStyle) -> [f32; 2] {
        match self {
            BlockPos::Tab(r) => r.pill,
            BlockPos::Section { block, collapsed, .. } => {
                [block[0] - style.top_overhang(), block[1] - style.trail(*collapsed)]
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

    /// Whether tab `uid` currently lies inside an expanded section.
    pub fn in_section(&self, uid: &str) -> bool {
        self.blocks.iter().any(|b| match b {
            BlockPos::Section { rows, .. } => rows.iter().any(|r| r.uid == uid),
            BlockPos::Tab(_) => false,
        })
    }
}

/// Exact positions of `items` inside `sidebar-sections-items`, matching `view/sidebar/sections`.
pub fn measure(items: &[Item], style: SectionStyle) -> Layout {
    let mut blocks = Vec::with_capacity(items.len());
    let mut y = 0.0;
    let mut below: Option<f32> = None;
    let mut prev_is_section = false;
    for (n, it) in items.iter().enumerate() {
        match it {
            Item::Tab(uid) => {
                let slot_top = y;
                let pill = [y + REACH, y + REACH + ROW_H];
                y += SLOT_H;
                below = Some(REACH);
                prev_is_section = false;
                blocks.push(BlockPos::Tab(RowPos { uid: uid.clone(), slot_top, pill }));
            }
            Item::Section(sec) => {
                y += style.above(prev_is_section, below);
                let block_top = y;
                let (pt, pb) = style.pad_y(sec.collapsed);
                y += pt;
                let head = if style.pill_header() {
                    [block_top - PILL_HEAD_RISE, block_top + PILL_HEAD_RISE]
                } else {
                    let h = [y, y + HEAD_H];
                    y += HEAD_H;
                    h
                };
                let mut rows = Vec::new();
                if !sec.collapsed {
                    if !style.pill_header() {
                        y += REACH;
                    }
                    for m in &sec.members {
                        let slot_top = y;
                        let pill = [y + REACH, y + REACH + ROW_H];
                        y += SLOT_H;
                        rows.push(RowPos { uid: m.clone(), slot_top, pill });
                    }
                }
                y += pb;
                let block_bottom = y;
                let trail = style.trail(sec.collapsed);
                if let Some(next) = items.get(n + 1) {
                    y += style.after(matches!(next, Item::Tab(_)), trail);
                }
                below = Some(trail);
                prev_is_section = true;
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

/// Lays `shown` (the tabs the sidebar lists: their index and uid, in tab order) out by `doc`.
pub fn lay(doc: &Doc, shown: &[(usize, String)]) -> Laid {
    let at = |uid: &str| shown.iter().find(|(_, u)| u == uid).map(|(i, _)| *i);
    let mut entries = Vec::new();
    let mut placed: Vec<&str> = Vec::new();
    for (i, u) in shown {
        match doc.section_of(u) {
            Some(sec) if !placed.contains(&sec.id.as_str()) => {
                placed.push(&sec.id);
                entries.push(Entry::Section(sec.clone(), sec.members.iter().filter_map(|m| at(m)).collect()));
            }
            Some(_) => {}
            None => entries.push(Entry::Tab(*i)),
        }
    }
    Laid { entries }
}
