//! Second phase of snapshot generation: landmark/reading budgeting, fail-closed field values,
//! ref assignment, and truncation guidance footer (`snapshot.ts:280-440`).

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::hash::BuildHasher;
use std::rc::Rc;

use serde_json::Value;

use super::{Area, Line, NodeProps, PreparedSnapshot, ReadingKind, SnapshotOutput};

trait SnapshotLookup {
    fn is_readable(&self, id: i64) -> bool;
    fn box_text(&self, id: i64) -> Option<&str>;
    fn known_ref(&self, id: i64) -> Option<&str>;
    fn next_ref(&mut self) -> String;
}

const _: Option<&dyn SnapshotLookup> = None;

struct FinishLookup<'a, S1, S2, S3, S4, F> {
    readable: &'a HashMap<i64, bool, S1>,
    boxes: &'a HashMap<i64, String, S2>,
    previous: &'a HashMap<i64, String, S3>,
    picked: &'a HashMap<i64, String, S4>,
    next_ref: &'a mut F,
}

impl<S1: BuildHasher, S2: BuildHasher, S3: BuildHasher, S4: BuildHasher, F: FnMut() -> String>
    SnapshotLookup for FinishLookup<'_, S1, S2, S3, S4, F>
{
    fn is_readable(&self, id: i64) -> bool {
        self.readable.get(&id).copied().unwrap_or(false)
    }

    fn box_text(&self, id: i64) -> Option<&str> {
        self.boxes.get(&id).map(String::as_str)
    }

    fn known_ref(&self, id: i64) -> Option<&str> {
        self.picked.get(&id).or_else(|| self.previous.get(&id)).map(String::as_str)
    }

    fn next_ref(&mut self) -> String {
        (self.next_ref)()
    }
}

fn resolve_ref(lookup: &mut dyn SnapshotLookup, issued: &mut HashMap<i64, String>, id: i64) -> String {
    if let Some(p) = lookup.known_ref(id) {
        return p.to_owned();
    }
    issued.entry(id).or_insert_with(|| lookup.next_ref()).clone()
}

impl PreparedSnapshot {
    /// Formats the final bounded snapshot (`snapshot.ts:280-440`), printing `value=<hidden>` for any
    /// field whose ID is absent or `false` in `readable`.
    #[inline]
    pub fn finish<S1: BuildHasher, S2: BuildHasher, S3: BuildHasher, S4: BuildHasher>(
        self,
        readable: &HashMap<i64, bool, S1>,
        boxes: &HashMap<i64, String, S2>,
        previous: &HashMap<i64, String, S3>,
        picked: &HashMap<i64, String, S4>,
        next_ref: &mut impl FnMut() -> String,
    ) -> SnapshotOutput {
        let mut lookup = FinishLookup { readable, boxes, previous, picked, next_ref };
        self.finish_in(&mut lookup)
    }

    #[inline(never)]
    fn finish_in(mut self, lookup: &mut dyn SnapshotLookup) -> SnapshotOutput {
        let mut refs: BTreeMap<String, i64> = BTreeMap::new();
        let mut issued: HashMap<i64, String> = HashMap::new();

        let total_lines: usize = self.buckets.iter().map(Vec::len).sum();
        let mut ordered: Vec<Line> = Vec::with_capacity(total_lines);
        let mut bucket_ranges: [(usize, usize); 6] = [(0, 0); 6];
        for (bi, bucket) in self.buckets.into_iter().enumerate() {
            let start = ordered.len();
            ordered.extend(bucket);
            bucket_ranges[bi] = (start, ordered.len());
        }

        let reading_indices: Vec<usize> = if self.opts.interactive {
            Vec::new()
        } else {
            ordered
                .iter()
                .enumerate()
                .filter(|(_, l)| {
                    !l.deep
                        && (l.reading == Some(ReadingKind::Heading)
                            || (l.reading == Some(ReadingKind::Prose) && l.entry_idx.is_none()))
                })
                .map(|(idx, _)| idx)
                .collect()
        };

        let max_chars = self.opts.max_chars;
        let max_lines = self.opts.max_lines.unwrap_or(usize::MAX);
        let mut placed = vec![false; ordered.len()];
        let mut output: Vec<(usize, String)> = Vec::new();
        let mut omitted_by_area: Vec<(Option<usize>, usize)> = Vec::new();
        let mut omitted = 0usize;
        let mut omitted_interactive = 0usize;
        let mut size = 0usize;
        let mut full = false;

        for pass in 0..7usize {
            let chars_budget = if pass == 0 { max_chars / 4 } else { max_chars };
            let lines_budget = if pass == 0 {
                if max_lines == usize::MAX { usize::MAX } else { max_lines / 4 }
            } else {
                max_lines
            };
            let candidates: Vec<usize> = if pass == 0 {
                reading_indices.clone()
            } else {
                let (s, e) = bucket_ranges[pass - 1];
                let mut g: [Vec<usize>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
                for idx in s..e {
                    if placed[idx] {
                        continue;
                    }
                    let l = &ordered[idx];
                    let entry_keep = l.entry_idx.is_some_and(|ei| self.items[ei].keep);
                    let is_area_root = l.id.is_some()
                        && l.area_idx.is_some_and(|ai| Some(self.areas[ai].id) == l.id);
                    let rank = if l.important || entry_keep {
                        0
                    } else if l.interactive || l.reading == Some(ReadingKind::Heading) {
                        1
                    } else if is_area_root {
                        2
                    } else {
                        3
                    };
                    g[rank].push(idx);
                }
                g.concat()
            };

            for idx in candidates {
                if pass == 0 && output.len() >= lines_budget {
                    break;
                }
                let line = &ordered[idx];
                if line.deep || full || output.len() >= max_lines {
                    bump_omit(line, &mut omitted, &mut omitted_interactive, &mut omitted_by_area);
                    continue;
                }
                let key = line.id.map(|id| resolve_ref(lookup, &mut issued, id));
                let val_suffix = match (line.id, &line.value) {
                    (Some(id), Some((val_json, _))) => Some(if lookup.is_readable(id) {
                        val_json.as_str()
                    } else {
                        "<hidden>"
                    }),
                    _ => None,
                };
                let bx = line.id.and_then(|id| lookup.box_text(id));
                let extra = key.as_ref().map_or(0, |k| 2 + k.len())
                    + val_suffix.map_or(0, |v| 7 + v.len())
                    + bx.map_or(0, str::len);
                let next_len = size + usize::from(!output.is_empty()) + line.label.len() + extra;
                if next_len > chars_budget && pass == 0 {
                    break;
                }
                if next_len > chars_budget {
                    full = true;
                    bump_omit(line, &mut omitted, &mut omitted_interactive, &mut omitted_by_area);
                    continue;
                }
                let text = if extra == 0 {
                    line.label.clone()
                } else {
                    let mut text = String::with_capacity(line.label.len() + extra);
                    if let Some(k) = &key {
                        let pad_len = line.label.bytes().take_while(|b| *b == b' ').count();
                        text.push_str(&line.label[..pad_len]);
                        text.push('@');
                        text.push_str(k);
                        text.push(' ');
                        text.push_str(&line.label[pad_len..]);
                    } else {
                        text.push_str(&line.label);
                    }
                    if let Some(v) = val_suffix {
                        text.push_str(" value=");
                        text.push_str(v);
                    }
                    if let Some(b) = bx {
                        text.push_str(b);
                    }
                    text
                };
                size = next_len;
                placed[idx] = true;
                output.push((idx, text));
            }
        }

        if omitted == 0 {
            let content = build_content(
                &mut output,
                &ordered,
                &mut refs,
                &mut |id| resolve_ref(lookup, &mut issued, id),
                0,
            );
            return SnapshotOutput { content, truncated: false, refs };
        }

        for &(idx, _) in &output {
            let mut cur = ordered[idx].entry_idx;
            while let Some(ei) = cur {
                self.items[ei].shown += 1;
                cur = self.items[ei].parent;
            }
        }
        for item in &self.items {
            if item.meaningful && item.shown == 0 {
                self.areas[item.area_idx].skipped += 1;
            }
        }

        let mut hint = make_footer(
            omitted,
            omitted_interactive,
            &omitted_by_area,
            &self.areas,
            &mut refs,
            &mut |id| resolve_ref(lookup, &mut issued, id),
        );
        while !output.is_empty() && size + 1 + hint.len() > max_chars {
            let Some((idx, text)) = output.pop() else { break };
            let mut cur = ordered[idx].entry_idx;
            while let Some(ei) = cur {
                self.items[ei].shown = self.items[ei].shown.saturating_sub(1);
                if self.items[ei].shown == 0 && self.items[ei].meaningful {
                    self.areas[self.items[ei].area_idx].skipped += 1;
                }
                cur = self.items[ei].parent;
            }
            bump_omit(&ordered[idx], &mut omitted, &mut omitted_interactive, &mut omitted_by_area);
            size = size.saturating_sub(text.len() + usize::from(!output.is_empty()));
            hint = make_footer(
                omitted,
                omitted_interactive,
                &omitted_by_area,
                &self.areas,
                &mut refs,
                &mut |id| resolve_ref(lookup, &mut issued, id),
            );
        }

        let sep = if output.is_empty() {
            ""
        } else if output.len() < max_lines {
            "\n"
        } else {
            " "
        };
        let mut content = build_content(
            &mut output,
            &ordered,
            &mut refs,
            &mut |id| resolve_ref(lookup, &mut issued, id),
            sep.len() + hint.len(),
        );
        content.push_str(sep);
        content.push_str(&hint);
        SnapshotOutput { content, truncated: true, refs }
    }
}

fn bump_omit(
    line: &Line,
    omitted: &mut usize,
    omitted_interactive: &mut usize,
    omitted_by_area: &mut Vec<(Option<usize>, usize)>,
) {
    *omitted += 1;
    if line.interactive {
        *omitted_interactive += 1;
    }
    if let Some((_, count)) = omitted_by_area.iter_mut().find(|(a, _)| *a == line.area_idx) {
        *count += 1;
    } else {
        omitted_by_area.push((line.area_idx, 1));
    }
}

fn build_content(
    rows: &mut [(usize, String)],
    ordered: &[Line],
    refs: &mut BTreeMap<String, i64>,
    resolve_ref: &mut dyn FnMut(i64) -> String,
    extra_cap: usize,
) -> String {
    // Each line index is placed at most once (`placed[idx]`), so keys are unique.
    rows.sort_unstable_by_key(|(idx, _)| *idx);
    let total: usize = rows.iter().map(|(_, t)| t.len()).sum::<usize>()
        + rows.len().saturating_sub(1)
        + extra_cap;
    let mut out = String::with_capacity(total);
    for (i, (idx, text)) in rows.iter().enumerate() {
        if let Some(id) = ordered[*idx].id {
            let k = resolve_ref(id);
            refs.insert(k, id);
        }
        if i > 0 {
            out.push('\n');
        }
        out.push_str(text);
    }
    out
}

fn make_footer(
    omitted: usize,
    omitted_interactive: usize,
    omitted_by_area: &[(Option<usize>, usize)],
    areas: &[Area],
    refs: &mut BTreeMap<String, i64>,
    resolve_ref: &mut dyn FnMut(i64) -> String,
) -> String {
    let mut out = String::with_capacity(160 + omitted_by_area.len().min(5) * 40);
    write!(out, "… {omitted} nodes omitted ({omitted_interactive} interactive): ").ok();
    for (i, &(area_opt, count)) in omitted_by_area.iter().take(5).enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        match area_opt {
            None => {
                write!(out, "document ({count} nodes)").ok();
            }
            Some(ai) => {
                let a = &areas[ai];
                let k = resolve_ref(a.id);
                if a.skipped > 0 {
                    write!(out, "… +{} more in @{k} [{}] ({count} nodes)", a.skipped, a.role).ok();
                } else {
                    write!(out, "@{k} [{}] ({count} nodes)", a.role).ok();
                }
                refs.insert(k, a.id);
            }
        }
    }
    if omitted_by_area.len() > 5 {
        write!(out, "; {} other containers", omitted_by_area.len() - 5).ok();
    }
    out.push_str(". Use find, snapshot({tabID, ref}), or raise maxChars/maxLines.");
    out
}

const INDENT: &str = "                        ";
const _: () = assert!(INDENT.len() == 24);

pub(super) fn indent_pad(level: usize) -> &'static str {
    &INDENT[..level.min(12) * 2]
}

pub(super) struct LineSpec<'a> {
    pub pad: &'static str,
    pub role: &'a str,
    pub name: &'a str,
    pub max_name: usize,
    pub props: &'a NodeProps<'a>,
    pub context: Option<(&'a str, &'a str)>,
}

enum FlagMatch {
    Hit,
    Miss,
    Complex,
}

pub(super) fn is_simple_query(q: &str) -> bool {
    !q.bytes().any(|b| matches!(b, b'[' | b']' | b' ' | b'"' | b'=' | b'\\' | b'/' | b'+'))
        && !q.contains('…')
}

fn is_plain_short_json(s: &str, max_chars: usize) -> bool {
    s.len() <= max_chars && s.bytes().all(|b| b >= b' ' && b != b'"' && b != b'\\')
}

fn is_false_prop(v: &Value) -> bool {
    matches!(v, Value::Bool(false)) || matches!(v, Value::String(s) if s == "false")
}

fn push_prop_display(out: &mut String, v: &Value) {
    match v {
        Value::String(s) => out.push_str(s),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Null => out.push_str("null"),
        other => {
            write!(out, "{other}").ok();
        }
    }
}

fn match_flags(props: &NodeProps<'_>, q: &str) -> FlagMatch {
    if !props.has_any {
        return FlagMatch::Miss;
    }
    let mut complex = false;
    for (key, val, omit_if_false) in props.flags() {
        let Some(pv) = val else { continue };
        if omit_if_false && is_false_prop(pv) {
            continue;
        }
        if key.contains(q) {
            return FlagMatch::Hit;
        }
        match pv {
            Value::Bool(b) => {
                let s = if *b { "true" } else { "false" };
                if s.contains(q) {
                    return FlagMatch::Hit;
                }
            }
            Value::Null => {
                if "null".contains(q) {
                    return FlagMatch::Hit;
                }
            }
            Value::String(s) => {
                if contains_folded(s, q) {
                    return FlagMatch::Hit;
                }
            }
            Value::Number(_) | Value::Array(_) | Value::Object(_) => complex = true,
        }
    }
    if complex { FlagMatch::Complex } else { FlagMatch::Miss }
}

pub(super) fn match_and_format_line(
    spec: &LineSpec<'_>,
    query: Option<&str>,
    simple_query: bool,
    known: Option<&str>,
    scratch: &mut String,
) -> Option<String> {
    if let Some(q) = query {
        // `format!("@{k}").contains(q)` without the string: `q` sits inside `k`, or
        // starts at the `@` and `k` begins with the rest.
        let quick_hit = q.is_empty()
            || known.is_some_and(|k| k.contains(q) || q.strip_prefix('@').is_some_and(|rest| k.starts_with(rest)))
            || contains_folded(spec.name, q)
            || contains_folded(spec.role, q)
            || spec.context.is_some_and(|(a, b)| "in".contains(q) || contains_folded(a, q) || contains_folded(b, q));
        if !quick_hit {
            match match_flags(spec.props, q) {
                FlagMatch::Hit => {}
                FlagMatch::Miss if simple_query && is_plain_short_json(spec.name, spec.max_name) => return None,
                FlagMatch::Miss | FlagMatch::Complex => {
                    scratch.clear();
                    write_line(scratch, spec);
                    return if contains_folded(&scratch[spec.pad.len()..], q) {
                        Some(std::mem::take(scratch))
                    } else {
                        None
                    };
                }
            }
        }
    }
    let mut out = String::new();
    write_line(&mut out, spec);
    Some(out)
}

fn write_line(out: &mut String, spec: &LineSpec<'_>) {
    let mut cap = spec.pad.len() + spec.role.len() + spec.name.len().min(spec.max_name) + 5;
    if spec.props.has_any {
        for (key, val, omit_if_false) in spec.props.flags() {
            if let Some(pv) = val
                && !(omit_if_false && is_false_prop(pv))
            {
                let vlen = match pv {
                    Value::String(s) => s.len(),
                    _ => 5,
                };
                cap += key.len() + vlen + 2;
            }
        }
    }
    if let Some((a, b)) = spec.context {
        cap += match (a, b) {
            ("", "") => 0,
            (s, "") | ("", s) => s.len() + 4,
            (a, b) => a.len() + b.len() + 7,
        };
    }
    out.reserve(cap);
    out.push_str(spec.pad);
    out.push('[');
    out.push_str(spec.role);
    out.push_str("] ");
    push_quoted_excerpt(out, spec.name, spec.max_name);
    if spec.props.has_any {
        for (key, val, omit_if_false) in spec.props.flags() {
            if let Some(pv) = val
                && !(omit_if_false && is_false_prop(pv))
            {
                out.push(' ');
                out.push_str(key);
                out.push('=');
                push_prop_display(out, pv);
            }
        }
    }
    if let Some((a, b)) = spec.context {
        match (a, b) {
            ("", "") => {}
            (s, "") | ("", s) => {
                out.push_str(" in ");
                out.push_str(s);
            }
            (a, b) => {
                out.push_str(" in ");
                out.push_str(a);
                out.push_str(" / ");
                out.push_str(b);
            }
        }
    }
}

pub(super) fn format_role_excerpt(role: &str, text: &str) -> Rc<str> {
    let mut out = String::with_capacity(role.len() + 3 + text.len().min(60));
    out.push_str(role);
    out.push(' ');
    push_quoted_excerpt(&mut out, text, 60);
    Rc::from(out)
}

fn push_json_escaped(out: &mut String, s: &str) {
    let mut start = 0;
    for (i, b) in s.bytes().enumerate() {
        let esc = match b {
            b'"' => "\\\"",
            b'\\' => "\\\\",
            0x08 => "\\b",
            0x09 => "\\t",
            0x0a => "\\n",
            0x0c => "\\f",
            0x0d => "\\r",
            0x00..=0x1f => "",
            _ => continue,
        };
        out.push_str(&s[start..i]);
        if esc.is_empty() {
            write!(out, "\\u{b:04x}").ok();
        } else {
            out.push_str(esc);
        }
        start = i + 1;
    }
    out.push_str(&s[start..]);
}

pub(super) fn push_quoted_excerpt(out: &mut String, s: &str, max_chars: usize) {
    out.push('"');
    if s.len() <= max_chars {
        push_json_escaped(out, s);
        out.push('"');
        return;
    }
    let mut count = 0usize;
    let mut cut = None;
    for (idx, _) in s.char_indices() {
        if count == max_chars {
            cut = Some(idx);
        }
        count += 1;
    }
    match cut {
        None => {
            push_json_escaped(out, s);
            out.push('"');
        }
        Some(idx) => {
            push_json_escaped(out, &s[..idx]);
            write!(out, "… [+{} chars]\"", count - max_chars).ok();
        }
    }
}

/// `hay.to_lowercase().contains(lower_needle)` for an already lowercased needle without heap
/// allocation except for two narrow fallbacks: a `> 32 B` needle in a `> 128 B` haystack (linear
/// Two-Way `str::contains`), or a non-ASCII needle searching a haystack containing contextual `Σ`.
pub(crate) fn contains_folded(hay: &str, lower_needle: &str) -> bool {
    if lower_needle.is_empty() {
        return true;
    }
    if lower_needle.len() > 32 && hay.len() > 128 {
        return hay.to_lowercase().contains(lower_needle);
    }
    if lower_needle.is_ascii() {
        // Only U+0130 (`İ` -> `i\u{0307}`) and U+212A (`K` -> `k`) lowercase from non-ASCII to ASCII.
        if hay.is_ascii() || (!lower_needle.contains('i') && !lower_needle.contains('k')) {
            let needle = lower_needle.as_bytes();
            return hay.as_bytes().windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle));
        }
    } else if hay.is_ascii() {
        return false;
    } else if hay.contains('Σ') {
        return hay.to_lowercase().contains(lower_needle);
    }
    let mut needle_chars = lower_needle.chars();
    let Some(first) = needle_chars.next() else {
        return true;
    };
    let mut folded = hay.chars().flat_map(char::to_lowercase);
    while let Some(ch) = folded.next() {
        if ch == first {
            let mut probe = folded.clone();
            if needle_chars.clone().all(|want| probe.next() == Some(want)) {
                return true;
            }
        }
    }
    false
}
