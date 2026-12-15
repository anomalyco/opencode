//! Single-pass streaming scanner for tool `input` JSON and Code Mode `metadata.toolCalls`.

use std::borrow::Cow;

use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value, value::RawValue};

use super::codemode::{
    CODEMODE_LLM_TOOL, ExecuteSummary, ExecuteSummaryBuilder, InnerQuickInput, inner_status,
};
use super::summary::{
    CustomInputSummary, InputScanBuilder, InputScanResult, count_write_lines, one_line_prefix,
    truncate_line,
};
use crate::model::parse::lenient::{
    Atom, KeyStr, drain_map, drain_seq, hash64, lenient_arms, map_visitor,
};

const GENERIC_LABELS: [&str; 6] = ["description", "query", "url", "path", "pattern", "name"];

fn is_always_builtin(raw_tool: &str) -> bool {
    matches!(
        raw_tool,
        "shell"
            | "bash"
            | "execute"
            | "codemode_search"
            | "codemode_llm"
            | "edit"
            | "multiedit"
            | "write"
            | "patch"
            | "apply_patch"
            | "read"
            | "list"
            | "glob"
            | "grep"
            | "webfetch"
            | "websearch"
            | "skill"
            | "subagent"
            | "task"
            | "question"
            | "todowrite"
    )
}

fn is_short_primitive(v: &Value) -> bool {
    match v {
        Value::Null | Value::Bool(_) | Value::Number(_) => true,
        Value::String(s) => {
            s.len() <= 32 * 4 && !s.contains('\n') && (s.len() <= 32 || s.chars().count() <= 32)
        }
        _ => false,
    }
}

fn mcp_inline_preview(v: &Value) -> (Box<str>, bool) {
    match v {
        Value::Null => ("null".into(), false),
        Value::Bool(b) => (b.to_string().into_boxed_str(), false),
        Value::Number(n) => (n.to_string().into_boxed_str(), false),
        Value::String(s) => {
            let (mut clipped, over) = one_line_prefix(s, 32);
            if over {
                clipped.pop();
                clipped.push('\u{2026}');
            }
            let expand = over || s.contains('\n');
            (serde_json::to_string(&clipped).unwrap_or(clipped).into_boxed_str(), expand)
        }
        Value::Array(items) => {
            if items.is_empty() {
                return ("[]".into(), false);
            }
            if items.len() <= 3 && items.iter().all(is_short_primitive) {
                let joined = items
                    .iter()
                    .map(|x| match x {
                        Value::String(s) => serde_json::to_string(s).unwrap_or_else(|_| s.clone()),
                        other => other.to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                if joined.len() <= 30 {
                    return (format!("[{joined}]").into_boxed_str(), false);
                }
            }
            (format!("[\u{2026}{}]", items.len()).into_boxed_str(), true)
        }
        Value::Object(m) => {
            if m.is_empty() { ("{}".into(), false) } else { ("{\u{2026}}".into(), true) }
        }
    }
}

/// Maximum characters kept per pre-scanned ACP inline trigger arg (`model` / `workspace`) so
/// collapsed rows never copy or retain arbitrarily long strings.
const MAX_ACP_ARG_CHARS: usize = 128;

/// Collapsible whitespace for ACP invoke args (`model` / `workspace`): every Unicode whitespace
/// character except `\u{00A0}` (NBSP), matching `str::trim` while keeping leading, internal, and
/// trailing NBSP intact in workspace paths.
#[inline]
pub fn is_acp_arg_ws(ch: char) -> bool {
    ch.is_whitespace() && ch != '\u{00A0}'
}

/// Trims only [`is_acp_arg_ws`] from both ends of an ACP invoke arg (`model` / `workspace`),
/// preserving leading, internal, and trailing NBSP (`\u{00A0}`).
#[inline]
pub fn trim_acp_arg(s: &str) -> &str {
    s.trim_matches(is_acp_arg_ws)
}

fn acp_invoke_arg<'a>(obj: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(trim_acp_arg)
        .filter(|s| !s.is_empty() && *s != "inherit")
}

pub(super) fn acp_invoke_arg_preview(obj: &Map<String, Value>, key: &str) -> Option<Box<str>> {
    let s = acp_invoke_arg(obj, key)?;
    let mut out = String::with_capacity(key.len() + 1 + s.len().min(MAX_ACP_ARG_CHARS.saturating_mul(4)));
    out.push_str(key);
    out.push('=');
    let mut count = 0usize;
    let mut pending_space = false;
    let mut over = false;
    for ch in s.chars() {
        if is_acp_arg_ws(ch) {
            pending_space = count > 0;
            continue;
        }
        if pending_space {
            if count >= MAX_ACP_ARG_CHARS {
                over = true;
                break;
            }
            out.push(' ');
            count += 1;
            pending_space = false;
        }
        if count >= MAX_ACP_ARG_CHARS {
            over = true;
            break;
        }
        out.push(ch);
        count += 1;
    }
    if over {
        out.pop();
        out.push('\u{2026}');
    }
    Some(out.into_boxed_str())
}

pub(super) fn acp_map_has_detail(tool_name: &str, obj: &Map<String, Value>) -> bool {
    match tool_name {
        "invoke_subagent" => {
            obj.get("prompt").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty())
                || acp_invoke_arg(obj, "model").is_some()
                || acp_invoke_arg(obj, "workspace").is_some()
        }
        "manage_subagents" => obj
            .get("conversationIds")
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().any(|v| v.as_str().is_some_and(|s| !s.trim().is_empty()))),
        "manage_task" => obj.get("input").is_some_and(|v| match v {
            Value::Null => false,
            Value::String(s) => !s.trim().is_empty(),
            _ => true,
        }),
        _ => false,
    }
}

fn custom_summary(tool_name: &str, obj: &Map<String, Value>) -> CustomInputSummary {
    let arg_count = obj.len();
    let mut any_complex = arg_count > 3;
    let mut mcp_args = Vec::with_capacity(arg_count.min(3));
    for (idx, (k, v)) in obj.iter().enumerate() {
        let (preview, complex) = mcp_inline_preview(v);
        any_complex |= complex;
        if idx < 3 {
            mcp_args.push((k.as_str().into(), preview));
        }
        if idx >= 2 && any_complex {
            break;
        }
    }
    let generic_args = obj
        .iter()
        .filter(|(k, _)| !GENERIC_LABELS.contains(&k.as_str()))
        .filter_map(|(k, v)| match v {
            Value::String(s) => {
                let val = if s.len() <= 512 { Cow::Borrowed(s.as_str()) } else { Cow::Owned(one_line_prefix(s, 512).0) };
                Some(format!("{k}={val}").into_boxed_str())
            }
            Value::Number(n) => Some(format!("{k}={n}").into_boxed_str()),
            Value::Bool(b) => Some(format!("{k}={b}").into_boxed_str()),
            _ => None,
        })
        .take(3)
        .collect::<Vec<_>>()
        .into_boxed_slice();
    let (acp_model, acp_workspace) = if tool_name == "invoke_subagent" {
        (acp_invoke_arg_preview(obj, "model"), acp_invoke_arg_preview(obj, "workspace"))
    } else {
        (None, None)
    };
    CustomInputSummary {
        arg_count,
        has_complex_arg: any_complex,
        has_acp_detail: acp_map_has_detail(tool_name, obj),
        acp_model,
        acp_workspace,
        mcp_args: mcp_args.into_boxed_slice(),
        generic_args,
    }
}

struct RawInputVisitor<'a> {
    raw_tool: &'a str,
}

impl<'de> Visitor<'de> for RawInputVisitor<'_> {
    lenient_arms!(InputScanBuilder, InputScanBuilder::empty());
    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        drain_seq(seq)?;
        Ok(InputScanBuilder::empty())
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let is_edit = matches!(self.raw_tool, "edit" | "multiedit");
        let is_write = self.raw_tool == "write";
        let is_exec = self.raw_tool == "execute";
        let is_llm = matches!(self.raw_tool, "llm" | CODEMODE_LLM_TOOL);
        let is_question = self.raw_tool == "question";

        let mut scan = InputScanBuilder::empty();
        let mut old_str: Option<Cow<'de, str>> = None;
        let mut new_str: Option<Cow<'de, str>> = None;
        let mut llm_label: Option<Box<str>> = None;
        let mut llm_model: Option<Box<str>> = None;
        let mut llm_prompt: Option<Box<str>> = None;

        while let Some(k) = map.next_key::<KeyStr<'de>>()? {
            scan.empty_input = false;
            match &*k {
                "filePath" => scan.f.file_path = map.next_value::<Atom<'de>>()?.into_boxed_str(),
                "path" => scan.f.raw_path = map.next_value::<Atom<'de>>()?.into_boxed_str(),
                "pattern" => scan.f.pattern = map.next_value::<Atom<'de>>()?.into_boxed_str(),
                "include" => scan.f.include = map.next_value::<Atom<'de>>()?.into_boxed_str(),
                "query" => scan.f.query = map.next_value::<Atom<'de>>()?.into_boxed_str(),
                "namespace" => scan.f.namespace = map.next_value::<Atom<'de>>()?.into_boxed_str(),
                "command" => scan.f.command = map.next_value::<Atom<'de>>()?.into_boxed_str(),
                "description" => scan.f.description = map.next_value::<Atom<'de>>()?.into_boxed_str(),
                "prompt" => {
                    let a = map.next_value::<Atom<'de>>()?;
                    if let Some(p) = a.as_str() {
                        let line = p.lines().next().unwrap_or("").trim();
                        scan.f.prompt_title_line = Some(truncate_line(line).into_boxed_str());
                        if is_llm {
                            let l = p.trim().lines().next().unwrap_or("").trim();
                            llm_prompt = (!l.is_empty()).then(|| {
                                if l.len() > 100 {
                                    let mut it = l.char_indices();
                                    if let Some((idx, _)) = it.nth(99)
                                        && it.next().is_some()
                                    {
                                        let mut out =
                                            String::with_capacity(idx + '\u{2026}'.len_utf8());
                                        out.push_str(&l[..idx]);
                                        out.push('\u{2026}');
                                        return out.into_boxed_str();
                                    }
                                }
                                l.into()
                            });
                        }
                    } else if is_llm {
                        llm_prompt = None;
                    }
                }
                "label" if is_llm => {
                    let a = map.next_value::<Atom<'de>>()?;
                    llm_label = a.as_str().map(str::trim).filter(|s| !s.is_empty()).map(Box::from);
                }
                "model" if is_llm => {
                    let a = map.next_value::<Atom<'de>>()?;
                    llm_model = a.as_str().map(str::trim).filter(|s| !s.is_empty()).map(Box::from);
                }
                "url" => scan.f.url = map.next_value::<Atom<'de>>()?.into_boxed_str(),
                "name" => scan.f.input_name = map.next_value::<Atom<'de>>()?.into_boxed_str(),
                "id" => scan.f.input_id = map.next_value::<Atom<'de>>()?.into_boxed_str(),
                "agent" => scan.f.raw_agent = map.next_value::<Atom<'de>>()?.into_boxed_str(),
                "subagent_type" => scan.f.raw_subagent_type = map.next_value::<Atom<'de>>()?.into_boxed_str(),
                "sessionID" => {
                    scan.f.input_session_id = map.next_value::<Atom<'de>>()?.into_boxed_str().filter(|x| !x.is_empty());
                }
                "background" => scan.input_background = map.next_value::<Atom<'de>>()?.as_bool(),
                "offset" => scan.f.offset = map.next_value::<Atom<'de>>()?.as_i64(),
                "limit" => scan.f.limit = map.next_value::<Atom<'de>>()?.as_i64(),
                "questions" if is_question => scan.f.questions_len = map.next_value::<Atom<'de>>()?.seq_len(),
                "code" if is_exec => {
                    let a = map.next_value::<Atom<'de>>()?;
                    if let Some(code) = a.as_str() {
                        scan.has_code = !code.trim_end().is_empty();
                        scan.f.code_first_line = code.lines().map(str::trim).find(|l| !l.is_empty()).map(Box::from);
                    } else {
                        scan.has_code = false;
                        scan.f.code_first_line = None;
                    }
                }
                "oldString" if is_edit => {
                    old_str = match map.next_value::<Atom<'de>>()? {
                        Atom::Str(s) => Some(s),
                        _ => None,
                    };
                }
                "newString" if is_edit => {
                    new_str = match map.next_value::<Atom<'de>>()? {
                        Atom::Str(s) => Some(s),
                        _ => None,
                    };
                }
                "content" if is_write => {
                    scan.f.write_lines = map.next_value::<Atom<'de>>()?.as_str().and_then(count_write_lines);
                }
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        if is_llm {
            scan.f.llm_subtitle = llm_label.or(llm_model).or(llm_prompt);
        }
        if scan.has_non_empty_path() {
            scan.input_draws_card = if is_edit {
                old_str.zip(new_str).is_some_and(|(o, n)| o != n)
            } else if is_write {
                scan.f.write_lines.is_some()
            } else {
                false
            };
        }
        Ok(scan)
    }
}

pub(crate) fn scan_input_json(tool_name: &str, raw: &str) -> InputScanResult {
    let mut de = serde_json::Deserializer::from_str(raw);
    let mut scan = de
        .deserialize_any(RawInputVisitor { raw_tool: tool_name })
        .and_then(|res| {
            de.end()?;
            Ok(res)
        })
        .unwrap_or_else(|_| InputScanBuilder::empty());
    if !scan.empty_input
        && !is_always_builtin(tool_name)
        && let Ok(Value::Object(obj)) = crate::json::from_str::<Value>(raw)
    {
        scan.f.custom = Some(custom_summary(tool_name, &obj));
    }
    scan.input_hash = hash64(raw);
    scan.finish()
}

map_visitor!('de, InnerQuickInput<'de>, InnerQuickInput::default(), |map| {
    let mut out = InnerQuickInput::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "method" => out.method = map.next_value::<Atom<'de>>()?.into_cow(),
            "command" => out.command = map.next_value::<Atom<'de>>()?.into_cow(),
            "filePath" => out.file_path = map.next_value::<Atom<'de>>()?.into_cow(),
            "path" => out.raw_path = map.next_value::<Atom<'de>>()?.into_cow(),
            _ => { map.next_value::<IgnoredAny>()?; }
        }
    }
    Ok(out)
});

pub(crate) struct ToolCallsScan(pub(crate) Option<ExecuteSummary>);

pub(crate) struct ToolCallsScanSeed<'a> {
    pub(crate) raw_src: &'a str,
    pub(crate) splice_dead: bool,
    pub(crate) compress: bool,
    pub(crate) spliced_members: &'a mut Vec<(usize, usize)>,
}

impl<'de> de::DeserializeSeed<'de> for ToolCallsScanSeed<'_> {
    type Value = ToolCallsScan;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        struct V<'a> {
            raw_src: &'a str,
            splice_dead: bool,
            compress: bool,
            spliced_members: &'a mut Vec<(usize, usize)>,
        }
        impl<'de> Visitor<'de> for V<'_> {
            lenient_arms!(ToolCallsScan, ToolCallsScan(None));
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map)?;
                Ok(ToolCallsScan(None))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut builder = ExecuteSummaryBuilder::new();
                // Ranges of kept `toolCalls[*].metadata` entries for `<= FLATTEN_THRESHOLD`
                // scripts; committed to `spliced_members` only once flattening is disabled so
                // cold-chunk / preview round-trips still reconstruct `CollapsedCallSummary.metadata`.
                let mut deferred_meta_ranges: Vec<(usize, usize)> = Vec::new();
                while seq
                    .next_element_seed(CallItemSeed {
                        builder: &mut builder,
                        raw_src: self.raw_src,
                        splice_dead: self.splice_dead,
                        compress: self.compress,
                        spliced_members: self.spliced_members,
                        deferred_meta_ranges: &mut deferred_meta_ranges,
                    })?
                    .is_some()
                {}
                if self.splice_dead && builder.collapsed.is_none() {
                    self.spliced_members.extend(deferred_meta_ranges);
                }
                Ok(ToolCallsScan(Some(builder.finish())))
            }
        }
        d.deserialize_any(V {
            raw_src: self.raw_src,
            splice_dead: self.splice_dead,
            compress: self.compress,
            spliced_members: self.spliced_members,
        })
    }
}

struct CallItemSeed<'a> {
    builder: &'a mut ExecuteSummaryBuilder,
    raw_src: &'a str,
    splice_dead: bool,
    compress: bool,
    spliced_members: &'a mut Vec<(usize, usize)>,
    deferred_meta_ranges: &'a mut Vec<(usize, usize)>,
}

impl<'de> de::DeserializeSeed<'de> for CallItemSeed<'_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        struct ItemVisitor<'a> {
            builder: &'a mut ExecuteSummaryBuilder,
            raw_src: &'a str,
            splice_dead: bool,
            compress: bool,
            spliced_members: &'a mut Vec<(usize, usize)>,
            deferred_meta_ranges: &'a mut Vec<(usize, usize)>,
        }
        impl<'de> Visitor<'de> for ItemVisitor<'_> {
            lenient_arms!(bool, false);
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<bool, A::Error> {
                drain_seq(seq)?;
                Ok(false)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<bool, A::Error> {
                let keep_raw = self.builder.collapsed.is_some();
                let mut raw_tool: Option<Cow<'de, str>> = None;
                let mut raw_status: Option<Cow<'de, str>> = None;
                let mut input_raw: Option<&'de str> = None;
                let mut metadata_raw: Option<&'de str> = None;
                let mut meta_range: Option<(usize, usize)> = None;
                let mut quick: Option<InnerQuickInput<'de>> = None;

                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    match &*k {
                        "tool" => {
                            raw_tool = match map.next_value::<Atom<'de>>()? {
                                Atom::Str(s) => Some(s),
                                _ => None,
                            };
                        }
                        "status" => {
                            raw_status = match map.next_value::<Atom<'de>>()? {
                                Atom::Str(s) => Some(s),
                                _ => None,
                            };
                        }
                        "input" if keep_raw => {
                            input_raw = Some(map.next_value::<&'de RawValue>()?.get());
                        }
                        "input" => {
                            quick = Some(map.next_value::<InnerQuickInput<'de>>()?);
                        }
                        "output" if self.splice_dead => {
                            let rv = map.next_value::<&'de RawValue>()?;
                            if let Some(m) = super::wire_scan::find_member_range(self.raw_src, rv.get()) {
                                self.spliced_members.push(m);
                            }
                        }
                        "metadata" => {
                            let rv = map.next_value::<&'de RawValue>()?;
                            let raw = rv.get();
                            let range = self
                                .splice_dead
                                .then(|| super::wire_scan::find_member_range(self.raw_src, raw))
                                .flatten();
                            if keep_raw {
                                if let Some(prev) = meta_range.take() {
                                    self.spliced_members.push(prev);
                                }
                                metadata_raw = Some(raw);
                                meta_range = range;
                            } else if let Some(m) = range {
                                self.spliced_members.push(m);
                            }
                        }
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                let valid = raw_tool.is_some() && raw_status.as_deref().and_then(inner_status).is_some();
                let mut cleaned_meta: Option<Cow<'_, str>> = metadata_raw.map(Cow::Borrowed);
                if keep_raw
                    && valid
                    && self.splice_dead
                    && let Some(tool) = raw_tool.as_deref()
                    && super::wire_scan::splices_file_diff_meta(tool)
                    && let Some(raw_m) = metadata_raw
                    && raw_m.trim_start().starts_with('{')
                {
                    let splice_output = tool != "execute";
                    let (cleaned, inner_ranges) =
                        super::wire_scan::splice_inner_file_diff_meta(raw_m, splice_output);
                    if !inner_ranges.is_empty()
                        && let Some(off) = super::wire_scan::subslice_offset(self.raw_src, raw_m)
                    {
                        self.spliced_members
                            .extend(inner_ranges.into_iter().map(|(s, e)| (off + s, off + e)));
                    }
                    // Keep `Some("{}")` distinct from absent `None` so collapsing consecutive
                    // identical calls clears stale prior metadata and round-trips losslessly.
                    cleaned_meta = Some(cleaned);
                }
                self.builder.push_call(
                    raw_tool.as_deref(),
                    raw_status.as_deref(),
                    quick.filter(|_| valid),
                    input_raw,
                    cleaned_meta.as_deref(),
                    self.compress,
                );
                if let Some(m) = meta_range {
                    let meta_used = valid
                        && self.builder.collapsed.is_some()
                        && !matches!(raw_tool.as_deref(), Some("Bun" | "fetch" | "search" | "agent" | "llm"))
                        && metadata_raw.is_some_and(|s| s.trim().starts_with('{'));
                    if meta_used {
                        self.deferred_meta_ranges.push(m);
                    } else {
                        self.spliced_members.push(m);
                    }
                }
                Ok(true)
            }
        }
        if !d.deserialize_any(ItemVisitor {
            builder: &mut *self.builder,
            raw_src: self.raw_src,
            splice_dead: self.splice_dead,
            compress: self.compress,
            spliced_members: self.spliced_members,
            deferred_meta_ranges: self.deferred_meta_ranges,
        })? {
            self.builder.sum.script.total += 1;
        }
        Ok(())
    }
}