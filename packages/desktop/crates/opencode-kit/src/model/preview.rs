//! A session's first screen in a compact binary form: the messages the timeline draws when the
//! session opens, as the app parsed them, with what its user messages keep beside them (files,
//! path cards, comments, mentions, when each was sent). The app's database keeps one per open
//! session and hands the shown one to the first frame, so a restored session paints its
//! messages before any server answers, with no `serde_json::Value` trees built on boot.
//!
//! The layout is private to this module and versioned ([`MIN_VERSION`]..=[`VERSION`]): older
//! compatible versions decode cleanly while writes emit [`VERSION`] (`[7, count, codec, payload]`,
//! `codec`: `0` raw, `1` `zstd -1` native, `2` raw deflate `wasm32`); unknown versions decode as
//! none, and the session waits for the server as it would without a preview.

use std::sync::Arc;

use super::{Assistant, AssistantCold, Attachment, Compaction, CompactionStatus, Finished, Message, ModelRef, Notice, NoticeKind, OptTimestamp, Outcome, PackedTokens, Part, Retry, StepError, Tokens, ToolPart, ToolPayload, ToolStatus, intern_agent, intern_model, intern_tool_name};
use crate::mention::{MentionKind, UserMention};
use crate::prompt::PathAttachment;
use crate::quote::PromptComment;

/// Oldest layout [`decode`] still reads (`2`, `4`, and `5` share the pre-`ToolPayload` wire layout;
/// `3` had `context_tokens`; `6` packs raw `ToolPayload` slices uncompressed; `7` adds `codec`).
pub const MIN_VERSION: u8 = 2;
/// First layout version that writes the 1-byte compression codec tag after `count`.
const FIRST_CODEC_VERSION: u8 = 7;
/// Current layout version written by [`encode`].
pub const VERSION: u8 = 7;
const HEADER_FIXED: usize = 2; // version byte + codec byte (excludes count varint)
const CODEC_RAW: u8 = 0;
#[cfg(not(target_arch = "wasm32"))]
const CODEC_ZSTD: u8 = 1;
#[cfg(target_arch = "wasm32")]
const CODEC_DEFLATE: u8 = 2;
/// Skip compression below 512 B (negligible savings; avoids frame header overhead).
const COMPRESS_MIN_BYTES: usize = 512;
/// Hard ceiling on decompressed body bytes (8 MiB); larger single messages stay raw for round-trip.
const MAX_DECOMPRESSED_BYTES: usize = 8 << 20;
/// Caps libzstd's internal sliding window to `2^23 = 8 MiB` matching [`MAX_DECOMPRESSED_BYTES`].
#[cfg(not(target_arch = "wasm32"))]
const ZSTD_WINDOW_LOG_MAX: u32 = 23;
/// An inline file larger than this keeps its name and kind but not its bytes (the server's
/// copy fills it in once it answers): a preview stays a few pages of the database.
const INLINE_MAX: usize = 4 * 1024;

fn varint_len(mut v: usize) -> usize {
    let mut n = 1;
    while v >= 0x80 { v >>= 7; n += 1; }
    n
}

fn is_supported_codec(codec: u8) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    { matches!(codec, CODEC_RAW | CODEC_ZSTD) }
    #[cfg(target_arch = "wasm32")]
    { matches!(codec, CODEC_RAW | CODEC_DEFLATE) }
}

fn try_compress(body: &[u8]) -> Option<(u8, Vec<u8>)> {
    if body.len() < COMPRESS_MIN_BYTES || body.len() > MAX_DECOMPRESSED_BYTES { return None; }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let c = zstd::bulk::compress(body, 1).ok()?;
        (c.len() < body.len()).then_some((CODEC_ZSTD, c))
    }
    #[cfg(target_arch = "wasm32")]
    {
        use std::io::Write as _;
        let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
        enc.write_all(body).ok()?;
        let c = enc.finish().ok()?;
        (c.len() < body.len()).then_some((CODEC_DEFLATE, c))
    }
}

fn decompress_body(codec: u8, src: &[u8], max_bytes: usize) -> Option<Vec<u8>> {
    use std::io::Read as _;
    if src.is_empty() { return None; }
    let cap = src.len().saturating_mul(4).min(max_bytes).min(64 * 1024);
    let mut out = Vec::with_capacity(cap);
    let limit = (max_bytes as u64).saturating_add(1);
    #[cfg(not(target_arch = "wasm32"))]
    {
        if codec != CODEC_ZSTD { return None; }
        let mut dec = zstd::stream::read::Decoder::with_buffer(src).ok()?.single_frame();
        dec.window_log_max(ZSTD_WINDOW_LOG_MAX).ok()?;
        dec.by_ref().take(limit).read_to_end(&mut out).ok()?;
        (out.len() <= max_bytes && dec.finish().is_empty()).then_some(out)
    }
    #[cfg(target_arch = "wasm32")]
    {
        if codec != CODEC_DEFLATE { return None; }
        let mut dec = flate2::bufread::DeflateDecoder::new(src);
        dec.by_ref().take(limit).read_to_end(&mut out).ok()?;
        (out.len() <= max_bytes && dec.into_inner().is_empty()).then_some(out)
    }
}

fn pack_body(count: usize, body: &[u8]) -> Vec<u8> {
    let packed = try_compress(body);
    let (codec, slice) = match &packed {
        Some((tag, c)) => (*tag, c.as_slice()),
        None => (CODEC_RAW, body),
    };
    let mut w = W(Vec::with_capacity(HEADER_FIXED + varint_len(count) + slice.len()));
    w.0.push(VERSION);
    w.n(count);
    w.0.push(codec);
    w.0.extend_from_slice(slice);
    w.0
}

fn finish_packed(raw: Vec<u8>, header_len: usize) -> Vec<u8> {
    let Some((codec, c)) = try_compress(&raw[header_len..]) else { return raw };
    let mut out = Vec::with_capacity(header_len + c.len());
    out.extend_from_slice(&raw[..header_len - 1]);
    out.push(codec);
    out.extend_from_slice(&c);
    out
}

/// Encodes `messages`, oldest first.
pub fn encode(messages: &[Message]) -> Vec<u8> {
    if messages.is_empty() { return vec![VERSION, 0, CODEC_RAW]; }
    let mut body = W(Vec::with_capacity(4096));
    for m in messages { message(&mut body, m); }
    pack_body(messages.len(), &body.0)
}

/// Encodes the longest suffix of `messages` whose uncompressed serialized length fits in
/// `max_bytes` (then compresses the body when `>= 512 B` and strictly smaller), always keeping
/// at least the last message when `messages` is non-empty (O(max_bytes) instead of O(N²)).
pub fn encode_suffix_within(messages: &[Message], max_bytes: usize) -> Vec<u8> {
    if messages.is_empty() { return encode(&[]); }
    let mut scratch = W(Vec::with_capacity(4096.min(max_bytes)));
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for m in messages.iter().rev() {
        let next_count = ranges.len() + 1;
        let body_len = scratch.0.len();
        if !ranges.is_empty() && HEADER_FIXED.saturating_add(varint_len(next_count)).saturating_add(body_len) >= max_bytes {
            break;
        }
        let start = body_len;
        message(&mut scratch, m);
        let end = scratch.0.len();
        if !ranges.is_empty() && HEADER_FIXED.saturating_add(varint_len(next_count)).saturating_add(end) > max_bytes {
            scratch.0.truncate(start);
            break;
        }
        ranges.push((start, end));
    }
    let header_len = HEADER_FIXED + varint_len(ranges.len());
    let mut w = W(Vec::with_capacity(header_len + scratch.0.len()));
    w.0.push(VERSION);
    w.n(ranges.len());
    w.0.push(CODEC_RAW);
    for &(start, end) in ranges.iter().rev() { w.0.extend_from_slice(&scratch.0[start..end]); }
    finish_packed(w.0, header_len)
}

/// Encodes at least `min_count` messages from the start of `messages`, then appends further
/// messages while the uncompressed total stays within `grow_limit` (then compresses when `>= 512 B`
/// and strictly smaller). Returns `None` if the uncompressed result exceeds `hard_limit`.
pub fn encode_prefix_within(messages: &[Message], min_count: usize, grow_limit: usize, hard_limit: usize) -> Option<Vec<u8>> {
    let min_count = min_count.min(messages.len());
    let mut body = W(Vec::with_capacity(4096.min(hard_limit)));
    for m in &messages[..min_count] {
        message(&mut body, m);
        if HEADER_FIXED.saturating_add(varint_len(min_count)).saturating_add(body.0.len()) > hard_limit { return None; }
    }
    let mut count = min_count;
    for m in &messages[min_count..] {
        if HEADER_FIXED.saturating_add(varint_len(count + 1)).saturating_add(body.0.len()) >= grow_limit { break; }
        let prev = body.0.len();
        message(&mut body, m);
        if HEADER_FIXED.saturating_add(varint_len(count + 1)).saturating_add(body.0.len()) > grow_limit {
            body.0.truncate(prev);
            break;
        }
        count += 1;
    }
    if HEADER_FIXED.saturating_add(varint_len(count)).saturating_add(body.0.len()) > hard_limit { return None; }
    Some(pack_body(count, &body.0))
}

/// Decodes what [`encode`] wrote, putting each user message's files, path cards, comments,
/// mentions and send time back where the timeline reads them. None for other bytes.
pub fn decode(bytes: &[u8]) -> Option<Vec<Message>> { read(bytes, Extras::Restore) }

/// Reads message bodies for an offline index. Unlike restoring a timeline, this never
/// populates global attachment, path or comment stores for sessions nobody opened.
pub fn decode_for_search(bytes: &[u8]) -> Option<Vec<Message>> { read(bytes, Extras::Skip) }

fn supported(version: u8) -> bool { (MIN_VERSION..=VERSION).contains(&version) }

/// How many messages [`encode`]'s bytes hold, read from their uncompressed head in O(1).
pub fn count(bytes: &[u8]) -> Option<usize> {
    let mut r = R::new(bytes);
    let version = r.u8()?;
    if !supported(version) { return None; }
    let n = r.n()?;
    (version < FIRST_CODEC_VERSION || is_supported_codec(r.u8()?)).then_some(n)
}

#[derive(Clone, Copy)]
enum Extras { Restore, Skip }

fn read(bytes: &[u8], extras: Extras) -> Option<Vec<Message>> {
    let mut r = R::new(bytes);
    let version = r.u8()?;
    if !supported(version) { return None; }
    let n = r.n()?;
    if version < FIRST_CODEC_VERSION {
        return read_messages(&mut r, n, version, extras);
    }
    let codec = r.u8()?;
    let payload = &bytes[r.at..];
    if codec == CODEC_RAW {
        let mut body = R::new(payload);
        return read_messages(&mut body, n, version, extras);
    }
    let raw = decompress_body(codec, payload, MAX_DECOMPRESSED_BYTES)?;
    let mut body = R::new(&raw);
    read_messages(&mut body, n, version, extras)
}

fn read_messages(r: &mut R<'_>, n: usize, version: u8, extras: Extras) -> Option<Vec<Message>> {
    let mut out = Vec::with_capacity(n.min(4096));
    for _ in 0..n { out.push(read_message(r, version, extras)?); }
    r.is_eof().then_some(out)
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
            w.u64(v);
        }
    }
}

fn read_tokens(r: &mut R<'_>) -> Option<Option<Tokens>> {
    if !r.b()? {
        return Some(None);
    }
    Some(Some(Tokens { input: r.u64()?, output: r.u64()?, cache_read: r.u64()?, cache_write: r.u64()?, reasoning: r.u64()? }))
}

fn model(w: &mut W, m: Option<&ModelRef>) {
    w.b(m.is_some());
    if let Some(m) = m {
        w.s(&m.id);
        w.s(&m.provider);
        w.s(&m.variant);
    }
}

fn read_model(r: &mut R<'_>) -> Option<Option<Arc<ModelRef>>> {
    if !r.b()? {
        return Some(None);
    }
    Some(Some(intern_model(ModelRef { id: r.s()?, provider: r.s()?, variant: r.s()? })))
}

fn assistant(w: &mut W, a: &Assistant) {
    w.s(&a.id);
    w.oi(a.completed.get());
    w.n(a.parts.len());
    for p in &a.parts {
        part(w, p);
    }
    w.f(a.cost);
    let full_tokens = a.tokens();
    tokens(w, full_tokens.as_ref());
    w.os(a.error());
    w.b(a.failure().is_some());
    if let Some(e) = a.failure() {
        w.s(&e.kind);
        w.s(&e.message);
        w.oi(e.status.map(i64::from));
        w.oi(e.retry_after_ms);
        w.os(e.body.as_deref());
    }
    w.b(a.retry().is_some());
    if let Some(t) = a.retry() {
        w.n(t.attempt as usize);
        w.i(t.at);
        w.s(&t.message);
    }
    w.i(a.created);
    w.oi(a.first_token.get());
    w.oi(a.streamed.get());
    model(w, a.model.as_deref());
    w.os(a.agent.as_deref());
    let changed = a.changed();
    w.n(changed.len());
    for c in changed {
        w.s(c);
    }
}

fn read_assistant(r: &mut R<'_>, version: u8) -> Option<Assistant> {
    let id = r.s()?;
    let completed = OptTimestamp::from_option(r.oi()?);
    let parts = (0..r.n()?).map(|_| read_part(r, version)).collect::<Option<Vec<_>>>()?;
    let cost = r.f()?;
    let raw_tokens = read_tokens(r)?;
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
    let (created, first_token, streamed, model, agent) = (
        r.i()?,
        OptTimestamp::from_option(r.oi()?),
        OptTimestamp::from_option(r.oi()?),
        read_model(r)?,
        r.os()?.map(|s| intern_agent(&s)),
    );
    let changed = (0..r.n()?).map(|_| r.s()).collect::<Option<Vec<_>>>()?;
    let mut cold = AssistantCold { text_phases: Vec::new(), error, failure, retry, changed, tokens_overflow: None };
    let tokens = PackedTokens::pack_with_cold(raw_tokens, &mut cold);
    Some(Assistant { id, completed, parts: parts.into(), cost, tokens, created, first_token, streamed, model, agent, cold: Assistant::box_cold(cold) })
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
            w.oi(completed.get());
        }
        Part::Tool(tool) => {
            w.0.push(2);
            w.s(&tool.id);
            w.s(&tool.name);
            w.0.push(match tool.status {
                ToolStatus::Pending => 0,
                ToolStatus::Running => 1,
                ToolStatus::Completed => 2,
                ToolStatus::Error => 3,
            });
            // Retain derived title in v7 wire format so older preview readers decode cleanly.
            w.s(&tool.title());
            files(w, tool.files());
            tool.payload.write_preview(w);
        }
    }
}

fn read_part(r: &mut R<'_>, version: u8) -> Option<Part> {
    Some(match r.u8()? {
        0 => Part::Text { text: r.s()? },
        1 => Part::Reasoning { text: r.s()?, started: r.i()?, completed: OptTimestamp::from_option(r.oi()?) },
        2 => {
            let id: Box<str> = r.str_slice()?.into();
            let name = intern_tool_name(r.str_slice()?);
            let status = match r.u8()? {
                0 => ToolStatus::Pending,
                1 => ToolStatus::Running,
                2 => ToolStatus::Completed,
                _ => ToolStatus::Error,
            };
            let _title = r.str_slice()?;
            if version < 6 {
                let (files, payload) = read_legacy_tool_payload(r, &name)?;
                let files = (!files.is_empty()).then(|| files.into_boxed_slice());
                return Some(Part::Tool(Box::new(ToolPart { id, name, payload, files, status })));
            }
            let files = read_files(r)?;
            let in_raw = r.str_slice()?;
            let meta_raw = r.str_slice()?;
            let content_out = r.os()?.map(String::into_boxed_str);
            let meta_out = r.os()?.map(String::into_boxed_str);
            let err = r.os()?.map(String::into_boxed_str);
            let ran = r.oi()?;
            let payload = ToolPayload::from_preview(&name, in_raw, meta_raw, content_out, meta_out, err, ran);
            let files = (!files.is_empty()).then(|| files.into_boxed_slice());
            Part::Tool(Box::new(ToolPart { id, name, payload, files, status }))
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
    let payload = ToolPayload::from_preview(name, in_raw, meta_raw, None, None, None, None);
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
            model(w, previous.as_deref());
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
            w.0.push(outcome_byte(f.outcome));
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
        NoticeKind::Job { id, description, script: None, required: false, .. } => {
            w.0.push(8);
            w.s(id);
            w.s(description);
        }
        NoticeKind::Job { id, description, script: Some(outcome), body, .. } => {
            w.0.push(if body.is_some() { 12 } else { 9 });
            w.s(id);
            w.s(description);
            w.0.push(outcome_byte(*outcome));
            if let Some(body) = body {
                let cap = body.len().min(INLINE_MAX);
                w.s(&body[..body.floor_char_boundary(cap)]);
            }
        }
        NoticeKind::Job { id, description, script: None, required: true, .. } => {
            w.0.push(10);
            w.s(id);
            w.s(description);
        }
    }
}

fn outcome_byte(o: Outcome) -> u8 {
    match o { Outcome::Completed => 0, Outcome::Error => 1, Outcome::Cancelled => 2 }
}

fn byte_outcome(b: u8) -> Outcome {
    match b { 0 => Outcome::Completed, 1 => Outcome::Error, _ => Outcome::Cancelled }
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
            outcome: byte_outcome(r.u8()?),
            data: r.os()?,
            required: r.b()?,
            shell: r.os()?,
            child: r.os()?,
        }),
        6 => NoticeKind::Text(r.s()?),
        7 => NoticeKind::Idle,
        8 => NoticeKind::Job { id: r.s()?, description: r.s()?, script: None, required: false, body: None },
        tag @ (9 | 12) => {
            let (id, description, outcome) = (r.s()?, r.s()?, byte_outcome(r.u8()?));
            let body = if tag == 12 { super::notice::cap_job_body(r.str_slice()?) } else { None };
            NoticeKind::Job { id, description, script: Some(outcome), required: outcome == Outcome::Error, body }
        }
        10 => NoticeKind::Job { id: r.s()?, description: r.s()?, script: None, required: true, body: None },
        _ => return None,
    };
    Some(Notice { id, kind })
}
