//! The script's Code Mode calls (`metadata.toolCalls`): the one the header names (the only call,
//! or the one that failed), and the folded `Calls` list, each call opening on its input.

use std::borrow::Cow;
use std::collections::{HashMap, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};
use std::{fmt, io, rc::Rc};

use opencode_kit::json::lenient::{KeyStr, LenientStr, map_visitor, seq_visitor};
use opencode_ui::virtual_key::{emit_index_key, format_index_key, format_u64};
use rune::{El, GrowthSpec, Tx, col, el, icon, row, text};
use serde::de::{self, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value, ser::{Formatter, PrettyFormatter}, value::RawValue};

use super::super::plain::one_line_prefix;
use super::zone::SheetPal;
use crate::{TimelineHost, disclosure::Disclosures, focus::FocusExt, palette::Pal};
use crate::{scroller::{Bar, native_bar, scroller}, style::{TOOL_CODE, UI, readable}};

pub(super) const ROW_H: f32 = 28.0;
/// Lines up with the fold rows' labels: their padding, chevron and gap.
const PAD_X: f32 = 34.0;
const PAD_Y: f32 = 4.0;
const VIRTUAL_CALLS: usize = 48;
const INPUT_INDEX_THRESHOLD: usize = 32;
/// Mirrors `execute::plan`'s preview budget so only the scalar prefix reaches `call_args_summary`.
const CALL_ARGS_MAX_CHARS: usize = 512;
const CALL_ARG_VALUE_MIN_CHARS: usize = 16;
/// One char past `execute::plan`'s 256-char cap so a whitespace boundary at char 256 keeps its
/// exact trailing space when `call_args_summary` runs `one_line_prefix(..., 256)`.
const CALL_ARG_VALUE_PREFILTER_CHARS: usize = 257;

/// Decoded `input` field: strings stay verbatim; non-strings stay compact raw JSON until expanded.
#[derive(Hash)]
pub(super) enum InputVal { Text(Box<str>), Raw(Box<str>) }
impl InputVal {
    fn as_str(&self) -> &str { match self { Self::Text(s) | Self::Raw(s) => s } }
}

pub(super) struct NamedCall {
    pub(super) tool: Rc<str>,
    /// `[k=v, …]` of the scalar inputs, for the list.
    pub(super) summary: Option<Rc<str>>,
    /// The first string input's first line, for the header.
    pub(super) title: Option<Box<str>>,
    pub(super) failed: bool,
    /// Each input as the list shows it open: strings verbatim, anything else as raw JSON.
    pub(super) input: Box<[(Box<str>, InputVal)]>,
    closed_hash: u64,
    input_hash: u64,
}

impl NamedCall {
    pub(super) fn heap_bytes(&self) -> usize {
        let base = self.tool.len()
            .saturating_add(self.summary.as_deref().map_or(0, str::len))
            .saturating_add(self.title.as_deref().map_or(0, str::len))
            .saturating_add(self.input.len().saturating_mul(std::mem::size_of::<(Box<str>, InputVal)>()));
        self.input.iter().fold(base, |acc, (k, v)| acc.saturating_add(k.len()).saturating_add(v.as_str().len()))
    }
}

struct MetaCalls<'a>(Option<&'a RawValue>);
map_visitor!('de, MetaCalls<'de>, MetaCalls(None), |map| {
    let mut tool_calls: Option<&'de RawValue> = None;
    while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
        if key.as_ref() == "toolCalls" { tool_calls = Some(map.next_value::<&'de RawValue>()?); }
        else { map.next_value::<IgnoredAny>()?; }
    }
    Ok(MetaCalls(tool_calls))
});

#[derive(Default)]
struct RawCall<'a> { tool: Option<Cow<'a, str>>, failed: bool, input: Option<&'a RawValue> }
map_visitor!('de, RawCall<'de>, RawCall::default(), |map| {
    let mut out = RawCall::default();
    while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
        match key.as_ref() {
            "tool" => out.tool = map.next_value::<LenientStr<'de>>()?.0,
            "status" => out.failed = map.next_value::<LenientStr<'de>>()?.0.as_deref() == Some("error"),
            "input" => out.input = Some(map.next_value::<&'de RawValue>()?),
            _ => { map.next_value::<IgnoredAny>()?; }
        }
    }
    Ok(out)
});

struct CallList(Vec<NamedCall>);
seq_visitor!('de, CallList, CallList(Vec::new()), |seq| {
    let mut out: Vec<NamedCall> = Vec::new();
    while let Some(raw) = seq.next_element::<RawCall<'de>>()? {
        if let Some(call) = build_named_call(raw).map_err(de::Error::custom)? { out.push(call); }
    }
    Ok(CallList(out))
});

type RawInputEntry<'a> = (Cow<'a, str>, &'a RawValue);
struct RawInputEntries<'a>(Vec<RawInputEntry<'a>>);
map_visitor!('de, RawInputEntries<'de>, RawInputEntries(Vec::new()), |map| {
    let mut out: Vec<RawInputEntry<'de>> = Vec::new();
    let mut index: Option<HashMap<Cow<'de, str>, usize>> = None;
    while let Some((KeyStr(key), val)) = map.next_entry::<KeyStr<'de>, &'de RawValue>()? {
        if let Some(by_key) = index.as_mut() {
            if let Some(&pos) = by_key.get(&key) { out[pos].1 = val; }
            else { let pos = out.len(); by_key.insert(key.clone(), pos); out.push((key, val)); }
        } else if let Some(slot) = out.iter_mut().find(|(k, _)| *k == key) {
            slot.1 = val;
        } else {
            out.push((key, val));
            if out.len() > INPUT_INDEX_THRESHOLD { index = Some(out.iter().enumerate().map(|(i, (k, _))| (k.clone(), i)).collect()); }
        }
    }
    Ok(RawInputEntries(out))
});

#[derive(Default)]
struct ParsedInput { title: Option<Box<str>>, summary: Option<Rc<str>>, input: Box<[(Box<str>, InputVal)]>, hash: u64 }

fn bump_summary_used(used: &mut usize, any: &mut bool, key_len: usize, min_val: usize) {
    *used = used.saturating_add(if *any { 2 } else { 0 }).saturating_add(key_len).saturating_add(1).saturating_add(min_val);
    *any = true;
}

fn preview_scalar(raw: &str) -> Result<Option<(Value, usize)>, serde_json::Error> {
    match raw {
        "true" => Ok(Some((Value::Bool(true), 4))),
        "false" => Ok(Some((Value::Bool(false), 5))),
        // `1` strictly lower-bounds formatted length so we never stop before `call_args_summary`.
        _ if raw.starts_with(|c: char| c == '-' || c.is_ascii_digit()) => Ok(Some((Value::Number(serde_json::from_str::<Number>(raw)?), 1))),
        _ => Ok(None),
    }
}

fn parse_input(raw_input: &str) -> Result<ParsedInput, serde_json::Error> {
    let entries = serde_json::from_str::<RawInputEntries<'_>>(raw_input)?.0;
    if entries.is_empty() { return Ok(ParsedInput::default()); }
    let (mut title, mut preview, mut summary_used, mut summary_any) = (None::<Box<str>>, Map::new(), 0usize, false);
    let mut shown: Vec<(Box<str>, InputVal)> = Vec::with_capacity(entries.len());
    let mut ih = DefaultHasher::new();
    for (key, raw_val) in entries {
        let raw = raw_val.get().trim();
        let val = if raw.starts_with('"') {
            let text = serde_json::from_str::<KeyStr<'_>>(raw)?.0.into_owned();
            if summary_used < CALL_ARGS_MAX_CHARS {
                let (pref, _) = one_line_prefix(&text, CALL_ARG_VALUE_PREFILTER_CHARS);
                if title.is_none() { title = Some(pref.char_indices().nth(200).map_or(pref.as_str(), |(i, _)| &pref[..i]).into()); }
                bump_summary_used(&mut summary_used, &mut summary_any, key.len(), pref.chars().count().min(CALL_ARG_VALUE_MIN_CHARS));
                preview.insert(key.as_ref().to_owned(), Value::String(pref));
            } else if title.is_none() {
                title = Some(one_line_prefix(&text, 200).0.into_boxed_str());
            }
            InputVal::Text(text.into_boxed_str())
        } else {
            if summary_used < CALL_ARGS_MAX_CHARS && let Some((sv, min_val)) = preview_scalar(raw)? {
                bump_summary_used(&mut summary_used, &mut summary_any, key.len(), min_val);
                preview.insert(key.as_ref().to_owned(), sv);
            }
            InputVal::Raw(Box::<str>::from(raw))
        };
        let key_box = key.into_owned().into_boxed_str();
        (key_box.as_ref(), &val).hash(&mut ih);
        shown.push((key_box, val));
    }
    // Reuse `execute::call_args_summary` on the bounded scalar preview map so summary rules stay
    // single-sourced and the crate-internal helper (plus split-wasm hook) stays live.
    let summary = if preview.is_empty() { None } else { super::super::execute::call_args_summary(&Value::Object(preview)).map(Rc::<str>::from) };
    Ok(ParsedInput { title, summary, input: shown.into_boxed_slice(), hash: ih.finish() })
}

fn build_named_call(raw: RawCall<'_>) -> Result<Option<NamedCall>, serde_json::Error> {
    let Some(tool_cow) = raw.tool else { return Ok(None) };
    let parsed = match raw.input.map(|rv| rv.get().trim()) {
        Some(s) if s.starts_with('{') => parse_input(s)?,
        _ => ParsedInput::default(),
    };
    let tool = Rc::<str>::from(tool_cow.into_owned());
    let mut h = DefaultHasher::new();
    (tool.as_ref(), raw.failed, parsed.summary.as_deref(), !parsed.input.is_empty()).hash(&mut h);
    Ok(Some(NamedCall {
        tool, summary: parsed.summary, title: parsed.title, failed: raw.failed,
        input: parsed.input, closed_hash: h.finish(), input_hash: parsed.hash,
    }))
}

pub(super) fn parse(raw_meta: &str) -> Vec<NamedCall> {
    let Ok(MetaCalls(Some(raw_calls))) = serde_json::from_str::<MetaCalls<'_>>(raw_meta) else { return Vec::new() };
    let raw_calls = raw_calls.get().trim();
    if !raw_calls.starts_with('[') { return Vec::new(); }
    let Ok(list) = serde_json::from_str::<CallList>(raw_calls) else { return Vec::new() };
    list.0
}

struct PrettySeed<'a, W> { w: &'a mut W, fmt: &'a mut PrettyFormatter<'static> }
impl<'de, W: io::Write> DeserializeSeed<'de> for PrettySeed<'_, W> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> { d.deserialize_any(self) }
}
impl<'de, W: io::Write> Visitor<'de> for PrettySeed<'_, W> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("valid JSON value") }
    fn visit_unit<E: de::Error>(self) -> Result<(), E> { self.fmt.write_null(self.w).map_err(de::Error::custom) }
    fn visit_none<E: de::Error>(self) -> Result<(), E> { self.fmt.write_null(self.w).map_err(de::Error::custom) }
    fn visit_bool<E: de::Error>(self, v: bool) -> Result<(), E> { self.fmt.write_bool(self.w, v).map_err(de::Error::custom) }
    fn visit_i64<E: de::Error>(self, v: i64) -> Result<(), E> { self.fmt.write_i64(self.w, v).map_err(de::Error::custom) }
    fn visit_u64<E: de::Error>(self, v: u64) -> Result<(), E> { self.fmt.write_u64(self.w, v).map_err(de::Error::custom) }
    fn visit_f64<E: de::Error>(self, v: f64) -> Result<(), E> {
        let res = if v.is_finite() { self.fmt.write_f64(self.w, v) } else { self.fmt.write_null(self.w) };
        res.map_err(de::Error::custom)
    }
    fn visit_str<E: de::Error>(self, v: &str) -> Result<(), E> { serde_json::to_writer(self.w, v).map_err(de::Error::custom) }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        self.fmt.begin_array(self.w).map_err(de::Error::custom)?;
        let mut first = true;
        while seq.next_element_seed(SeqElemSeed { w: self.w, fmt: self.fmt, first: &mut first })?.is_some() {}
        self.fmt.end_array(self.w).map_err(de::Error::custom)
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        self.fmt.begin_object(self.w).map_err(de::Error::custom)?;
        let mut first = true;
        while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
            self.fmt.begin_object_key(self.w, first).map_err(de::Error::custom)?;
            serde_json::to_writer(&mut *self.w, key.as_ref()).map_err(de::Error::custom)?;
            self.fmt.end_object_key(self.w).map_err(de::Error::custom)?;
            self.fmt.begin_object_value(self.w).map_err(de::Error::custom)?;
            map.next_value_seed(PrettySeed { w: self.w, fmt: self.fmt })?;
            self.fmt.end_object_value(self.w).map_err(de::Error::custom)?;
            first = false;
        }
        self.fmt.end_object(self.w).map_err(de::Error::custom)
    }
}

struct SeqElemSeed<'a, W> { w: &'a mut W, fmt: &'a mut PrettyFormatter<'static>, first: &'a mut bool }
impl<'de, W: io::Write> DeserializeSeed<'de> for SeqElemSeed<'_, W> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        self.fmt.begin_array_value(self.w, *self.first).map_err(de::Error::custom)?;
        *self.first = false;
        d.deserialize_any(PrettySeed { w: self.w, fmt: self.fmt })?;
        self.fmt.end_array_value(self.w).map_err(de::Error::custom)
    }
}

struct NewlineCounter(usize);
impl io::Write for NewlineCounter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 = self.0.saturating_add(buf.iter().filter(|&&b| b == b'\n').count());
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}

fn write_pretty_json<W: io::Write>(raw: &str, w: &mut W) -> Result<(), serde_json::Error> {
    let (mut de, mut fmt) = (serde_json::Deserializer::from_str(raw), PrettyFormatter::new());
    PrettySeed { w, fmt: &mut fmt }.deserialize(&mut de)?;
    de.end()
}

fn format_input_val(v: &InputVal) -> Cow<'_, str> {
    let raw = match v { InputVal::Text(s) => return Cow::Borrowed(s), InputVal::Raw(raw) => raw.as_ref() };
    if matches!(raw, "null" | "true" | "false" | "{}" | "[]") { return Cow::Borrowed(raw); }
    let mut buf = Vec::with_capacity(raw.len().saturating_add(raw.len() / 4));
    if write_pretty_json(raw, &mut buf).is_ok() && let Ok(pretty) = String::from_utf8(buf) { return Cow::Owned(pretty); }
    Cow::Borrowed(raw)
}

fn input_val_lines(v: &InputVal) -> usize {
    match v {
        InputVal::Text(s) => s.split('\n').count(),
        InputVal::Raw(raw) if !raw.starts_with(['{', '[']) || matches!(raw.as_ref(), "{}" | "[]") => 1,
        InputVal::Raw(raw) => {
            let mut count = NewlineCounter(1);
            if write_pretty_json(raw, &mut count).is_ok() { count.0 } else { raw.split('\n').count() }
        }
    }
}

/// The call worth naming in the header: the only one, or the last that failed.
pub(super) fn named(calls: &[NamedCall]) -> Option<&NamedCall> {
    match calls { [one] => Some(one), _ => calls.iter().rev().find(|c| c.failed) }
}

pub(super) fn natural_h(calls: &[NamedCall], is_open: &mut dyn FnMut(usize) -> bool) -> f32 {
    let open_rows: usize = calls.iter().enumerate()
        .filter(|(n, c)| !c.input.is_empty() && is_open(*n))
        .map(|(_, c)| c.input.iter().map(|(_, v)| input_val_lines(v)).sum::<usize>())
        .sum();
    2.0 * PAD_Y + calls.len() as f32 * ROW_H + open_rows as f32 * TOOL_CODE.line_px()
}

#[derive(Clone, Copy)]
struct RowState { index: usize, failed: bool, opens: bool, open: bool }
struct CollapsedRow { tool: Rc<str>, summary: Option<Rc<str>>, failed: bool, opens: bool, closed_hash: u64 }

fn list_stamp(p: &Pal, key_prefix: &str) -> u64 {
    let mut h = DefaultHasher::new();
    (p.theme, p.generation, p.dark, p.forced, p.readable).hash(&mut h);
    (p.text, p.muted, p.danger, p.v2.border_focus, p.timeline_selection).hash(&mut h);
    (opencode_ui::readability::stamp(), rune::text::font_epoch(), opencode_i18n::locale().id(), opencode_i18n::direction() as u8, key_prefix).hash(&mut h);
    h.finish()
}

fn is_call_open(expanded: &Disclosures, buf: &mut String, prefix_len: usize, n: usize) -> bool {
    let mut digits = [0u8; 20];
    buf.truncate(prefix_len);
    buf.push_str(format_u64(n as u64, &mut digits));
    expanded.contains(buf.as_str())
}

fn attach_toggle<S: TimelineHost>(line: El, n: usize, opens: bool, shared_prefix: &Rc<str>) -> El {
    if !opens { return line; }
    let prefix = Rc::clone(shared_prefix);
    line.on_press(move |s: &mut S, tx: &mut Tx| {
        tx.instant();
        let key = format!("{prefix}{n}");
        let expanded = s.expanded_mut();
        if !expanded.remove(&key) { expanded.insert(key); }
    })
}

fn memo_row(base_stamp: u64, n: usize, open: bool, closed_hash: u64, input_hash: Option<u64>, build: impl FnOnce() -> El) -> El {
    let (mut h, mut key_buf) = (DefaultHasher::new(), [0u8; 32]);
    (base_stamp, n, open, closed_hash, input_hash).hash(&mut h);
    rune::memo(format_index_key(b"call-item-", n, &mut key_buf).as_ref(), h.finish(), build)
}

fn build_virtual_rows<S: TimelineHost>(p: &Pal, base_stamp: u64, prefix: Rc<str>, calls: &[NamedCall], rows: El) -> El {
    let mut lh = DefaultHasher::new();
    (base_stamp, calls.len()).hash(&mut lh);
    let items: Rc<[CollapsedRow]> = calls.iter().map(|c| {
        c.closed_hash.hash(&mut lh);
        CollapsedRow { tool: Rc::clone(&c.tool), summary: c.summary.as_ref().map(Rc::clone), failed: c.failed, opens: !c.input.is_empty(), closed_hash: c.closed_hash }
    }).collect();
    let (count, list_version, pal) = (items.len(), lh.finish(), *p);
    rows.growth(GrowthSpec::default())
        .virtual_rows_key_with(count, ROW_H, |_: &S, n, emit| emit_index_key("call-item-", n, emit), move |_: &S, n| {
            let item = &items[n];
            memo_row(base_stamp, n, false, item.closed_hash, None, || {
                let state = RowState { index: n, failed: item.failed, opens: item.opens, open: false };
                col().w_full().child(attach_toggle::<S>(call_face(&pal, &item.tool, item.summary.as_ref(), state), n, item.opens, &prefix))
            })
        })
        .virtual_rows_version(list_version)
        .virtual_overscan(0.5, 0.25)
}

pub(super) fn list<S: TimelineHost>(s: &S, p: &Pal, sp: &SheetPal, key_prefix: &str, calls: &[NamedCall], max_h: f32) -> El {
    let mut rows = col().key("rows").w_full().py(PAD_Y);
    let (expanded, prefix_len) = (s.expanded(), key_prefix.len());
    let mut open_key = String::with_capacity(prefix_len.saturating_add(20));
    open_key.push_str(key_prefix);
    let (base_stamp, shared_prefix) = (list_stamp(p, key_prefix), Rc::<str>::from(key_prefix));
    let use_virtual = calls.len() > VIRTUAL_CALLS
        && !calls.iter().enumerate().any(|(n, c)| !c.input.is_empty() && is_call_open(expanded, &mut open_key, prefix_len, n));
    if use_virtual {
        rows = build_virtual_rows::<S>(p, base_stamp, shared_prefix, calls, rows);
    } else {
        for (n, c) in calls.iter().enumerate() {
            let opens = !c.input.is_empty();
            let open = opens && is_call_open(expanded, &mut open_key, prefix_len, n);
            let item = memo_row(base_stamp, n, open, c.closed_hash, open.then_some(c.input_hash), || {
                let state = RowState { index: n, failed: c.failed, opens, open };
                col().w_full()
                    .child(attach_toggle::<S>(call_face(p, &c.tool, c.summary.as_ref(), state), n, opens, &shared_prefix))
                    .children(open.then(|| input_face(p, c)))
            });
            rows = rows.child(item);
        }
    }
    let scrolled = scroller("execute-scroll-calls").bar(Bar::Styled(native_bar(p))).build::<S>(p, viewport_face(max_h), rows);
    col().key("calls").w_full().fill(sp.bg).child(scrolled)
}

/// One call's row: its tool, a warning glyph if it failed and, while closed, its input summary.
/// A call with input is a button; the caller attaches the toggle.
#[inline(never)]
fn call_face(p: &Pal, tool: &Rc<str>, summary: Option<&Rc<str>>, state: RowState) -> El {
    let mut key_buf = [0u8; 32];
    let mut line = row().key(format_index_key(b"call-", state.index, &mut key_buf)).w_full().min_h(ROW_H).px(PAD_X).gap(6.0).center_y();
    line = line.child(text(Rc::clone(tool)).key("name").font(UI.lh(20.0)).color(if state.failed { p.danger } else { p.text }));
    if state.failed {
        line = line.child(el().key("warn").w(14.0).center().child(icon(&rune_theme_opencode::icons::OUTLINE_HEXAGONAL_WARNING, 14.0).color(p.danger).offset(0.0, 1.0)));
    }
    if !state.open && let Some(sum) = summary {
        let args = text(Rc::clone(sum)).key("args").font(TOOL_CODE).color(p.muted).truncate_fade().shrink().min_w(0.0);
        line = line.child(if state.opens { args.group_color(p.text) } else { args });
    }
    if state.opens { line = line.role("button").expanded(state.open).radius(4.0).focus_default(p).hover_group_focus(); }
    line
}

#[inline(never)]
fn input_face(p: &Pal, c: &NamedCall) -> El {
    let mut fields = col().key("input").w_full().gap(2.0).pl(PAD_X + 13.0).pr(PAD_X).pb(6.0);
    for (k, v) in &c.input {
        fields = fields.child(row().w_full().gap(6.0)
            .child(rune::el::text_fmt(format_args!("{k}:")).font(TOOL_CODE).color(p.muted))
            .child(readable(p, text(format_input_val(v)).font(TOOL_CODE).color(p.text).wrap_anywhere()).shrink().min_w(0.0)));
    }
    fields
}

#[inline(never)]
fn viewport_face(max_h: f32) -> El {
    col().w_full().max_h(max_h).shrink().min_h(0.0)
        .focusable(true).tab_index(-1).no_focus_ring().role("region")
        .label_static(opencode_i18n::t!("rune.execute.calls"))
}
