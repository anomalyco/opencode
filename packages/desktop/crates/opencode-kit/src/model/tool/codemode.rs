//! Streaming Code Mode `metadata.toolCalls` extraction: pre-collapses up to
//! [`FLATTEN_THRESHOLD`] distinct inner calls without materializing `serde_json::Value` trees for
//! larger fan-out scripts, while recording exact counts for collapsed `Script` rows and activity
//! group labels.

use std::borrow::Cow;
use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, OnceLock};

use serde_json::{Map, Value};

use super::calls_scan::scan_input_json;
use super::{ColdStr, ToolStatus};
use super::summary::{InputScanResult, truncate_line};

/// Maximum distinct (post-dedup) inner calls flattened into synthetic timeline rows.
pub const FLATTEN_THRESHOLD: usize = 10;

pub const CODEMODE_SEARCH_TOOL: &str = "codemode_search";
pub const CODEMODE_LLM_TOOL: &str = "codemode_llm";

/// Canonical tool name after V1 rename normalization (`rules.ts` `renamed`).
pub fn current_tool_name(name: &str) -> &str {
    match name {
        "bash" => "shell",
        "task" => "subagent",
        "apply_patch" | "multiedit" => "patch",
        other => other,
    }
}

/// Splits a namespaced MCP/arbitrary tool name like `figma.get_frame` into `(namespace, method)`.
pub fn split_tool_namespace(name: &str) -> Option<(&str, &str)> {
    let dot = name.find('.')?;
    if dot == 0 || dot == name.len() - 1 {
        return None;
    }
    Some((&name[..dot], &name[dot + 1..]))
}

pub fn normalize_codemode_tool_name<'a>(raw_tool: &'a str, bun_method: Option<&str>) -> Cow<'a, str> {
    match raw_tool {
        "Bun" => match bun_method {
            Some("file") => Cow::Borrowed("read"),
            Some("write") => Cow::Borrowed("write"),
            Some("Glob" | "glob") => Cow::Borrowed("glob"),
            Some(m) => Cow::Owned(format!("Bun.{m}")),
            None => Cow::Borrowed("Bun"),
        },
        "fetch" => Cow::Borrowed("webfetch"),
        "search" => Cow::Borrowed(CODEMODE_SEARCH_TOOL),
        "agent" => Cow::Borrowed("subagent"),
        "llm" => Cow::Borrowed(CODEMODE_LLM_TOOL),
        other => Cow::Borrowed(current_tool_name(other)),
    }
}

/// Execution status of one inner tool call inside Code Mode `metadata.toolCalls`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CollapsedCallStatus {
    Running,
    Completed,
    Error,
    Interrupted,
}

impl CollapsedCallStatus {
    /// Maps an inner Code Mode call status onto [`ToolStatus`], representing `"interrupted"`
    /// as [`ToolStatus::Error`] with an aborted error payload (`syntheticTool`, `opencode#68000`).
    pub fn tool_status(self) -> ToolStatus {
        match self {
            Self::Running => ToolStatus::Running,
            Self::Completed => ToolStatus::Completed,
            Self::Error | Self::Interrupted => ToolStatus::Error,
        }
    }
}

pub(super) fn inner_status(s: &str) -> Option<CollapsedCallStatus> {
    match s {
        "running" => Some(CollapsedCallStatus::Running),
        "completed" => Some(CollapsedCallStatus::Completed),
        "error" => Some(CollapsedCallStatus::Error),
        "interrupted" => Some(CollapsedCallStatus::Interrupted),
        _ => None,
    }
}

static EMPTY_OBJ_JSON: OnceLock<Arc<str>> = OnceLock::new();
static NULL_JSON: OnceLock<Arc<str>> = OnceLock::new();

pub(crate) fn shared_raw_json(s: &str) -> Arc<str> {
    match s {
        "{}" => Arc::clone(EMPTY_OBJ_JSON.get_or_init(|| Arc::from("{}"))),
        "null" => Arc::clone(NULL_JSON.get_or_init(|| Arc::from("null"))),
        _ => Arc::from(s),
    }
}

#[inline]
pub(crate) fn is_shared_raw_json(arc: &Arc<str>) -> bool {
    EMPTY_OBJ_JSON.get().is_some_and(|s| Arc::ptr_eq(arc, s))
        || NULL_JSON.get().is_some_and(|s| Arc::ptr_eq(arc, s))
}

/// One collapsed inner call (`1..=FLATTEN_THRESHOLD` distinct calls) retained as normalized compact
/// JSON (`Arc<str>`, independent of the parent `execute` metadata buffer and discarding unpicked
/// fields such as `Bun.write` file bodies).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CollapsedCallSummary {
    pub tool: Box<str>,
    pub status: CollapsedCallStatus,
    pub count: u64,
    pub norm_input: Arc<str>,
    pub input_summary: InputScanResult,
    /// Raw JSON object of the call's own `metadata`, merged under synthetic keys when completed.
    /// Stored behind `Option<Box<ColdStr>>` so `CollapsedCallSummary` stays `<= 112 B` inline
    /// (`0 B` heap when absent) and settled `>= 512 B` inner metadata blobs zstd/deflate-compress.
    pub(crate) metadata: Option<Box<ColdStr>>,
}

impl CollapsedCallSummary {
    /// Raw JSON object of this inner call's `metadata`, decompressing on demand if cold.
    #[inline]
    pub fn metadata(&self) -> Option<Cow<'_, str>> {
        self.metadata.as_deref().map(ColdStr::as_cow)
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<CollapsedCallSummary>() <= 112);

/// Counts for `ScriptTool`'s collapsed subtitle (`script_summary` in `session-view`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecuteScriptCounts {
    pub total: usize,
    pub valid: usize,
    pub reads: usize,
    pub searches: usize,
    pub commands: usize,
    pub model_calls: usize,
    pub subagents: usize,
    pub edits: usize,
    pub namespaces: Box<[Box<str>]>,
}

/// Pre-aggregated facts for `activity::label`'s `record_script_calls` under `full_codemode`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecuteGroupFacts {
    pub any: bool,
    pub has_edit: bool,
    pub has_explore: bool,
    pub runs: usize,
    pub model_calls: usize,
    pub reads: Box<[Box<str>]>,
    pub searches: usize,
    pub web_searches: usize,
    pub pages: usize,
    pub skills: usize,
    pub tools: Box<[Box<str>]>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecuteSources {
    pub urls: Box<[Box<str>]>,
    pub hash: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ExecuteExtras {
    heap_bytes: usize,
    running_shell_commands: Box<[Box<str>]>,
    sources: Option<ExecuteSources>,
}

/// Pre-extracted summary of an `execute` call's `metadata.toolCalls`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecuteSummary {
    pub has_any_tool_str: bool,
    pub has_error_call: bool,
    pub has_running_shell: bool,
    extras: Option<Box<ExecuteExtras>>,
    pub script: ExecuteScriptCounts,
    pub group: ExecuteGroupFacts,
    /// Present when distinct collapsed calls `<= FLATTEN_THRESHOLD`; `None` once exceeded.
    pub collapsed: Option<Box<[CollapsedCallSummary]>>,
}

impl ExecuteSummary {
    pub fn running_shell_commands(&self) -> &[Box<str>] {
        self.extras.as_deref().map_or(&[], |e| &e.running_shell_commands)
    }

    pub fn sources(&self) -> Option<&ExecuteSources> {
        self.extras.as_deref()?.sources.as_ref()
    }

    pub(super) fn extras_boxed_bytes(&self) -> usize {
        self.extras.as_deref().map_or(0, |e| std::mem::size_of::<ExecuteExtras>().saturating_add(e.heap_bytes))
    }
    pub(crate) fn has_compressible(&self) -> bool {
        self.collapsed.as_deref().is_some_and(|list| {
            list.iter().any(|c| c.metadata.as_deref().is_some_and(ColdStr::can_compress))
        })
    }

    pub(crate) fn compress_in_place(&mut self) -> bool {
        let Some(list) = self.collapsed.as_deref_mut() else {
            return false;
        };
        let mut changed = false;
        for c in list {
            if let Some(meta) = c.metadata.as_deref_mut() {
                changed |= meta.compress_in_place();
            }
        }
        changed
    }

    pub(crate) fn compressed_meta_count(&self) -> u8 {
        self.collapsed.as_deref().map_or(0, |list| {
            list.iter().fold(0u8, |acc, c| {
                acc.saturating_add(u8::from(
                    c.metadata.as_deref().is_some_and(ColdStr::is_compressed),
                ))
            })
        })
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<ExecuteScriptCounts>() <= 80);
    assert!(std::mem::size_of::<ExecuteGroupFacts>() <= 88);
    assert!(std::mem::size_of::<ExecuteSummary>() <= 208);
};

#[derive(Default)]
pub(super) struct InnerQuickInput<'a> {
    pub(super) url: Option<Cow<'a, str>>,
    pub(super) method: Option<Cow<'a, str>>,
    pub(super) command: Option<Cow<'a, str>>,
    pub(super) file_path: Option<Cow<'a, str>>,
    pub(super) raw_path: Option<Cow<'a, str>>,
}

impl<'a> InnerQuickInput<'a> {
    fn from_value(v: Option<&'a Value>) -> Self {
        let Some(obj) = v.and_then(Value::as_object) else {
            return Self::default();
        };
        let get = |k: &str| obj.get(k).and_then(Value::as_str).map(Cow::Borrowed);
        Self {
            url: get("url"),
            method: get("method"),
            command: get("command"),
            file_path: get("filePath"),
            raw_path: get("path"),
        }
    }

    fn path(&self) -> Option<&str> {
        self.file_path
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| self.raw_path.as_deref().filter(|s| !s.is_empty()))
    }
}

/// Insertion-ordered deduplicated string list: linear scan for small scripts (`< 8` unique entries,
/// zero hash-table allocation), lazily promoted to an exact-match `HashSet<Box<str>>` once
/// `len >= 8` so heavy fan-out scripts dedup in O(1) with zero allocation on duplicate hits.
#[derive(Default)]
struct OrderedStrSet {
    items: Vec<Box<str>>,
    seen: Option<HashSet<Box<str>>>,
}

impl OrderedStrSet {
    const PROMOTE: usize = 8;

    fn insert(&mut self, value: &str) {
        if let Some(seen) = &mut self.seen {
            if seen.contains(value) {
                return;
            }
            let owned: Box<str> = value.into();
            seen.insert(owned.clone());
            self.items.push(owned);
            return;
        }
        if self.items.iter().any(|s| s.as_ref() == value) {
            return;
        }
        self.items.push(value.into());
        if self.items.len() >= Self::PROMOTE {
            let mut seen = HashSet::with_capacity(Self::PROMOTE * 2);
            seen.extend(self.items.iter().cloned());
            self.seen = Some(seen);
        }
    }

    fn into_boxed_slice(self) -> Box<[Box<str>]> {
        self.items.into_boxed_slice()
    }
}

fn first_trimmed_line(text: &str) -> Option<String> {
    let line = text.trim().lines().next().unwrap_or("").trim();
    (!line.is_empty()).then(|| truncate_line(line))
}

#[derive(Default)]
pub(crate) struct ExecuteSummaryBuilder {
    pub(crate) sum: ExecuteSummary,
    pub(super) mcp_app: bool,
    running_shell_commands: Vec<Box<str>>,
    has_source_step: bool,
    source_urls: Vec<Box<str>>,
    source_hasher: DefaultHasher,
    namespaces: OrderedStrSet,
    reads: OrderedStrSet,
    tools: OrderedStrSet,
    pub(super) collapsed: Option<Vec<CollapsedCallSummary>>,
}

impl ExecuteSummaryBuilder {
    pub(crate) fn new() -> Self {
        Self { collapsed: Some(Vec::new()), ..Default::default() }
    }

    fn record_group_call(&mut self, raw_tool: &str, method: Option<&str>, path: Option<&str>) {
        let mapped = if raw_tool == "Bun" {
            match method {
                Some("write") => "edit",
                Some("file") => "read",
                _ => return,
            }
        } else {
            raw_tool
        };
        let g = &mut self.sum.group;
        g.any = true;
        match current_tool_name(mapped) {
            "edit" | "write" | "patch" => g.has_edit = true,
            "shell" | "execute" => g.runs += 1,
            "read" => {
                g.has_explore = true;
                if let Some(p) = path.filter(|s| !s.is_empty()) {
                    self.reads.insert(p);
                }
            }
            "list" | "glob" | "grep" | CODEMODE_SEARCH_TOOL => {
                g.has_explore = true;
                g.searches += 1;
            }
            "websearch" => {
                g.has_explore = true;
                g.web_searches += 1;
            }
            "webfetch" => {
                g.has_explore = true;
                g.pages += 1;
            }
            "skill" => {
                g.has_explore = true;
                g.skills += 1;
            }
            CODEMODE_LLM_TOOL => g.model_calls += 1,
            other => {
                self.tools.insert(other);
            }
        }
    }

    fn record_source(&mut self, url: &str, include: bool) {
        let Some(parts) = super::output_scan::websearch_page_parts(url) else { return };
        self.has_source_step = true;
        if include {
            parts.hash(&mut self.source_hasher);
            self.source_urls.push(url.into());
        }
    }

    pub(super) fn record_websearch_sources(&mut self, status: CollapsedCallStatus, urls: &[Box<str>]) {
        self.has_source_step = true;
        if status == CollapsedCallStatus::Completed {
            for url in urls {
                self.record_source(url, true);
            }
        }
    }

    pub(super) fn push_call(
        &mut self,
        raw_tool: Option<&str>,
        raw_status: Option<&str>,
        quick: Option<InnerQuickInput<'_>>,
        raw_input_json: Option<&str>,
        raw_metadata_json: Option<&str>,
        compress: bool,
    ) {
        self.sum.script.total += 1;
        if raw_status == Some("error") {
            self.sum.has_error_call = true;
        }
        let Some(tool_str) = raw_tool else { return };
        self.sum.has_any_tool_str = true;
        let Some(status) = raw_status.and_then(inner_status) else { return };
        let parsed = if quick.is_none() {
            raw_input_json.and_then(|r| crate::json::from_str::<Value>(r).ok())
        } else {
            None
        };
        let quick = match quick {
            Some(q) => q,
            None => InnerQuickInput::from_value(parsed.as_ref()),
        };
        if tool_str == "shell"
            && status == CollapsedCallStatus::Running
            && let Some(cmd) = quick.command.as_deref()
        {
            self.running_shell_commands.push(cmd.into());
        }
        let norm_tool = normalize_codemode_tool_name(tool_str, quick.method.as_deref());
        if norm_tool == "shell" && status == CollapsedCallStatus::Running {
            self.sum.has_running_shell = true;
        }
        let sc = &mut self.sum.script;
        sc.valid += 1;
        match norm_tool.as_ref() {
            "read" => sc.reads += 1,
            "glob" | "grep" | "list" | CODEMODE_SEARCH_TOOL => sc.searches += 1,
            "shell" => sc.commands += 1,
            CODEMODE_LLM_TOOL => sc.model_calls += 1,
            "subagent" => sc.subagents += 1,
            "edit" | "write" | "patch" => sc.edits += 1,
            other => {
                if let Some((ns, _)) = split_tool_namespace(other) {
                    self.namespaces.insert(ns);
                }
            }
        }
        self.record_group_call(tool_str, quick.method.as_deref(), quick.path());
        if tool_str == "webfetch"
            && let Some(url) = quick.url.as_deref()
            && !url.contains(|c: char| c.is_whitespace() || c.is_control() || c == '\u{feff}')
        {
            self.record_source(url, matches!(status, CollapsedCallStatus::Running | CollapsedCallStatus::Completed));
        }

        let Some(list) = &mut self.collapsed else { return };
        let norm_val = normalize_execute_input_value(tool_str, parsed.as_ref());
        let norm_raw = serde_json::to_string(&norm_val).unwrap_or_else(|_| "{}".into());
        // Distinguish an explicit empty `{}` object (`Some("{}")`) from absent metadata (`None`):
        // an explicit `{}` on a repeated call clears prior metadata while still storing `None` (0 B heap).
        let raw_meta_obj = (!matches!(tool_str, "Bun" | "fetch" | "search" | "agent" | "llm"))
            .then_some(raw_metadata_json)
            .flatten()
            .map(str::trim)
            .filter(|s| s.starts_with('{'));
        let pack_meta = |s: &str| -> Option<Box<ColdStr>> {
            (s != "{}").then(|| {
                let cold = if compress {
                    ColdStr::compress_raw_json(s)
                } else {
                    ColdStr::from_raw_json_plain(s)
                };
                Box::new(cold)
            })
        };
        if let Some(prev) = list.last_mut()
            && prev.tool.as_ref() == norm_tool.as_ref()
            && *prev.norm_input == norm_raw
        {
            prev.count += 1;
            prev.status = if prev.status == CollapsedCallStatus::Running || status == CollapsedCallStatus::Running {
                CollapsedCallStatus::Running
            } else if status == CollapsedCallStatus::Interrupted {
                prev.status
            } else {
                status
            };
            if let Some(meta_str) = raw_meta_obj {
                prev.metadata = pack_meta(meta_str);
            }
            return;
        }
        if list.len() >= FLATTEN_THRESHOLD {
            self.collapsed = None;
            return;
        }
        let input_summary = scan_input_json(&norm_tool, &norm_raw);
        list.push(CollapsedCallSummary {
            tool: norm_tool.into_owned().into_boxed_str(),
            status,
            count: 1,
            norm_input: shared_raw_json(&norm_raw),
            input_summary,
            metadata: raw_meta_obj.and_then(pack_meta),
        });
    }

    pub(crate) fn finish(mut self) -> ExecuteSummary {
        if !self.running_shell_commands.is_empty() || self.has_source_step {
            let bytes = |items: &[Box<str>]| {
                items.iter().fold(std::mem::size_of_val(items), |n, s| n.saturating_add(s.len()))
            };
            self.sum.extras = Some(Box::new(ExecuteExtras {
                heap_bytes: bytes(&self.running_shell_commands).saturating_add(bytes(&self.source_urls)),
                running_shell_commands: self.running_shell_commands.into_boxed_slice(),
                sources: self.has_source_step.then(|| ExecuteSources {
                    urls: self.source_urls.into_boxed_slice(),
                    hash: self.source_hasher.finish().max(1),
                }),
            }));
        }
        self.sum.script.namespaces = self.namespaces.into_boxed_slice();
        self.sum.group.reads = self.reads.into_boxed_slice();
        self.sum.group.tools = self.tools.into_boxed_slice();
        self.sum.collapsed = self.collapsed.map(Vec::into_boxed_slice);
        self.sum
    }
}

fn normalize_execute_input_value(raw_tool: &str, raw_input: Option<&Value>) -> Value {
    let Some(input) = raw_input.filter(|v| v.is_object()) else {
        return Value::Object(Map::new());
    };
    if raw_tool == "Bun" {
        return match input["method"].as_str() {
            Some("file" | "write") => pick_json(input, &["path"]),
            Some("Glob" | "glob") => {
                let mut m = Map::new();
                if let Some(pat) = input.get("pattern").or_else(|| input.get("path")).filter(|v| !v.is_null()) {
                    m.insert("pattern".into(), pat.clone());
                }
                Value::Object(m)
            }
            _ => input.clone(),
        };
    }
    if raw_tool == "fetch" {
        return pick_json(input, &["url", "method"]);
    }
    if raw_tool == "agent" {
        let label = input["label"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        let prompt = input["prompt"].as_str().and_then(first_trimmed_line);
        let mut agent_input = input.clone();
        if let Some(desc) = label.or(prompt)
            && let Some(m) = agent_input.as_object_mut()
        {
            m.insert("description".into(), Value::String(desc));
        }
        return agent_input;
    }
    input.clone()
}

fn pick_json(input: &Value, keys: &[&str]) -> Value {
    let mut out = Map::new();
    if let Some(obj) = input.as_object() {
        for &k in keys {
            if let Some(v) = obj.get(k) {
                out.insert(k.to_owned(), v.clone());
            }
        }
    }
    Value::Object(out)
}
