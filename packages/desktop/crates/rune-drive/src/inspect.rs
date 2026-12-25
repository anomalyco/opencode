//! `ui.state`, `ui.snapshot` and `ui.matches` from Rune's element tree.
//!
//! One numbering serves all of them: the visible elements worth naming (a key, a label, text or a
//! role), in tree order, numbered from 1. `ui.state` lists the interactive ones with the same
//! numbers, so a semantic node's `element` is a `ui.click` target.

use std::collections::{HashMap, HashSet};

use rune::ElementInfo;
use serde_json::{Map, Value, json};

const CLICKABLE: &[&str] = &[
    "button", "link", "checkbox", "radio", "switch", "tab", "menuitem", "menuitemcheckbox", "menuitemradio", "option",
    "treeitem", "combobox", "textbox", "searchbox", "slider", "spinbutton",
];

/// An element as the protocol names it.
pub(crate) struct Node {
    pub(crate) num: u64,
    pub(crate) id: String,
    pub(crate) parent: Option<String>,
    pub(crate) role: &'static str,
    pub(crate) label: Option<String>,
    /// The visible part, in window points.
    pub(crate) rect: [f32; 4],
    focused: bool,
    focusable: bool,
    clickable: bool,
    editor: bool,
    selected: bool,
    expanded: Option<bool>,
}

impl Node {
    fn interactive(&self) -> bool {
        self.clickable || self.focusable || self.editor
    }
}

pub(crate) struct Inspected {
    pub(crate) nodes: Vec<Node>,
    editing: bool,
    texts: Vec<String>,
}

pub(crate) fn inspect(elements: &[ElementInfo]) -> Inspected {
    let shown: Vec<&ElementInfo> = elements
        .iter()
        .filter(|e| !e.inert && !e.exiting && e.visible[2] > 0.5 && e.visible[3] > 0.5 && e.opacity * e.layer_opacity > 0.01)
        .collect();
    let editing = shown.iter().any(|e| e.edit_range.is_some() || (e.focused && editor(e)));
    let texts = shown.iter().filter_map(|e| e.text.as_deref().map(plain).filter(|t| !t.trim().is_empty())).collect();
    let named: Vec<&ElementInfo> = shown.into_iter().filter(|e| e.key.is_some() || label(e).is_some() || !matches!(e.role, "" | "group" | "none" | "generic")).collect();
    let ids = ids(elements, &named);
    let mut by_path: HashMap<&str, String> = HashMap::new();
    let mut nodes = Vec::with_capacity(named.len());
    for (i, (e, id)) in named.iter().zip(ids).enumerate() {
        let mut parent = None;
        let mut path = e.path.as_str();
        while let Some((up, _)) = path.rsplit_once('/') {
            if let Some(id) = by_path.get(up) {
                parent = Some(id.clone());
                break;
            }
            path = up;
        }
        by_path.insert(e.path.as_str(), id.clone());
        let editor = editor(e);
        nodes.push(Node {
            num: i as u64 + 1,
            id,
            parent,
            role: if e.role.is_empty() { "generic" } else { e.role },
            label: label(e),
            rect: e.visible,
            focused: e.focused,
            focusable: e.focusable,
            clickable: e.focusable || CLICKABLE.contains(&e.role),
            editor,
            selected: e.item_selected,
            expanded: e.expanded,
        });
    }
    Inspected { nodes, editing, texts }
}

/// Each node's semantic id, unique in the snapshot: its key while no other node has it, else
/// `<nearest uniquely keyed ancestor>/<key>` (steady while the rest of the tree changes), else its
/// path; a clash left over gets `#2`, `#3`, … in tree order.
fn ids(elements: &[ElementInfo], named: &[&ElementInfo]) -> Vec<String> {
    let mut keys: HashMap<&str, usize> = HashMap::new();
    for key in named.iter().filter_map(|e| e.key.as_deref()).filter(|k| !k.is_empty()) {
        *keys.entry(key).or_default() += 1;
    }
    let unique = |key: &str| keys.get(key) == Some(&1);
    let key_at: HashMap<&str, &str> = elements.iter().filter_map(|e| Some((e.path.as_str(), e.key.as_deref()?))).collect();
    let scoped = |e: &ElementInfo, key: &str| {
        let mut path = e.path.as_str();
        while let Some((up, _)) = path.rsplit_once('/') {
            if let Some(owner) = key_at.get(up).filter(|k| unique(k)) {
                return Some(format!("{owner}/{key}"));
            }
            path = up;
        }
        None
    };
    let candidates: Vec<String> = named
        .iter()
        .enumerate()
        .map(|(i, e)| match e.key.as_deref().filter(|k| !k.is_empty()) {
            Some(key) if unique(key) => key.to_owned(),
            Some(key) => scoped(e, key).or_else(|| Some(e.path.clone()).filter(|p| !p.is_empty())).unwrap_or_else(|| format!("element-{}", i + 1)),
            None if !e.path.is_empty() => e.path.clone(),
            None => format!("element-{}", i + 1),
        })
        .collect();
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for id in &candidates {
        *counts.entry(id.as_str()).or_default() += 1;
    }
    // Two keyed siblings under one owner share a scoped id: both take their paths instead.
    let preferred: Vec<String> = candidates
        .iter()
        .zip(named)
        .map(|(id, e)| if counts.get(id.as_str()) > Some(&1) && e.key.is_some() && !e.path.is_empty() { e.path.clone() } else { id.clone() })
        .collect();
    let mut taken: HashSet<String> = HashSet::new();
    preferred
        .into_iter()
        .map(|id| {
            // Checks before inserting, so a free id is cloned once (not twice) and a clash
            // allocates only the suffixed candidates it tries.
            if !taken.contains(id.as_str()) {
                taken.insert(id.clone());
                return id;
            }
            let mut n = 2;
            loop {
                let unique = format!("{id}#{n}");
                if !taken.contains(unique.as_str()) {
                    taken.insert(unique.clone());
                    return unique;
                }
                n += 1;
            }
        })
        .collect()
}

fn editor(e: &ElementInfo) -> bool {
    e.edit_range.is_some() || e.caret.is_some() || matches!(e.role, "textbox" | "searchbox")
}

fn label(e: &ElementInfo) -> Option<String> {
    let text = plain(e.label.as_deref().or(e.text.as_deref())?);
    let text = text.trim();
    (!text.is_empty()).then(|| text.chars().take(240).collect())
}

/// Text as a person reads it: without the bidirectional controls that isolate a path or a name
/// in a sentence (a file name in a reply), which a script's search string never has.
fn plain(text: &str) -> String {
    text.chars().filter(|c| !matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')).collect()
}

impl Inspected {
    /// `Frontend.State`.
    pub(crate) fn state(&self) -> Value {
        let focused = self.nodes.iter().find(|n| n.focused).map(|n| n.num);
        let elements: Vec<Value> = self
            .nodes
            .iter()
            .filter(|n| n.interactive())
            .map(|n| {
                json!({
                    "id": n.id, "num": n.num,
                    "x": n.rect[0].round(), "y": n.rect[1].round(), "width": n.rect[2].round(), "height": n.rect[3].round(),
                    "focusable": n.focusable, "focused": n.focused, "clickable": n.clickable, "editor": n.editor,
                })
            })
            .collect();
        let mut focus = Map::new();
        if let Some(num) = focused {
            focus.insert("renderable".into(), num.into());
        }
        focus.insert("editor".into(), self.editing.into());
        json!({ "focused": focus, "elements": elements })
    }

    /// `Frontend.SemanticSnapshot`.
    pub(crate) fn snapshot(&self) -> Value {
        let nodes: Vec<Value> = self
            .nodes
            .iter()
            .map(|n| {
                let mut node = Map::new();
                node.insert("id".into(), n.id.clone().into());
                if let Some(parent) = &n.parent {
                    node.insert("parent".into(), parent.clone().into());
                }
                node.insert("role".into(), n.role.into());
                if let Some(label) = &n.label {
                    node.insert("label".into(), label.clone().into());
                }
                node.insert("element".into(), n.num.into());
                if n.focused {
                    node.insert("focused".into(), true.into());
                }
                if n.selected {
                    node.insert("selected".into(), true.into());
                }
                if let Some(expanded) = n.expanded {
                    node.insert("expanded".into(), expanded.into());
                }
                Value::Object(node)
            })
            .collect();
        json!({ "format": "opencode-ui-snapshot-v1", "nodes": nodes })
    }

    /// `ui.matches`: some visible text or label contains `text`.
    pub(crate) fn matches(&self, text: &str) -> bool {
        self.texts.iter().any(|t| t.contains(text)) || self.nodes.iter().any(|n| n.label.as_deref().is_some_and(|l| l.contains(text)))
    }

    pub(crate) fn by_num(&self, num: u64) -> Option<&Node> {
        self.nodes.iter().find(|n| n.num == num)
    }

    pub(crate) fn by_id(&self, id: &str) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id)
    }
}
