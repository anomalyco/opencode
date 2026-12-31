//! Pinned sessions and pin groups document model (`packages/app/src/shell/tabs/pins.ts`,
//! `pinned-area.tsx`, #64668).
//!
//! Groups exist only among pins (Arc's folders): grouping a session pins it, and unpinning removes
//! it from its group (pruning empty groups). Persisted globally in `opencode.global.dat` under
//! `"navigation.pins"` in Desktop's exact JSON shape.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use serde_json::{Value, json};

/// Minimum collection size before building a transient SipHash index.
const INDEX_THRESHOLD: usize = 8;

/// Group color palette shared with tab groups (`TAB_GROUP_COLORS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PinColor {
    Blue,
    Green,
    Orange,
    Purple,
    Pink,
    Cyan,
    Gray,
}

pub const AUTO_COLORS: [PinColor; 6] = [
    PinColor::Blue,
    PinColor::Green,
    PinColor::Orange,
    PinColor::Purple,
    PinColor::Cyan,
    PinColor::Pink,
];

const ALL_COLORS: [PinColor; 7] = [
    PinColor::Blue,
    PinColor::Green,
    PinColor::Orange,
    PinColor::Purple,
    PinColor::Pink,
    PinColor::Cyan,
    PinColor::Gray,
];

impl PinColor {
    pub fn name(self) -> &'static str {
        match self {
            PinColor::Blue => "blue",
            PinColor::Green => "green",
            PinColor::Orange => "orange",
            PinColor::Purple => "purple",
            PinColor::Pink => "pink",
            PinColor::Cyan => "cyan",
            PinColor::Gray => "gray",
        }
    }

    pub fn parse(raw: Option<&str>) -> Option<PinColor> {
        ALL_COLORS.into_iter().find(|c| Some(c.name()) == raw)
    }

    pub fn label(self) -> &'static str {
        match self {
            PinColor::Blue => t!("tabs.groups.color.blue"),
            PinColor::Green => t!("tabs.groups.color.green"),
            PinColor::Orange => t!("tabs.groups.color.orange"),
            PinColor::Purple => t!("tabs.groups.color.purple"),
            PinColor::Pink => t!("tabs.groups.color.pink"),
            PinColor::Cyan => t!("tabs.groups.color.cyan"),
            PinColor::Gray => t!("tabs.groups.color.gray"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PinRef {
    pub server: ServerKey,
    pub session_id: String,
}

impl PinRef {
    pub fn new(server: ServerKey, session_id: impl Into<String>) -> Self {
        Self { server, session_id: session_id.into() }
    }

    pub fn key(&self) -> String {
        format!("{}\0{}", self.server.as_str(), self.session_id)
    }

    pub fn uid(&self) -> String {
        session_uid(&self.server, &self.session_id)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinGroup {
    pub id: String,
    pub name: String,
    pub color: PinColor,
    pub sessions: Vec<PinRef>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PinItem {
    Session(PinRef),
    Group(PinGroup),
}

/// Persisted `navigation.pins` document (`PinsStateSchema`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PinsDoc {
    pub items: Vec<PinItem>,
    pub collapsed: BTreeMap<String, bool>,
}

impl PinsDoc {
    pub fn to_json(&self) -> Value {
        let items: Vec<Value> = self
            .items
            .iter()
            .map(|item| match item {
                PinItem::Session(r) => json!({
                    "type": "session",
                    "server": r.server.as_str(),
                    "sessionId": r.session_id,
                }),
                PinItem::Group(g) => json!({
                    "type": "group",
                    "id": g.id,
                    "name": g.name,
                    "color": g.color.name(),
                    "sessions": g.sessions.iter().map(|r| json!({
                        "server": r.server.as_str(),
                        "sessionId": r.session_id,
                    })).collect::<Vec<_>>(),
                }),
            })
            .collect();
        json!({
            "items": items,
            "collapsed": self.collapsed,
        })
    }

    pub fn from_json(v: &Value) -> Self {
        if !v.is_object() {
            return Self::default();
        }
        let items = v["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| match entry["type"].as_str()? {
                "session" => Some(PinItem::Session(PinRef::new(
                    ServerKey::new(entry["server"].as_str()?),
                    entry["sessionId"].as_str()?,
                ))),
                "group" => {
                    let sessions: Vec<PinRef> = entry["sessions"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|s| Some(PinRef::new(ServerKey::new(s["server"].as_str()?), s["sessionId"].as_str()?)))
                        .collect();
                    if sessions.is_empty() {
                        return None;
                    }
                    Some(PinItem::Group(PinGroup {
                        id: entry["id"].as_str()?.to_owned(),
                        name: entry["name"].as_str()?.to_owned(),
                        color: PinColor::parse(entry["color"].as_str())?,
                        sessions,
                    }))
                }
                _ => None,
            })
            .collect();
        let collapsed = v["collapsed"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, b)| Some((k.clone(), b.as_bool()?)))
            .collect();
        let mut doc = Self { items, collapsed };
        doc.prune_collapsed();
        doc
    }

    pub fn is_pinned(&self, r: &PinRef) -> bool {
        self.is_pinned_on(&r.server, &r.session_id)
    }

    /// Borrowed equivalent of [`Self::is_pinned`] matching `PinRef`'s `(server, session_id)` equality.
    pub fn is_pinned_on(&self, server: &ServerKey, id: &str) -> bool {
        self.refs().any(|s| s.server == *server && s.session_id == id)
    }

    /// Every pinned session in the pins' order, a group's among them (`pins.ts` `pinnedRefs`).
    pub fn refs(&self) -> impl Iterator<Item = &PinRef> {
        self.items.iter().flat_map(|item| match item {
            PinItem::Session(r) => std::slice::from_ref(r),
            PinItem::Group(g) => g.sessions.as_slice(),
        })
    }

    pub fn group_of(&self, r: &PinRef) -> Option<&PinGroup> {
        self.items.iter().find_map(|item| match item {
            PinItem::Group(g) if g.sessions.contains(r) => Some(g),
            _ => None,
        })
    }

    pub fn groups(&self) -> impl Iterator<Item = &PinGroup> {
        self.items.iter().filter_map(|item| match item {
            PinItem::Group(g) => Some(g),
            PinItem::Session(_) => None,
        })
    }

    pub fn pin(&mut self, r: PinRef) -> bool {
        if self.is_pinned(&r) {
            return false;
        }
        self.items.push(PinItem::Session(r));
        true
    }

    pub fn unpin(&mut self, r: &PinRef) -> bool {
        if !self.is_pinned(r) {
            return false;
        }
        self.items.retain_mut(|item| match item {
            PinItem::Session(s) => *s != *r,
            PinItem::Group(g) => {
                g.sessions.retain(|s| s != r);
                !g.sessions.is_empty()
            }
        });
        self.prune_collapsed();
        true
    }

    /// Puts the pins in `order` in that order, in the places they hold now, leaving every other
    /// pin where it is (New navigation's Pinned section, `shell/navigation/pin_drag.rs`).
    pub fn reorder(&mut self, order: &[PinRef]) -> bool {
        if order.len() <= 1 {
            return false;
        }
        let order_set = if order.len() > INDEX_THRESHOLD {
            let mut set: HashMap<&PinRef, bool> = HashMap::with_capacity(order.len());
            if order.iter().any(|r| set.insert(r, false).is_some()) {
                return false;
            }
            let mut matched = 0usize;
            let want = order.len();
            for r in self.refs() {
                if let Some(hit) = set.get_mut(r)
                    && !*hit
                {
                    *hit = true;
                    matched += 1;
                    if matched == want {
                        break;
                    }
                }
            }
            if matched != want {
                return false;
            }
            Some(set)
        } else {
            let distinct = order.iter().enumerate().all(|(i, r)| !order[..i].contains(r));
            if !distinct || !order.iter().all(|r| self.is_pinned(r)) {
                return false;
            }
            None
        };
        let mut next = order.iter();
        let mut changed = false;
        for item in &mut self.items {
            let slice = match item {
                PinItem::Session(r) => std::slice::from_mut(r),
                PinItem::Group(g) => g.sessions.as_mut_slice(),
            };
            for r in slice {
                let in_order = match &order_set {
                    Some(set) => set.contains_key(&*r),
                    None => order.contains(&*r),
                };
                if in_order && let Some(n) = next.next() {
                    if *n != *r {
                        *r = n.clone();
                        changed = true;
                    }
                    if next.as_slice().is_empty() {
                        return changed;
                    }
                }
            }
        }
        changed
    }

    /// Starts a new group holding `r`, placed where `r` was pinned or at the end.
    pub fn create_group(&mut self, r: PinRef, id: String, name: String, color: PinColor) -> bool {
        let pos = self
            .items
            .iter()
            .position(|item| matches!(item, PinItem::Session(s) if s == &r));
        if let Some(pos) = pos {
            self.items[pos] = PinItem::Group(PinGroup { id, name, color, sessions: vec![r] });
        } else {
            self.unpin(&r);
            self.items.push(PinItem::Group(PinGroup { id, name, color, sessions: vec![r] }));
        }
        self.prune_collapsed();
        true
    }

    /// Moves `r` into `group_id`, pinning it first if needed.
    pub fn move_to_group(&mut self, r: PinRef, group_id: &str) -> bool {
        if !self.groups().any(|g| g.id == group_id) {
            return false;
        }
        if self.group_of(&r).is_some_and(|g| g.id == group_id) {
            return false;
        }
        self.unpin(&r);
        for item in &mut self.items {
            if let PinItem::Group(g) = item
                && g.id == group_id
            {
                g.sessions.push(r);
                self.collapsed.remove(group_id);
                self.prune_collapsed();
                return true;
            }
        }
        false
    }

    /// Takes `r` out of its group and keeps it pinned right after the group.
    pub fn remove_from_group(&mut self, r: &PinRef) -> bool {
        let Some(pos) = self.items.iter().position(|item| matches!(item, PinItem::Group(g) if g.sessions.contains(r))) else {
            return false;
        };
        let loose = PinItem::Session(r.clone());
        if let PinItem::Group(g) = &mut self.items[pos] {
            g.sessions.retain(|s| s != r);
            if g.sessions.is_empty() {
                self.items[pos] = loose;
            } else {
                self.items.insert(pos + 1, loose);
            }
        }
        self.prune_collapsed();
        true
    }

    /// Dissolves `group_id`; its sessions stay pinned in place.
    pub fn ungroup(&mut self, group_id: &str) -> bool {
        let Some(pos) = self.items.iter().position(|item| matches!(item, PinItem::Group(g) if g.id == group_id)) else {
            return false;
        };
        let PinItem::Group(g) = self.items.remove(pos) else { return false };
        self.items.splice(pos..pos, g.sessions.into_iter().map(PinItem::Session));
        self.prune_collapsed();
        true
    }

    /// Removes `group_id` and unpins all of its sessions.
    pub fn unpin_group(&mut self, group_id: &str) -> bool {
        let before = self.items.len();
        self.items.retain(|item| !matches!(item, PinItem::Group(g) if g.id == group_id));
        if self.items.len() == before {
            return false;
        }
        self.prune_collapsed();
        true
    }

    pub fn rename_group(&mut self, group_id: &str, name: String) -> bool {
        for item in &mut self.items {
            if let PinItem::Group(g) = item
                && g.id == group_id
                && g.name != name
            {
                g.name = name;
                return true;
            }
        }
        false
    }

    pub fn recolor_group(&mut self, group_id: &str, color: PinColor) -> bool {
        for item in &mut self.items {
            if let PinItem::Group(g) = item
                && g.id == group_id
                && g.color != color
            {
                g.color = color;
                return true;
            }
        }
        false
    }

    /// Accordion toggle (`toggleGroup`): expanding one group collapses the rest; clicking an open
    /// group collapses all.
    pub fn toggle_group(&mut self, group_id: &str) -> bool {
        let was_open = !self.collapsed.get(group_id).copied().unwrap_or(false);
        let mut group_count = 0usize;
        let mut matches = true;
        for g in self.groups() {
            group_count += 1;
            if self.collapsed.get(&g.id).copied() != Some(was_open || g.id != group_id) {
                matches = false;
                break;
            }
        }
        if matches && self.collapsed.len() <= group_count && self.all_collapsed_known(group_count) {
            return false;
        }
        let mut next = BTreeMap::new();
        for g in self.groups() {
            next.insert(g.id.clone(), was_open || g.id != group_id);
        }
        self.collapsed = next;
        true
    }

    pub fn next_color(&self) -> PinColor {
        let mut used = 0u8;
        let mut count = 0usize;
        for g in self.groups() {
            count += 1;
            used |= 1u8 << (g.color as u8);
        }
        AUTO_COLORS
            .into_iter()
            .find(|c| used & (1u8 << (*c as u8)) == 0)
            .unwrap_or(AUTO_COLORS[count % AUTO_COLORS.len()])
    }

    pub fn next_name(&self) -> String {
        let mut count = 0usize;
        let mut scratch = String::new();
        let mut stack = [0u8; 64];
        let taken: BTreeSet<Cow<'_, str>> = self
            .groups()
            .map(|g| {
                count += 1;
                let trimmed = g.name.trim();
                if trimmed.bytes().all(|b| b.is_ascii() && !b.is_ascii_uppercase()) {
                    Cow::Borrowed(trimmed)
                } else {
                    Cow::Owned(fold_group_name(trimmed, &mut stack, &mut scratch).to_owned())
                }
            })
            .collect();
        for n in 1..=count + 1 {
            let candidate = t!("tabs.groups.unnamed", number = n);
            let needle = fold_group_name(candidate.trim(), &mut stack, &mut scratch);
            if !taken.contains(needle) {
                return candidate;
            }
        }
        t!("tabs.groups.unnamed", number = count + 1)
    }

    fn all_collapsed_known(&self, group_count: usize) -> bool {
        if self.collapsed.is_empty() {
            return true;
        }
        let ids = GroupIds::new(&self.items, group_count, self.collapsed.len());
        self.collapsed.keys().all(|id| ids.contains(id.as_str()))
    }

    fn prune_collapsed(&mut self) {
        if self.collapsed.is_empty() {
            return;
        }
        let group_count =
            self.items.iter().filter(|item| matches!(item, PinItem::Group(_))).count();
        if group_count == 0 {
            self.collapsed.clear();
            return;
        }
        let ids = GroupIds::new(&self.items, group_count, self.collapsed.len());
        self.collapsed.retain(|id, _| ids.contains(id.as_str()));
    }
}

/// Borrowed group-ID lookup: inline stack array when `group_count <= INDEX_THRESHOLD` (avoiding
/// `O(|items| · |collapsed|)` when loose pins outnumber groups), transient SipHash `HashSet` when
/// both sides exceed `INDEX_THRESHOLD`, or linear scan when `probes <= INDEX_THRESHOLD`.
enum GroupIds<'a> {
    Small { ids: [&'a str; INDEX_THRESHOLD], len: usize },
    Set(HashSet<&'a str>),
    Scan(&'a [PinItem]),
}

impl<'a> GroupIds<'a> {
    fn new(items: &'a [PinItem], group_count: usize, probes: usize) -> Self {
        if group_count <= INDEX_THRESHOLD {
            let mut ids = [""; INDEX_THRESHOLD];
            let mut len = 0usize;
            for item in items {
                if let PinItem::Group(g) = item
                    && len < ids.len()
                {
                    ids[len] = g.id.as_str();
                    len += 1;
                    if len == group_count {
                        break;
                    }
                }
            }
            Self::Small { ids, len }
        } else if probes > INDEX_THRESHOLD {
            let mut set = HashSet::with_capacity(group_count);
            for item in items {
                if let PinItem::Group(g) = item {
                    set.insert(g.id.as_str());
                }
            }
            Self::Set(set)
        } else {
            Self::Scan(items)
        }
    }

    fn contains(&self, id: &str) -> bool {
        match self {
            Self::Small { ids, len } => ids[..*len].contains(&id),
            Self::Set(set) => set.contains(id),
            Self::Scan(items) => {
                items.iter().any(|item| matches!(item, PinItem::Group(g) if g.id == id))
            }
        }
    }
}

/// Session `id` on `server` as tabs and inbox rows name it (`Tab::uid`).
///
/// Mirrors `apps/desktop/src/shell/tabs/mod.rs:244-246, 263-265` so `PinRef::uid` stays
/// byte-for-byte identical without depending on `opencode-desktop`.
fn session_uid(server: &ServerKey, id: &str) -> String {
    if server.is_sidecar() {
        id.to_owned()
    } else {
        format!("{id}~{:08x}", fnv(server.as_str()))
    }
}

fn fnv(text: &str) -> u32 {
    text.bytes().fold(0x811c_9dc5, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193))
}

/// Lowercases a trimmed group name without `opencode-search`, matching `str::to_lowercase`
/// (including contextual Greek final sigma `Σ` -> `ς` vs `σ`).
fn fold_group_name<'a>(
    trimmed: &'a str,
    stack: &'a mut [u8; 64],
    scratch: &'a mut String,
) -> &'a str {
    if trimmed.is_ascii() && trimmed.len() <= stack.len() {
        let len = trimmed.len();
        stack[..len].copy_from_slice(trimmed.as_bytes());
        stack[..len].make_ascii_lowercase();
        std::str::from_utf8(&stack[..len]).unwrap_or(trimmed)
    } else if trimmed.contains('Σ') {
        // Contextual final sigma (`Σ` -> `ς` vs `σ`) requires whole-string lowercasing.
        *scratch = trimmed.to_lowercase();
        scratch.as_str()
    } else {
        scratch.clear();
        scratch.extend(trimmed.chars().flat_map(char::to_lowercase));
        scratch.as_str()
    }
}
