//! Deep accessibility snapshot builder with landmark priority budgeting, 25% reading share,
//! editable-subtree privacy boundary, sensitive-field redaction hooks, and ref preservation
//! (`packages/gui-plugins/src/browser/snapshot.ts`).

pub(crate) mod format;

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::BuildHasher;
use std::num::NonZeroU32;
use std::rc::Rc;

use serde_json::Value;

use self::format::{
    LineSpec, format_role_excerpt, indent_pad, is_simple_query, match_and_format_line, push_quoted_excerpt,
};

pub const DEFAULT_MAX_CHARS: usize = 20_000;

#[derive(Clone, Debug)]
pub struct SnapshotOptions {
    pub root: Option<i64>,
    pub depth: Option<usize>,
    pub text: Option<String>,
    pub interactive: bool,
    pub boxes: bool,
    pub max_lines: Option<usize>,
    pub max_chars: usize,
}

impl Default for SnapshotOptions {
    fn default() -> Self {
        Self {
            root: None,
            depth: None,
            text: None,
            interactive: false,
            boxes: false,
            max_lines: None,
            max_chars: DEFAULT_MAX_CHARS,
        }
    }
}

#[derive(Clone, Debug)]
pub struct SnapshotOutput {
    pub content: String,
    pub truncated: bool,
    pub refs: BTreeMap<String, i64>,
}

#[derive(Clone, Debug)]
pub(super) struct Area {
    pub id: i64,
    pub role: String,
    pub skipped: usize,
}

#[derive(Clone, Debug)]
pub(super) struct Item {
    pub area_idx: usize,
    pub keep: bool,
    pub meaningful: bool,
    pub shown: usize,
    pub parent: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReadingKind {
    Heading,
    Prose,
}

#[derive(Clone, Debug)]
pub(super) struct Line {
    pub label: String,
    pub value: Option<(String, String)>,
    pub id: Option<i64>,
    pub interactive: bool,
    pub area_idx: Option<usize>,
    pub entry_idx: Option<usize>,
    pub important: bool,
    pub deep: bool,
    pub reading: Option<ReadingKind>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
struct SnapIx(NonZeroU32);

impl SnapIx {
    #[inline]
    fn new(idx: usize) -> Option<Self> {
        u32::try_from(idx).ok()?.checked_add(1).and_then(NonZeroU32::new).map(Self)
    }

    #[inline]
    const fn get(self) -> usize {
        (self.0.get() - 1) as usize
    }
}

struct Branch {
    parent_id: Rc<str>,
    parent_name: Rc<str>,
    scope: Rc<str>,
    item: Rc<str>,
    node_idx: u32,
    level: u32,
    ordinal: u32,
    area_idx: Option<SnapIx>,
    collection_idx: Option<SnapIx>,
    entry_idx: Option<SnapIx>,
    priority: u8,
    emphasis: bool,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<Option<SnapIx>>() == 4);
    assert!(std::mem::size_of::<Branch>() <= 96);
};

/// First phase of snapshot generation: walked accessibility tree lines ready for async
/// `readableValue` (sensitive-field redaction) and optional `box` CDP lookups.
pub struct PreparedSnapshot {
    pub(super) buckets: [Vec<Line>; 6],
    pub(super) areas: Vec<Area>,
    pub(super) items: Vec<Item>,
    pub(super) opts: SnapshotOptions,
}

impl PreparedSnapshot {
    /// Backend DOM node IDs with non-empty field values that must be checked via `DESCRIBE_FIELD_JS`
    /// before printing (`value=<hidden>` unless explicitly confirmed readable).
    pub fn value_targets(&self) -> Vec<(i64, String)> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for bucket in &self.buckets {
            for line in bucket {
                if !line.deep
                    && let (Some(id), Some((_, name))) = (line.id, &line.value)
                    && seen.insert(id)
                {
                    out.push((id, name.clone()));
                }
            }
        }
        out
    }

    /// Backend DOM node IDs needing bounding boxes when `opts.boxes == true`.
    pub fn box_targets(&self) -> Vec<i64> {
        if !self.opts.boxes {
            return Vec::new();
        }
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for bucket in &self.buckets {
            for line in bucket {
                if !line.deep
                    && let Some(id) = line.id
                    && seen.insert(id)
                {
                    out.push(id);
                }
            }
        }
        out
    }
}

/// Walks a CDP `Accessibility.getFullAXTree` `nodes` array into a [`PreparedSnapshot`].
/// Never descends into editable subtrees (`snapshot.ts:101, 254`).
#[inline]
pub fn prepare_snapshot<S1: BuildHasher, S2: BuildHasher>(
    nodes: &[Value],
    opts: SnapshotOptions,
    previous: &HashMap<i64, String, S1>,
    picked: &HashMap<i64, String, S2>,
) -> Result<PreparedSnapshot, String> {
    prepare_snapshot_in(nodes, opts, &|bid| picked.get(&bid).or_else(|| previous.get(&bid)).cloned())
}

#[inline(never)]
fn prepare_snapshot_in(
    nodes: &[Value],
    opts: SnapshotOptions,
    lookup_known: &dyn Fn(i64) -> Option<String>,
) -> Result<PreparedSnapshot, String> {
    let mut index: HashMap<&str, usize> = HashMap::with_capacity(nodes.len());
    let mut root_idx: Option<usize> = if opts.root.is_none() && !nodes.is_empty() { Some(0) } else { None };
    for (i, node) in nodes.iter().enumerate() {
        if let Some(nid) = node.get("nodeId").and_then(Value::as_str) {
            index.insert(nid, i);
        }
        if let Some(want) = opts.root
            && node.get("backendDOMNodeId").and_then(Value::as_i64) == Some(want)
            && (root_idx.is_none()
                || root_idx.is_some_and(|r| nodes[r].get("ignored").and_then(Value::as_bool).unwrap_or(false)))
        {
            root_idx = Some(i);
        }
    }
    let Some(root_idx) = root_idx.and_then(|i| u32::try_from(i).ok()) else {
        return Err(
            "Element is absent from this frame's accessibility snapshot. Refresh the snapshot without ref."
                .into(),
        );
    };

    let empty: Rc<str> = Rc::from("");
    let mut pending = vec![Branch {
        node_idx: root_idx,
        level: 0,
        parent_id: Rc::clone(&empty),
        parent_name: Rc::clone(&empty),
        scope: Rc::clone(&empty),
        item: empty,
        ordinal: 1,
        emphasis: false,
        priority: 5,
        area_idx: None,
        collection_idx: None,
        entry_idx: None,
    }];
    let mut buckets: [Vec<Line>; 6] = Default::default();
    let mut areas: Vec<Area> = Vec::new();
    let mut items: Vec<Item> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut headings: HashMap<Rc<str>, Rc<str>> = HashMap::new();
    let query = opts.text.as_deref().map(str::to_lowercase);
    let simple_query = query.as_deref().is_some_and(is_simple_query);
    let mut label_buf = String::new();

    while let Some(branch) = pending.pop() {
        let node = &nodes[branch.node_idx as usize];
        let node_id = node.get("nodeId").and_then(Value::as_str).unwrap_or("");
        if !seen.insert(node_id) {
            continue;
        }
        let role_raw = ax_str(node.get("role"));
        let role_buf = sanitize_role(role_raw.as_deref().unwrap_or("node"));
        let role: &str = &role_buf;
        let name = collapse_ws(ax_str(node.get("name")).as_deref().unwrap_or(""));
        let id = node.get("backendDOMNodeId").and_then(Value::as_i64);
        let known = id.and_then(lookup_known);
        let props = extract_props(node);
        let editable = role == "textbox"
            || role == "searchbox"
            || props.editable.is_some_and(is_truthy_prop);
        let interactive = id.is_some()
            && role != "RootWebArea"
            && (editable || props.focusable.is_some_and(is_truthy_prop) || is_control(role));

        let ignored = node.get("ignored").and_then(Value::as_bool).unwrap_or(false);
        let wrapper = matches!(role, "generic" | "none" | "presentation")
            && name.is_empty()
            && !interactive
            && known.is_none()
            && node.get("value").is_none()
            && node.get("description").is_none()
            && props.is_empty();
        let visible = !ignored
            && !wrapper
            && role != "InlineTextBox"
            && !(role == "StaticText" && name.as_str() == &*branch.parent_name && known.is_none());

        let area_idx = if visible
            && let Some(bid) = id
            && (is_landmark(role) || is_collection(role))
        {
            areas.push(Area { id: bid, role: role.to_owned(), skipped: 0 });
            SnapIx::new(areas.len() - 1)
        } else {
            branch.area_idx
        };
        let collection_idx = if area_idx.is_some_and(|ai| is_collection(&areas[ai.get()].role)) {
            area_idx
        } else {
            branch.collection_idx
        };
        let priority = branch.priority.min(if visible { landmark_rank(role) } else { 5 });
        let emphasis = branch.emphasis
            || matches!(
                role,
                "heading" | "columnheader" | "rowheader" | "status" | "alert" | "alertdialog"
            );
        let inherited = headings
            .get(&branch.parent_id)
            .cloned()
            .unwrap_or_else(|| Rc::clone(&branch.scope));
        let scope: Rc<str> = if opts.interactive
            && visible
            && !name.is_empty()
            && (is_landmark(role) || is_collection(role) || role == "heading")
        {
            format_role_excerpt(role, &name)
        } else {
            Rc::clone(&inherited)
        };
        if opts.interactive && visible && role == "heading" && !name.is_empty() {
            headings.insert(Rc::clone(&branch.parent_id), Rc::clone(&scope));
        }

        let child_ids = node.get("childIds").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
        let is_item = visible && matches!(role, "row" | "listitem" | "option");
        let item_str: Rc<str> = if opts.interactive && is_item {
            let found: String;
            let item_name = if matches!(role, "row" | "listitem") && name.is_empty() {
                found = find_item_label(child_ids, nodes, &index);
                found.as_str()
            } else {
                name.as_str()
            };
            if item_name.is_empty() {
                Rc::from(format!("{role} {}", branch.ordinal))
            } else {
                format_role_excerpt(role, item_name)
            }
        } else {
            Rc::clone(&branch.item)
        };

        let entry_idx = if is_item && let Some(col_ai) = collection_idx {
            items.push(Item {
                area_idx: col_ai.get(),
                keep: false,
                meaningful: false,
                shown: 0,
                parent: branch.entry_idx.map(SnapIx::get),
            });
            SnapIx::new(items.len() - 1)
        } else {
            branch.entry_idx
        };

        let important = [props.focused, props.selected, props.checked, props.invalid]
            .into_iter()
            .flatten()
            .any(is_truthy_prop);

        if visible && let Some(ei) = entry_idx && (interactive || !name.trim().is_empty() || important) && important {
            let mut cur = Some(ei.get());
            while let Some(ci) = cur {
                items[ci].keep = true;
                cur = items[ci].parent;
            }
        }

        if visible && (!opts.interactive || interactive) {
            let max_name = if interactive { 300 } else { 160 };
            let pad = if opts.interactive { "" } else { indent_pad(branch.level as usize) };
            let context = if opts.interactive && (!inherited.is_empty() || !branch.item.is_empty()) {
                Some((&*inherited, &*branch.item))
            } else {
                None
            };
            let spec = LineSpec { pad, role, name: &name, max_name, props: &props, context };
            let matched_label = match_and_format_line(
                &spec,
                query.as_deref(),
                simple_query,
                known.as_deref(),
                &mut label_buf,
            );
            if let Some(label) = matched_label {
                if let Some(ei) = entry_idx
                    && (interactive || !name.trim().is_empty() || important)
                {
                    items[ei.get()].meaningful = true;
                }
                let value = if interactive
                    && let Some(vs) = ax_str(node.get("value"))
                    && !vs.is_empty()
                {
                    let mut quoted = String::with_capacity(2 + vs.len().min(160));
                    push_quoted_excerpt(&mut quoted, &vs, 160);
                    Some((quoted, name.clone()))
                } else {
                    None
                };
                let keep_id = if interactive
                    || known.is_some()
                    || area_idx.is_some_and(|ai| Some(areas[ai.get()].id) == id)
                {
                    id
                } else {
                    None
                };
                let reading = if interactive || role == "RootWebArea" || name.trim().is_empty() {
                    None
                } else if emphasis {
                    Some(ReadingKind::Heading)
                } else {
                    Some(ReadingKind::Prose)
                };
                let bucket_i = if role == "RootWebArea" { 0 } else { usize::from(priority.min(5)) };
                buckets[bucket_i].push(Line {
                    label,
                    value,
                    id: keep_id,
                    interactive,
                    area_idx: area_idx.map(SnapIx::get),
                    entry_idx: entry_idx.map(SnapIx::get),
                    important,
                    deep: opts.depth.is_some_and(|d| (branch.level as usize) > d),
                    reading,
                });
            }
        }

        // Privacy boundary (`snapshot.ts:254`): never descend into editable subtrees.
        if editable {
            continue;
        }

        let mut ordinal = child_ids.iter().filter_map(Value::as_str).count();
        if ordinal > 0 {
            let next_level = branch.level.saturating_add(u32::from(visible));
            let next_parent_id: Rc<str> = if visible { Rc::from(node_id) } else { Rc::clone(&branch.parent_id) };
            let next_parent_name: Rc<str> = if visible { Rc::from(name.as_str()) } else { Rc::clone(&branch.parent_name) };
            for cid in child_ids.iter().rev().filter_map(Value::as_str) {
                if let Some(&cidx) = index.get(cid)
                    && let Ok(node_idx) = u32::try_from(cidx)
                {
                    pending.push(Branch {
                        node_idx,
                        level: next_level,
                        parent_id: Rc::clone(&next_parent_id),
                        parent_name: Rc::clone(&next_parent_name),
                        scope: Rc::clone(&scope),
                        item: Rc::clone(&item_str),
                        emphasis,
                        priority,
                        area_idx,
                        collection_idx,
                        entry_idx,
                        ordinal: u32::try_from(ordinal).unwrap_or(u32::MAX),
                    });
                }
                ordinal -= 1;
            }
        }
    }

    Ok(PreparedSnapshot { buckets, areas, items, opts })
}

fn find_item_label(children: &[Value], nodes: &[Value], index: &HashMap<&str, usize>) -> String {
    let mut stack: Vec<&str> = children.iter().rev().filter_map(Value::as_str).collect();
    let mut seen: HashSet<&str> = HashSet::new();
    while let Some(cid) = stack.pop() {
        if !seen.insert(cid) {
            continue;
        }
        let Some(&idx) = index.get(cid) else { continue };
        let node = &nodes[idx];
        let role = ax_str(node.get("role")).unwrap_or_default();
        let editable = node
            .get("properties")
            .and_then(Value::as_array)
            .is_some_and(|ps| ps.iter().any(|p| p.get("name").and_then(Value::as_str) == Some("editable")));
        if is_control(&role) || is_collection(&role) || role == "row" || role == "listitem" || editable {
            continue;
        }
        let ignored = node.get("ignored").and_then(Value::as_bool).unwrap_or(false);
        let name = collapse_ws(ax_str(node.get("name")).as_deref().unwrap_or("")).trim().to_owned();
        if !ignored && !name.is_empty() {
            return name;
        }
        if let Some(arr) = node.get("childIds").and_then(Value::as_array) {
            for c in arr.iter().rev().filter_map(Value::as_str) {
                stack.push(c);
            }
        }
    }
    String::new()
}

#[derive(Default)]
pub(super) struct NodeProps<'a> {
    pub editable: Option<&'a Value>,
    pub focusable: Option<&'a Value>,
    pub checked: Option<&'a Value>,
    pub disabled: Option<&'a Value>,
    pub expanded: Option<&'a Value>,
    pub selected: Option<&'a Value>,
    pub pressed: Option<&'a Value>,
    pub focused: Option<&'a Value>,
    pub invalid: Option<&'a Value>,
    pub required: Option<&'a Value>,
    pub readonly: Option<&'a Value>,
    pub has_any: bool,
}

impl<'a> NodeProps<'a> {
    pub fn is_empty(&self) -> bool {
        !self.has_any
    }

    pub fn flags(&self) -> [(&'static str, Option<&'a Value>, bool); 9] {
        [
            ("checked", self.checked, false),
            ("disabled", self.disabled, false),
            ("expanded", self.expanded, false),
            ("selected", self.selected, false),
            ("pressed", self.pressed, false),
            ("focused", self.focused, false),
            ("invalid", self.invalid, true),
            ("required", self.required, true),
            ("readonly", self.readonly, true),
        ]
    }
}

fn ax_str(field: Option<&Value>) -> Option<Cow<'_, str>> {
    let v = field?.get("value")?;
    match v {
        Value::Null => None,
        Value::String(s) => Some(Cow::Borrowed(s.as_str())),
        other => Some(Cow::Owned(other.to_string())),
    }
}

fn extract_props(node: &Value) -> NodeProps<'_> {
    let mut props = NodeProps::default();
    if let Some(arr) = node.get("properties").and_then(Value::as_array) {
        for p in arr {
            if let (Some(k), Some(v)) = (
                p.get("name").and_then(Value::as_str),
                p.get("value").and_then(|o| o.get("value")),
            ) {
                props.has_any = true;
                match k {
                    "editable" => props.editable = Some(v),
                    "focusable" => props.focusable = Some(v),
                    "checked" => props.checked = Some(v),
                    "disabled" => props.disabled = Some(v),
                    "expanded" => props.expanded = Some(v),
                    "selected" => props.selected = Some(v),
                    "pressed" => props.pressed = Some(v),
                    "focused" => props.focused = Some(v),
                    "invalid" => props.invalid = Some(v),
                    "required" => props.required = Some(v),
                    "readonly" => props.readonly = Some(v),
                    _ => {}
                }
            }
        }
    }
    props
}

fn is_truthy_prop(v: &Value) -> bool {
    match v {
        Value::Null | Value::Bool(false) => false,
        Value::String(s) => !s.is_empty() && s != "false",
        Value::Number(n) => n.as_f64().unwrap_or(0.0) != 0.0,
        _ => true,
    }
}

fn sanitize_role(raw: &str) -> Cow<'_, str> {
    if raw.len() <= 40 && raw.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')) {
        Cow::Borrowed(raw)
    } else {
        Cow::Owned(raw.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')).take(40).collect())
    }
}

fn collapse_ws(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_ws = false;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

fn is_control(role: &str) -> bool {
    matches!(
        role,
        "button"
            | "link"
            | "textbox"
            | "searchbox"
            | "combobox"
            | "listbox"
            | "checkbox"
            | "radio"
            | "option"
            | "switch"
            | "tab"
            | "menuitem"
            | "menuitemcheckbox"
            | "menuitemradio"
            | "slider"
            | "spinbutton"
            | "treeitem"
            | "scrollbar"
    )
}

fn is_collection(role: &str) -> bool {
    matches!(role, "table" | "grid" | "treegrid" | "list" | "listbox" | "combobox" | "menu" | "tree")
}

fn is_landmark(role: &str) -> bool {
    matches!(
        role,
        "alert"
            | "dialog"
            | "alertdialog"
            | "main"
            | "form"
            | "search"
            | "region"
            | "navigation"
            | "contentinfo"
            | "banner"
            | "complementary"
    )
}

fn landmark_rank(role: &str) -> u8 {
    match role {
        "alert" | "alertdialog" | "dialog" => 1,
        "main" => 2,
        "form" | "search" => 3,
        r if is_landmark(r) => 4,
        _ => 5,
    }
}
