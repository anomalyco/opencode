//! A session's first screen in a compact binary form: the messages the timeline draws when the
//! session opens, as the app parsed them, with what its user messages keep beside them (files,
//! path cards, comments, mentions, when each was sent). The app's database keeps one per open
//! session and hands the shown one to the first frame, so a restored session paints its
//! messages before any server answers, with no `serde_json::Value` trees built on boot.
//!
//! The layout is private to this module and versioned ([`MIN_VERSION`]..=[`VERSION`]): older
//! compatible versions decode cleanly while writes emit [`VERSION`]; unknown versions decode as
//! none, and the session waits for the server as it would without a preview.

use std::sync::Arc;

use super::{Assistant, Attachment, Compaction, CompactionStatus, Finished, Message, ModelRef, Notice, NoticeKind, Outcome, Part, Retry, StepError, Tokens, ToolPayload, ToolStatus};
use crate::mention::{MentionKind, UserMention};
use crate::prompt::PathAttachment;
use crate::quote::PromptComment;

/// Oldest layout [`decode`] still reads (`2`, `4`, and `5` share the pre-`ToolPayload` wire layout;
/// `3` had `context_tokens`; `6` packs raw `ToolPayload` slices).
pub const MIN_VERSION: u8 = 2;
/// Current layout version written by [`encode`].
pub const VERSION: u8 = 6;
/// An inline file larger than this keeps its name and kind but not its bytes (the server's
/// copy fills it in once it answers): a preview stays a few pages of the database.
const INLINE_MAX: usize = 4 * 1024;

fn varint_len(mut v: usize) -> usize {
    let mut n = 1;
    while v >= 0x80 {
        v >>= 7;
        n += 1;
    }
    n
}

/// Encodes `messages`, oldest first.
pub fn encode(messages: &[Message]) -> Vec<u8> {
    let mut w = W(Vec::with_capacity(4096));
    w.0.push(VERSION);
    w.n(messages.len());
    for m in messages {
        message(&mut w, m);
    }
    w.0
}

/// Encodes the longest suffix of `messages` whose serialized length fits in `max_bytes`, always
/// keeping at least the last message when `messages` is non-empty. Walks backwards once instead of
/// repeatedly re-encoding shrinking suffixes (O(max_bytes) instead of O(N²)).
pub fn encode_suffix_within(messages: &[Message], max_bytes: usize) -> Vec<u8> {
    if messages.is_empty() {
        return encode(&[]);
    }
    let mut scratch = W(Vec::with_capacity(4096.min(max_bytes)));
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for m in messages.iter().rev() {
        let next_count = ranges.len() + 1;
        let body_len = scratch.0.len();
        if !ranges.is_empty()
            && 1usize
                .saturating_add(varint_len(next_count))
                .saturating_add(body_len)
                >= max_bytes
        {
            break;
        }
        let start = body_len;
        message(&mut scratch, m);
        let end = scratch.0.len();
        let next_total = 1usize
            .saturating_add(varint_len(next_count))
            .saturating_add(end);
        if !ranges.is_empty() && next_total > max_bytes {
            scratch.0.truncate(start);
            break;
        }
        ranges.push((start, end));
    }
    let mut w = W(Vec::with_capacity(1 + varint_len(ranges.len()) + scratch.0.len()));
    w.0.push(VERSION);
    w.n(ranges.len());
    for &(start, end) in ranges.iter().rev() {
        w.0.extend_from_slice(&scratch.0[start..end]);
    }
    w.0
}

/// Encodes at least `min_count` messages from the start of `messages`, then appends further
/// messages while the total length stays within `grow_limit`. Returns `None` if the encoded
/// result exceeds `hard_limit` (aborting early without encoding the full slice).
pub fn encode_prefix_within(
    messages: &[Message],
    min_count: usize,
    grow_limit: usize,
    hard_limit: usize,
) -> Option<Vec<u8>> {
    let min_count = min_count.min(messages.len());
    let mut body = W(Vec::with_capacity(4096.min(hard_limit)));
    for m in &messages[..min_count] {
        message(&mut body, m);
        if 1 + varint_len(min_count) + body.0.len() > hard_limit {
            return None;
        }
    }
    let mut count = min_count;
    for m in &messages[min_count..] {
        if 1 + varint_len(count + 1) + body.0.len() >= grow_limit {
            break;
        }
        let prev = body.0.len();
        message(&mut body, m);
        if 1 + varint_len(count + 1) + body.0.len() > grow_limit {
            body.0.truncate(prev);
            break;
        }
        count += 1;
    }
    if 1 + varint_len(count) + body.0.len() > hard_limit {
        return None;
    }
    let mut w = W(Vec::with_capacity(1 + varint_len(count) + body.0.len()));
    w.0.push(VERSION);
    w.n(count);
    w.0.extend_from_slice(&body.0);
    Some(w.0)
}

/// Decodes what [`encode`] wrote, putting each user message's files, path cards, comments,
/// mentions and send time back where the timeline reads them. None for other bytes.
pub fn decode(bytes: &[u8]) -> Option<Vec<Message>> {
    read(bytes, Extras::Restore)
}

/// Reads message bodies for an offline index. Unlike restoring a timeline, this never
/// populates global attachment, path or comment stores for sessions nobody opened.
pub fn decode_for_search(bytes: &[u8]) -> Option<Vec<Message>> {
    read(bytes, Extras::Skip)
}

fn supported(version: u8) -> bool {
    (MIN_VERSION..=VERSION).contains(&version)
}

/// How many messages [`encode`]'s bytes hold, read from their head. None for other bytes.
pub fn count(bytes: &[u8]) -> Option<usize> {
    let mut r = R::new(bytes);
    if !supported(r.u8()?) {
        return None;
    }
    r.n()
}

#[derive(Clone, Copy)]
enum Extras { Restore, Skip }

fn read(bytes: &[u8], extras: Extras) -> Option<Vec<Message>> {
    let mut r = R::new(bytes);
    let version = r.u8()?;
    if !supported(version) {
        return None;
    }
    let n = r.n()?;
    let mut out = Vec::with_capacity(n.min(4096));
    for _ in 0..n {
        out.push(read_message(&mut r, version, extras)?);
    }
    (r.at == bytes.len()).then_some(out)
}

pub(super) struct W(Vec<u8>);

impl W {
    pub(super) fn with_capacity(cap: usize) -> Self { Self(Vec::with_capacity(cap)) }
    pub(super) fn into_inner(self) -> Vec<u8> { self.0 }
    pub(super) fn len(&self) -> usize { self.0.len() }
    pub(super) fn truncate(&mut self, len: usize) { self.0.truncate(len); }
    pub(super) fn push(&mut self, b: u8) { self.0.push(b); }

    pub(super) fn u64(&mut self, mut v: u64) {
        loop {
            let byte = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 { self.0.push(byte); return; }
            self.0.push(byte | 0x80);
        }
    }
    pub(super) fn n(&mut self, v: usize) { self.u64(v as u64); }
    pub(super) fn i(&mut self, v: i64) { self.u64(((v << 1) ^ (v >> 63)) as u64); }
    pub(super) fn b(&mut self, v: bool) { self.0.push(u8::from(v)); }
    pub(super) fn f(&mut self, v: f64) { self.0.extend_from_slice(&v.to_le_bytes()); }
    pub(super) fn s(&mut self, v: &str) { self.bytes(v.as_bytes()); }
    pub(super) fn bytes(&mut self, v: &[u8]) { self.n(v.len()); self.0.extend_from_slice(v); }
    pub(super) fn os(&mut self, v: Option<&str>) { self.b(v.is_some()); if let Some(v) = v { self.s(v); } }
    pub(super) fn oi(&mut self, v: Option<i64>) { self.b(v.is_some()); if let Some(v) = v { self.i(v); } }
}

pub(super) struct R<'a> { b: &'a [u8], at: usize, scratch: Vec<u8> }

impl<'a> R<'a> {
    pub(super) fn new(b: &'a [u8]) -> Self { Self { b, at: 0, scratch: Vec::new() } }
    pub(super) fn is_eof(&self) -> bool { self.at == self.b.len() }
    pub(super) fn u8(&mut self) -> Option<u8> { let v = *self.b.get(self.at)?; self.at += 1; Some(v) }
    pub(super) fn u64(&mut self) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = self.u8()?;
            if shift == 63 && byte > 1 { return None; }
            v |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 { return Some(v); }
        }
        None
    }
    pub(super) fn n(&mut self) -> Option<usize> { usize::try_from(self.u64()?).ok() }
    pub(super) fn i(&mut self) -> Option<i64> { let v = self.u64()?; Some(((v >> 1) as i64) ^ -((v & 1) as i64)) }
    pub(super) fn b(&mut self) -> Option<bool> { Some(self.u8()? != 0) }
    pub(super) fn f(&mut self) -> Option<f64> {
        let end = self.at.checked_add(8)?;
        let v = self.b.get(self.at..end)?;
        self.at = end;
        Some(f64::from_le_bytes(v.try_into().ok()?))
    }
    pub(super) fn raw(&mut self) -> Option<&'a [u8]> {
        let n = self.n()?;
        let v = self.b.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(v)
    }
    pub(super) fn str_slice(&mut self) -> Option<&'a str> { std::str::from_utf8(self.raw()?).ok() }
    pub(super) fn s(&mut self) -> Option<String> { self.str_slice().map(str::to_owned) }
    pub(super) fn os(&mut self) -> Option<Option<String>> { if self.b()? { self.s().map(Some) } else { Some(None) } }
    pub(super) fn oi(&mut self) -> Option<Option<i64>> { if self.b()? { self.i().map(Some) } else { Some(None) } }
}

fn message(w: &mut W, m: &Message) {
    match m {
        Message::User { id, text } => {
            w.0.push(0);
            w.s(id);
            w.s(text);
            user_extras(w, id);
        }
        Message::Assistant(a) => {
            w.0.push(1);
            assistant(w, a);
        }
        Message::Note { id, text, failed, step } => {
            w.0.push(2);
            w.s(id);
            w.s(text);
            w.b(*failed);
            assistant(w, step);
        }
        Message::Compaction(c) => {
            w.0.push(3);
            w.s(&c.id);
            w.0.push(match c.status {
                CompactionStatus::Running => 0,
                CompactionStatus::Completed => 1,
                CompactionStatus::Failed => 2,
            });
            w.b(c.manual);
            w.s(&c.summary);
            tokens(w, c.tokens.as_ref());
            w.b(c.native);
            w.b(c.error.is_some());
            if let Some((kind, message)) = &c.error {
                w.s(kind);
                w.s(message);
            }
            w.i(c.created);
        }
        Message::Notice(n) => {
            w.0.push(4);
            notice(w, n);
        }
    }
}

fn read_message(r: &mut R<'_>, version: u8, extras: Extras) -> Option<Message> {
    Some(match r.u8()? {
        0 => {
            let (id, text) = (r.s()?, r.s()?);
            match extras { Extras::Restore => read_user_extras(r, &id)?, Extras::Skip => skip_extras(r)? }
            Message::User { id, text }
        }
        1 => Message::Assistant(read_assistant(r, version)?),
        2 => Message::Note { id: r.s()?, text: r.s()?, failed: r.b()?, step: Box::new(read_assistant(r, version)?) },
        3 => Message::Compaction(Compaction {
            id: r.s()?,
            status: match r.u8()? {
                0 => CompactionStatus::Running,
                1 => CompactionStatus::Completed,
                _ => CompactionStatus::Failed,
            },
            manual: r.b()?,
            summary: r.s()?,
            tokens: read_tokens(r)?,
            native: r.b()?,
            error: if r.b()? { Some((r.s()?, r.s()?)) } else { None },
            created: r.i()?,
        }),
        4 => Message::Notice(read_notice(r)?),
        _ => return None,
    })
}

/// What a user message keeps beside its text, from the stores the timeline reads.
fn user_extras(w: &mut W, id: &str) {
    files(w, &super::user_files(id));
    let paths = crate::mention::user_path_attachments(id);
    w.n(paths.len());
    for p in paths.iter() {
        w.s(&p.name);
        w.s(&p.mime);
        w.s(&p.path);
    }
    let comments = crate::quote::user_comments(id);
    w.s(&if comments.is_empty() { String::new() } else { serde_json::to_string(&*comments).unwrap_or_default() });
    let mentions = crate::mention::user_mentions(id);
    w.n(mentions.len());
    for m in mentions.iter() {
        w.n(m.range.start);
        w.n(m.range.end);
        w.0.push(match m.kind {
            MentionKind::Agent => 0,
            MentionKind::Skill => 1,
            MentionKind::File => 2,
            MentionKind::Directory => 3,
            MentionKind::Session => 4,
            MentionKind::Image => 5,
        });
    }
    w.oi(super::user_created(id));
}

fn skip_extras(r: &mut R<'_>) -> Option<()> {
    for _ in 0..r.n()? { r.raw()?; r.raw()?; r.raw()?; if r.b()? { r.raw()?; } }
    for _ in 0..r.n()? { r.raw()?; r.raw()?; r.raw()?; }
    r.raw()?;
    for _ in 0..r.n()? { r.n()?; r.n()?; r.u8()?; }
    r.oi()?;
    Some(())
}

fn read_user_extras(r: &mut R<'_>, id: &str) -> Option<()> {
    let files = read_files(r)?;
    if !files.is_empty() {
        super::set_user_files(id, files);
    }
    let paths = (0..r.n()?).map(|_| Some(PathAttachment { name: r.s()?, mime: r.s()?, path: r.s()?, mentions: Vec::new() })).collect::<Option<Vec<_>>>()?;
    if !paths.is_empty() {
        crate::mention::set_user_path_attachments(id, paths);
    }
    // Comments are few and rare: their own small JSON.
    let comments = r.s()?;
    if !comments.is_empty() {
        crate::quote::set_user_comments(id, serde_json::from_str::<Vec<PromptComment>>(&comments).unwrap_or_default());
    }
    let mentions = (0..r.n()?)
        .map(|_| {
            let range = r.n()?..r.n()?;
            let kind = match r.u8()? {
                0 => MentionKind::Agent,
                1 => MentionKind::Skill,
                2 => MentionKind::File,
                3 => MentionKind::Directory,
                4 => MentionKind::Session,
                5 => MentionKind::Image,
                _ => MentionKind::File,
            };
            Some(UserMention { range, kind })
        })
        .collect::<Option<Vec<_>>>()?;
    if !mentions.is_empty() {
        crate::mention::set_user_mentions(id, mentions);
    }
    if let Some(at) = r.oi()? {
        super::set_user_created(id, at);
    }
    Some(())
}

fn files(w: &mut W, files: &[Attachment]) {
    w.n(files.len());
    for f in files {
        w.s(&f.mime);
        w.s(&f.name);
        w.bytes(if f.bytes.len() <= INLINE_MAX { &f.bytes } else { &[] });
        w.os(f.media.as_deref());
    }
}

fn read_files(r: &mut R<'_>) -> Option<Vec<Attachment>> {
    (0..r.n()?).map(|_| Some(Attachment { mime: r.s()?, name: r.s()?, bytes: Arc::from(r.raw()?), media: r.os()? })).collect()
}

fn tokens(w: &mut W, t: Option<&Tokens>) {
    w.b(t.is_some());
    if let Some(t) = t {
        for v in [t.input, t.output, t.cache_read, t.cache_write, t.reasoning] {
            w.n(v as usize);
        }
    }
}

fn read_tokens(r: &mut R<'_>) -> Option<Option<Tokens>> {
    if !r.b()? {
        return Some(None);
    }
    let mut n = || r.n().map(|v| v as u64);
    Some(Some(Tokens { input: n()?, output: n()?, cache_read: n()?, cache_write: n()?, reasoning: n()? }))
}

fn model(w: &mut W, m: Option<&ModelRef>) {
    w.b(m.is_some());
    if let Some(m) = m {
        w.s(&m.id);
        w.s(&m.provider);
        w.s(&m.variant);
    }
}

fn read_model(r: &mut R<'_>) -> Option<Option<ModelRef>> {
    if !r.b()? {
        return Some(None);
    }
    Some(Some(ModelRef { id: r.s()?, provider: r.s()?, variant: r.s()? }))
}

fn assistant(w: &mut W, a: &Assistant) {
    w.s(&a.id);
    w.oi(a.completed);
    w.n(a.parts.len());
    for p in &a.parts {
        part(w, p);
    }
    w.f(a.cost);
    tokens(w, a.tokens.as_ref());
    w.os(a.error.as_deref());
    w.b(a.failure.is_some());
    if let Some(e) = &a.failure {
        w.s(&e.kind);
        w.s(&e.message);
        w.oi(e.status.map(i64::from));
        w.oi(e.retry_after_ms);
        w.os(e.body.as_deref());
    }
    w.b(a.retry.is_some());
    if let Some(t) = &a.retry {
        w.n(t.attempt as usize);
        w.i(t.at);
        w.s(&t.message);
    }
    w.i(a.created);
    w.oi(a.first_token);
    w.oi(a.streamed);
    model(w, a.model.as_ref());
    w.os(a.agent.as_deref());
    w.n(a.changed.len());
    for c in &a.changed {
        w.s(c);
    }
}

fn read_assistant(r: &mut R<'_>, version: u8) -> Option<Assistant> {
    let id = r.s()?;
    let completed = r.oi()?;
    let parts = (0..r.n()?).map(|_| read_part(r, version)).collect::<Option<Vec<_>>>()?;
    let cost = r.f()?;
    let tokens = read_tokens(r)?;
    if version == 3 {
        r.oi()?;
    }
    let error = r.os()?;
    let failure = if r.b()? {
        Some(StepError { kind: r.s()?, message: r.s()?, status: r.oi()?.and_then(|s| u16::try_from(s).ok()), retry_after_ms: r.oi()?, body: r.os()? })
    } else {
        None
    };
    let retry = if r.b()? { Some(Retry { attempt: u32::try_from(r.n()?).ok()?, at: r.i()?, message: r.s()? }) } else { None };
    Some(Assistant { id, completed, parts: parts.into(), text_phases: Vec::new(), cost, tokens, error, failure, retry, created: r.i()?, first_token: r.oi()?, streamed: r.oi()?, model: read_model(r)?, agent: r.os()?, changed: (0..r.n()?).map(|_| r.s()).collect::<Option<Vec<_>>>()? })
}

fn part(w: &mut W, p: &Part) {
    match p {
        Part::Text { text } => {
            w.0.push(0);
            w.s(text);
        }
        Part::Reasoning { text, started, completed } => {
            w.0.push(1);
            w.s(text);
            w.i(*started);
            w.oi(*completed);
        }
        Part::Tool { id, name, status, title, files: f, payload } => {
            w.0.push(2);
            w.s(id);
            w.s(name);
            w.0.push(match status {
                ToolStatus::Pending => 0,
                ToolStatus::Running => 1,
                ToolStatus::Completed => 2,
                ToolStatus::Error => 3,
            });
            w.s(title);
            files(w, f);
            payload.write_preview(w);
        }
    }
}

fn read_part(r: &mut R<'_>, version: u8) -> Option<Part> {
    Some(match r.u8()? {
        0 => Part::Text { text: r.s()? },
        1 => Part::Reasoning { text: r.s()?, started: r.i()?, completed: r.oi()? },
        2 => {
            let id = r.s()?;
            let name = r.s()?;
            let status = match r.u8()? {
                0 => ToolStatus::Pending,
                1 => ToolStatus::Running,
                2 => ToolStatus::Completed,
                _ => ToolStatus::Error,
            };
            let title = r.s()?;
            if version < 6 {
                let (files, payload) = read_legacy_tool_payload(r, &name)?;
                return Some(Part::Tool { id, name, status, title, files, payload });
            }
            let files = read_files(r)?;
            let in_raw = r.str_slice()?;
            let meta_raw = r.str_slice()?;
            let content_out = r.os()?.map(String::into_boxed_str);
            let meta_out = r.os()?.map(String::into_boxed_str);
            let err = r.os()?.map(String::into_boxed_str);
            let ran = r.oi()?;
            let (_, payload) = ToolPayload::from_preview(&name, in_raw, meta_raw, content_out, meta_out, err, ran);
            Part::Tool { id, name, status, title, files, payload }
        }
        _ => return None,
    })
}

fn read_legacy_tool_payload(r: &mut R<'_>, name: &str) -> Option<(Vec<Attachment>, ToolPayload)> {
    let mut buf = std::mem::take(&mut r.scratch);
    buf.clear();
    read_legacy_json(r, &mut buf, 0)?;
    let split = buf.len();
    let files = read_files(r)?;
    read_legacy_json(r, &mut buf, 0)?;
    let in_raw = std::str::from_utf8(&buf[..split]).ok()?;
    let meta_raw = std::str::from_utf8(&buf[split..]).ok()?;
    let (_, payload) = ToolPayload::from_preview(name, in_raw, meta_raw, None, None, None, None);
    r.scratch = buf;
    Some((files, payload))
}

fn read_legacy_json(r: &mut R<'_>, buf: &mut Vec<u8>, depth: usize) -> Option<()> {
    if depth > 128 {
        return None;
    }
    match r.u8()? {
        0 => buf.extend_from_slice(b"null"),
        1 => buf.extend_from_slice(b"false"),
        2 => buf.extend_from_slice(b"true"),
        3 => serde_json::to_writer(&mut *buf, &r.i()?).ok()?,
        4 => match serde_json::Number::from_f64(r.f()?) {
            Some(n) => serde_json::to_writer(&mut *buf, &n).ok()?,
            None => buf.extend_from_slice(b"null"),
        },
        5 => serde_json::to_writer(&mut *buf, r.str_slice()?).ok()?,
        6 => {
            let n = r.n()?;
            buf.push(b'[');
            for i in 0..n {
                if i > 0 {
                    buf.push(b',');
                }
                read_legacy_json(r, buf, depth + 1)?;
            }
            buf.push(b']');
        }
        7 => {
            let n = r.n()?;
            buf.push(b'{');
            for i in 0..n {
                if i > 0 {
                    buf.push(b',');
                }
                serde_json::to_writer(&mut *buf, r.str_slice()?).ok()?;
                buf.push(b':');
                read_legacy_json(r, buf, depth + 1)?;
            }
            buf.push(b'}');
        }
        _ => return None,
    }
    Some(())
}

fn notice(w: &mut W, n: &Notice) {
    w.s(&n.id);
    match &n.kind {
        NoticeKind::Agent { agent, previous } => {
            w.0.push(0);
            w.s(agent);
            w.os(previous.as_deref());
        }
        NoticeKind::Model { model: m, previous } => {
            w.0.push(1);
            model(w, Some(m));
            model(w, previous.as_ref());
        }
        NoticeKind::Moved { directory, previous: None } => {
            w.0.push(2);
            w.s(directory);
        }
        NoticeKind::Moved { directory, previous: Some(prev) } => {
            w.0.push(11);
            w.s(directory);
            w.s(prev);
        }
        NoticeKind::Instructions { sources } => {
            w.0.push(3);
            w.n(sources.len());
            for s in sources {
                w.s(s);
            }
        }
        NoticeKind::Restart => w.0.push(4),
        NoticeKind::Finished(f) => {
            w.0.push(5);
            w.os(f.agent.as_deref());
            w.b(f.subagent);
            w.0.push(match f.outcome {
                Outcome::Completed => 0,
                Outcome::Error => 1,
                Outcome::Cancelled => 2,
            });
            w.os(f.data.as_deref());
            w.b(f.required);
            w.os(f.shell.as_deref());
            w.os(f.child.as_deref());
        }
        NoticeKind::Text(t) => {
            w.0.push(6);
            w.s(t);
        }
        NoticeKind::Idle => w.0.push(7),
        NoticeKind::Job { id, description, script: None, required: false } => {
            w.0.push(8);
            w.s(id);
            w.s(description);
        }
        NoticeKind::Job { id, description, script: Some(outcome), .. } => {
            w.0.push(9);
            w.s(id);
            w.s(description);
            w.0.push(match outcome {
                Outcome::Completed => 0,
                Outcome::Error => 1,
                Outcome::Cancelled => 2,
            });
        }
        NoticeKind::Job { id, description, script: None, required: true } => {
            w.0.push(10);
            w.s(id);
            w.s(description);
        }
    }
}

fn read_notice(r: &mut R<'_>) -> Option<Notice> {
    let id = r.s()?;
    let kind = match r.u8()? {
        0 => NoticeKind::Agent { agent: r.s()?, previous: r.os()? },
        1 => NoticeKind::Model { model: read_model(r)??, previous: read_model(r)? },
        2 => NoticeKind::Moved { directory: r.s()?, previous: None },
        11 => NoticeKind::Moved { directory: r.s()?, previous: Some(r.s()?) },
        3 => NoticeKind::Instructions { sources: (0..r.n()?).map(|_| r.s()).collect::<Option<Vec<_>>>()? },
        4 => NoticeKind::Restart,
        5 => NoticeKind::Finished(Finished {
            agent: r.os()?,
            subagent: r.b()?,
            outcome: match r.u8()? {
                0 => Outcome::Completed,
                1 => Outcome::Error,
                _ => Outcome::Cancelled,
            },
            data: r.os()?,
            required: r.b()?,
            shell: r.os()?,
            child: r.os()?,
        }),
        6 => NoticeKind::Text(r.s()?),
        7 => NoticeKind::Idle,
        8 => NoticeKind::Job { id: r.s()?, description: r.s()?, script: None, required: false },
        9 => {
            let id = r.s()?;
            let description = r.s()?;
            let outcome = match r.u8()? {
                0 => Outcome::Completed,
                1 => Outcome::Error,
                _ => Outcome::Cancelled,
            };
            NoticeKind::Job { id, description, script: Some(outcome), required: outcome == Outcome::Error }
        }
        10 => NoticeKind::Job { id: r.s()?, description: r.s()?, script: None, required: true },
        _ => return None,
    };
    Some(Notice { id, kind })
}
