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
    Atom, KeyStr, drain_map, drain_seq, hash64_str, lenient_arms, map_visitor,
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

fn custom_summary(obj: &Map<String, Value>) -> CustomInputSummary {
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
    CustomInputSummary {
        arg_count,
        has_complex_arg: any_complex,
        mcp_args: mcp_args.into_boxed_slice(),
        generic_args,
    }
}

#[derive(Clone, Copy)]
struct RawInputFlags {
    shell: bool,
    edit: bool,
    write: bool,
    exec: bool,
    llm: bool,
    question: bool,
}

#[derive(Clone, Copy)]
enum RawInputField {
    FilePath,
    Path,
    Pattern,
    Include,
    Query,
    Namespace,
    Command,
    Description,
    Prompt,
    Label,
    Model,
    Url,
    Name,
    Id,
    Agent,
    SubagentType,
    SessionId,
    Background,
    Persistent,
    Offset,
    Limit,
    Questions,
    Code,
    OldString,
    NewString,
    Content,
}

struct RawInputState<'de> {
    flags: RawInputFlags,
    scan: InputScanBuilder,
    persistent: Option<bool>,
    old_str: Option<Cow<'de, str>>,
    new_str: Option<Cow<'de, str>>,
    llm_label: Option<Box<str>>,
    llm_model: Option<Box<str>>,
    llm_prompt: Option<Box<str>>,
}

impl<'de> RawInputState<'de> {
    #[inline(never)]
    fn new(raw_tool: &str) -> Self {
        Self {
            flags: RawInputFlags {
                shell: matches!(raw_tool, "shell" | "bash"),
                edit: matches!(raw_tool, "edit" | "multiedit"),
                write: raw_tool == "write",
                exec: raw_tool == "execute",
                llm: matches!(raw_tool, "llm" | CODEMODE_LLM_TOOL),
                question: raw_tool == "question",
            },
            scan: InputScanBuilder::empty(),
            persistent: None,
            old_str: None,
            new_str: None,
            llm_label: None,
            llm_model: None,
            llm_prompt: None,
        }
    }

    #[inline(never)]
    fn classify_key(&self, key: &str) -> Option<RawInputField> {
        match key {
            "filePath" => Some(RawInputField::FilePath),
            "path" => Some(RawInputField::Path),
            "pattern" => Some(RawInputField::Pattern),
            "include" => Some(RawInputField::Include),
            "query" => Some(RawInputField::Query),
            "namespace" => Some(RawInputField::Namespace),
            "command" => Some(RawInputField::Command),
            "description" => Some(RawInputField::Description),
            "prompt" => Some(RawInputField::Prompt),
            "label" if self.flags.llm => Some(RawInputField::Label),
            "model" if self.flags.llm => Some(RawInputField::Model),
            "url" => Some(RawInputField::Url),
            "name" => Some(RawInputField::Name),
            "id" => Some(RawInputField::Id),
            "agent" => Some(RawInputField::Agent),
            "subagent_type" => Some(RawInputField::SubagentType),
            "sessionID" => Some(RawInputField::SessionId),
            "background" => Some(RawInputField::Background),
            "persistent" if self.flags.shell => Some(RawInputField::Persistent),
            "offset" => Some(RawInputField::Offset),
            "limit" => Some(RawInputField::Limit),
            "questions" if self.flags.question => Some(RawInputField::Questions),
            "code" if self.flags.exec => Some(RawInputField::Code),
            "oldString" if self.flags.edit => Some(RawInputField::OldString),
            "newString" if self.flags.edit => Some(RawInputField::NewString),
            "content" if self.flags.write => Some(RawInputField::Content),
            _ => None,
        }
    }

    #[inline(never)]
    fn apply(&mut self, field: RawInputField, atom: Atom<'de>) {
        match field {
            RawInputField::FilePath => self.scan.f.file_path = atom.into_boxed_str(),
            RawInputField::Path => self.scan.f.raw_path = atom.into_boxed_str(),
            RawInputField::Pattern => self.scan.f.pattern = atom.into_boxed_str(),
            RawInputField::Include => self.scan.f.include = atom.into_boxed_str(),
            RawInputField::Query => self.scan.f.query = atom.into_boxed_str(),
            RawInputField::Namespace => self.scan.f.namespace = atom.into_boxed_str(),
            RawInputField::Command => self.scan.f.command = atom.into_boxed_str(),
            RawInputField::Description => self.scan.f.description = atom.into_boxed_str(),
            RawInputField::Prompt => {
                if let Some(p) = atom.as_str() {
                    let line = p.lines().next().unwrap_or("").trim();
                    self.scan.f.prompt_title_line = Some(truncate_line(line).into_boxed_str());
                    if self.flags.llm {
                        let l = p.trim().lines().next().unwrap_or("").trim();
                        self.llm_prompt = (!l.is_empty()).then(|| {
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
                } else if self.flags.llm {
                    self.llm_prompt = None;
                }
            }
            RawInputField::Label => {
                self.llm_label = atom.as_str().map(str::trim).filter(|s| !s.is_empty()).map(Box::from);
            }
            RawInputField::Model => {
                self.llm_model = atom.as_str().map(str::trim).filter(|s| !s.is_empty()).map(Box::from);
            }
            RawInputField::Url => self.scan.f.url = atom.into_boxed_str(),
            RawInputField::Name => self.scan.f.input_name = atom.into_boxed_str(),
            RawInputField::Id => self.scan.f.input_id = atom.into_boxed_str(),
            RawInputField::Agent => self.scan.f.raw_agent = atom.into_boxed_str(),
            RawInputField::SubagentType => self.scan.f.raw_subagent_type = atom.into_boxed_str(),
            RawInputField::SessionId => {
                self.scan.f.input_session_id = atom.into_boxed_str().filter(|x| !x.is_empty());
            }
            RawInputField::Background => self.scan.input_background = atom.as_bool(),
            RawInputField::Persistent => self.persistent = atom.as_bool(),
            RawInputField::Offset => self.scan.f.offset = atom.as_i64(),
            RawInputField::Limit => self.scan.f.limit = atom.as_i64(),
            RawInputField::Questions => self.scan.f.questions_len = atom.seq_len(),
            RawInputField::Code => {
                if let Some(code) = atom.as_str() {
                    self.scan.has_code = !code.trim_end().is_empty();
                    self.scan.f.code_first_line = first_code_line(code).map(Box::from);
                } else {
                    self.scan.has_code = false;
                    self.scan.f.code_first_line = None;
                }
            }
            RawInputField::OldString => self.old_str = atom.into_cow(),
            RawInputField::NewString => self.new_str = atom.into_cow(),
            RawInputField::Content => {
                self.scan.f.write_lines = atom.as_str().and_then(count_write_lines);
            }
        }
    }

    #[inline(never)]
    fn finish(mut self) -> InputScanBuilder {
        if self.flags.shell {
            // `persistent: true` implies `background: true` (`packages/core/src/tool/plugin/shell.ts`).
            self.scan.input_background = match (self.scan.input_background, self.persistent) {
                (Some(true), _) | (_, Some(true)) => Some(true),
                (Some(false), _) | (_, Some(false)) => Some(false),
                (None, None) => None,
            };
        }
        if self.flags.llm {
            self.scan.f.llm_subtitle = self.llm_label.or(self.llm_model).or(self.llm_prompt);
        }
        if self.scan.has_non_empty_path() {
            self.scan.input_draws_card = if self.flags.edit {
                self.old_str.zip(self.new_str).is_some_and(|(o, n)| o != n)
            } else if self.flags.write {
                self.scan.f.write_lines.is_some()
            } else {
                false
            };
        }
        self.scan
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
        let mut state = RawInputState::new(self.raw_tool);
        while let Some(k) = map.next_key::<KeyStr<'de>>()? {
            state.scan.empty_input = false;
            match state.classify_key(&k) {
                Some(field) => state.apply(field, map.next_value::<Atom<'de>>()?),
                None => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(state.finish())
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
        scan.f.custom = Some(custom_summary(&obj));
    }
    scan.input_hash = hash64_str(raw);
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

#[derive(serde::Deserialize)]
struct AppMetadata<'a> {
    #[serde(borrow, rename = "mcpApp")]
    app: Option<&'a RawValue>,
}

fn has_app(raw: &str) -> bool {
    // In RFC 8259 JSON, only `\uXXXX` escapes can spell the ASCII letters of `"mcpApp"`.
    (raw.contains("mcpApp") || raw.contains("\\u"))
        && serde_json::from_str::<AppMetadata<'_>>(raw)
            .is_ok_and(|meta| meta.app.is_some_and(|app| app.get().starts_with('{')))
}

pub(crate) struct ToolCallsScan(pub(crate) Option<ExecuteSummary>, pub(crate) bool);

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
            lenient_arms!(ToolCallsScan, ToolCallsScan(None, false));
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map)?;
                Ok(ToolCallsScan(None, false))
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
                let app = builder.mcp_app;
                Ok(ToolCallsScan(Some(builder.finish()), app))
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

#[derive(Default)]
struct CallItemState<'de> {
    keep_raw: bool,
    raw_tool: Option<Cow<'de, str>>,
    raw_status: Option<Cow<'de, str>>,
    input_raw: Option<&'de str>,
    metadata_raw: Option<&'de str>,
    meta_range: Option<(usize, usize)>,
    quick: Option<InnerQuickInput<'de>>,
}

#[inline(never)]
fn record_call_metadata<'de>(
    ctx: &mut CallItemSeed<'_>,
    state: &mut CallItemState<'de>,
    raw: &'de str,
) {
    // App views also consume raw metadata beyond the flattening threshold.
    let app = has_app(raw);
    ctx.builder.mcp_app |= app;
    let range = (ctx.splice_dead && !app)
        .then(|| super::wire_scan::find_member_range(ctx.raw_src, raw))
        .flatten();
    if state.keep_raw {
        if let Some(prev) = state.meta_range.take() {
            ctx.spliced_members.push(prev);
        }
        state.metadata_raw = Some(raw);
        state.meta_range = range;
    } else if let Some(m) = range {
        ctx.spliced_members.push(m);
    }
}

#[inline(never)]
fn finish_call_item(ctx: &mut CallItemSeed<'_>, state: CallItemState<'_>) {
    let valid =
        state.raw_tool.is_some() && state.raw_status.as_deref().and_then(inner_status).is_some();
    let mut cleaned_meta: Option<Cow<'_, str>> = state.metadata_raw.map(Cow::Borrowed);
    if state.keep_raw
        && valid
        && ctx.splice_dead
        && let Some(tool) = state.raw_tool.as_deref()
        && super::wire_scan::splices_file_diff_meta(tool)
        && let Some(raw_m) = state.metadata_raw
        && raw_m.trim_start().starts_with('{')
    {
        let splice_output = tool != "execute";
        let (cleaned, inner_ranges) =
            super::wire_scan::splice_inner_file_diff_meta(raw_m, splice_output);
        if !inner_ranges.is_empty()
            && let Some(off) = super::wire_scan::subslice_offset(ctx.raw_src, raw_m)
        {
            ctx.spliced_members
                .extend(inner_ranges.into_iter().map(|(s, e)| (off + s, off + e)));
        }
        // Keep `Some("{}")` distinct from absent `None` so collapsing consecutive
        // identical calls clears stale prior metadata and round-trips losslessly.
        cleaned_meta = Some(cleaned);
    }
    ctx.builder.push_call(
        state.raw_tool.as_deref(),
        state.raw_status.as_deref(),
        state.quick.filter(|_| valid),
        state.input_raw,
        cleaned_meta.as_deref(),
        ctx.compress,
    );
    if let Some(m) = state.meta_range {
        let meta_used = valid
            && ctx.builder.collapsed.is_some()
            && !matches!(
                state.raw_tool.as_deref(),
                Some("Bun" | "fetch" | "search" | "agent" | "llm")
            )
            && state.metadata_raw.is_some_and(|s| s.trim().starts_with('{'));
        if meta_used {
            ctx.deferred_meta_ranges.push(m);
        } else {
            ctx.spliced_members.push(m);
        }
    }
}

impl<'de> de::DeserializeSeed<'de> for CallItemSeed<'_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(mut self, d: D) -> Result<(), D::Error> {
        struct ItemVisitor<'a, 'b>(&'a mut CallItemSeed<'b>);
        impl<'de> Visitor<'de> for ItemVisitor<'_, '_> {
            lenient_arms!(bool, false);
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<bool, A::Error> {
                drain_seq(seq)?;
                Ok(false)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<bool, A::Error> {
                let mut state = CallItemState {
                    keep_raw: self.0.builder.collapsed.is_some(),
                    ..Default::default()
                };
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    match &*k {
                        "tool" => state.raw_tool = map.next_value::<Atom<'de>>()?.into_cow(),
                        "status" => state.raw_status = map.next_value::<Atom<'de>>()?.into_cow(),
                        "input" if state.keep_raw => {
                            state.input_raw = Some(map.next_value::<&'de RawValue>()?.get());
                        }
                        "input" => state.quick = Some(map.next_value::<InnerQuickInput<'de>>()?),
                        "output" if self.0.splice_dead => {
                            let rv = map.next_value::<&'de RawValue>()?;
                            super::wire_scan::push_member_range(
                                self.0.raw_src,
                                rv.get(),
                                self.0.spliced_members,
                            );
                        }
                        "metadata" => {
                            let rv = map.next_value::<&'de RawValue>()?;
                            record_call_metadata(self.0, &mut state, rv.get());
                        }
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                finish_call_item(self.0, state);
                Ok(true)
            }
        }
        if !d.deserialize_any(ItemVisitor(&mut self))? {
            self.builder.sum.script.total += 1;
        }
        Ok(())
    }
}

// Mirrors `OPENER` and `trimCloser` in `packages/core/src/codemode/input-blocks.ts`.
fn first_code_line(code: &str) -> Option<&str> {
    let mut lines = code.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line));
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(tag) = parse_input_block_tag(trimmed) {
            lines.find(|next| next.trim_end_matches([' ', '\t']) == tag)?;
            continue;
        }
        return Some(trimmed);
    }
    None
}

fn parse_input_block_tag(line: &str) -> Option<&str> {
    let rest = line.trim_start().strip_prefix("//")?.trim_start();
    let rest = rest.strip_prefix("@input:")?.trim_start();
    let (_, rest) = split_ident(rest)?;
    let rest = rest.trim_start().strip_prefix("<<")?.trim_start();
    let (quote, rest) = match rest.as_bytes().first().copied() {
        Some(q @ (b'\'' | b'"')) => (Some(q as char), &rest[1..]),
        _ => (None, rest),
    };
    let (tag, rest) = split_ident(rest)?;
    let rest = match quote {
        Some(q) => rest.strip_prefix(q)?,
        None => rest,
    };
    rest.trim().is_empty().then_some(tag)
}

fn split_ident(s: &str) -> Option<(&str, &str)> {
    let bytes = s.as_bytes();
    let first = *bytes.first()?;
    if !(first.is_ascii_alphabetic() || first == b'_' || first == b'$') {
        return None;
    }
    let end =
        bytes.iter().position(|&b| !(b.is_ascii_alphanumeric() || b == b'_' || b == b'$')).unwrap_or(bytes.len());
    Some(s.split_at(end))
}