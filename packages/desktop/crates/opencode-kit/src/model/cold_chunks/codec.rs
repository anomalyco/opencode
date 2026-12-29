//! Lossless binary message codec for [`super::ColdChunk`] and shared core helpers for
//! [`crate::model::preview`].
//!
//! Uses exhaustive destructuring on `Assistant`, `Compaction`, `ToolPart`, and `Notice` so adding
//! any new model field produces a compile error until handled here.

#![forbid(unsafe_code)]

use super::{COLD_CHUNK_MAX_MULTI_BYTES, COLD_CHUNK_TARGET_BYTES, COLD_VERSION};
use crate::model::preview::{
    INLINE_MAX, R, W, outcome_byte, read_files, read_legacy_tool_payload, read_model, read_outcome,
    read_tokens, write_files, write_model, write_tokens,
};
use crate::model::{
    Assistant, AssistantCold, Compaction, CompactionStatus, Finished, Message, Notice, NoticeKind,
    OptTimestamp, Outcome, PackedTokens, Part, Parts, ProseText, ReasoningText, Retry, ShellFinished, StepError, TextPhase,
    ToolPart, ToolPayload, ToolStatus, intern_agent, intern_tool_name,
};

/// Measures one or more **complete turns** from `messages` using the zero-allocation,
/// zero-decompression [`W::counter`] sink, returning `(count, wire_len)` including the 3-byte
/// fixed header (`[COLD_VERSION, count_lo, count_hi]`) without encoding overflowing 2nd+ turns.
pub(super) fn plan_turns_prefix(messages: &[Message]) -> (usize, usize) {
    if messages.is_empty() { return (0, 0); }
    let mut count = 0usize;
    let mut wire_len = 3usize;
    while count < messages.len() {
        if count > 0 && wire_len >= COLD_CHUNK_TARGET_BYTES { break; }
        let turn_end = (count + 1..messages.len())
            .find(|&i| matches!(messages[i], Message::User { .. }))
            .unwrap_or(messages.len());
        let mut counter = W::counter();
        for m in &messages[count..turn_end] { write_message(&mut counter, m); }
        let next_len = wire_len.saturating_add(counter.len());
        if count > 0 && next_len > COLD_CHUNK_MAX_MULTI_BYTES { break; }
        count = turn_end;
        wire_len = next_len;
    }
    (count, wire_len)
}

/// Encodes the exact slice `messages` with a 3-byte fixed header into one buffer pre-sized to
/// `cap` (from [`plan_turns_prefix`]), avoiding incremental `Vec` doublings.
/// Caller guarantees `messages.len() <= u16::MAX`.
pub(super) fn encode_exact_prefix(messages: &[Message], cap: usize) -> Vec<u8> {
    if messages.is_empty() { return Vec::new(); }
    let mut out = W::with_capacity(cap.max(3));
    let [lo, hi] = (messages.len() as u16).to_le_bytes();
    out.push(COLD_VERSION);
    out.push(lo);
    out.push(hi);
    for m in messages { write_message(&mut out, m); }
    out.into_inner()
}

/// Plans and encodes one or more **complete turns** from `messages` into a single pre-sized
/// buffer (`[COLD_VERSION, count_lo, count_hi]`, zero doubling or encode-then-truncate).
/// Caller guarantees `messages.len() <= u16::MAX` and `messages` ends on a turn boundary.
pub(super) fn encode_turns_prefix(messages: &[Message]) -> (usize, Vec<u8>) {
    let (count, cap) = plan_turns_prefix(messages);
    (count, encode_exact_prefix(&messages[..count], cap))
}

/// Streams the exact slice `messages` using the identical wire layout as [`encode_exact_prefix`]
/// into a stack FNV-1a hasher and logical wire-byte counter (`0 B` heap allocation, `0`
/// zstd/deflate decompressions). Compressed/settled string slots hash their in-memory
/// representation tag and payload/digest so prepare and commit stay strictly conservative.
pub(super) fn hash_exact_prefix(messages: &[Message]) -> (usize, u64) {
    let mut out = W::hasher();
    let [lo, hi] = (messages.len() as u16).to_le_bytes();
    out.push(COLD_VERSION);
    out.push(lo);
    out.push(hi);
    for m in messages { write_message(&mut out, m); }
    out.finish_hash()
}

/// Decodes one cold-chunk payload directly into `out`, returning `None` on version mismatch,
/// truncated/invalid data, or trailing bytes (callers discard `out` on `None`).
pub(super) fn decode_messages_into(bytes: &[u8], out: &mut Vec<Message>) -> Option<()> {
    let mut r = R::new(bytes);
    if r.u8()? != COLD_VERSION { return None; }
    let n = usize::from(u16::from_le_bytes([r.u8()?, r.u8()?]));
    out.reserve(n.min(4096));
    for _ in 0..n { out.push(read_message(&mut r)?); }
    r.is_eof().then_some(())
}

fn opt_str_slice<'a>(r: &mut R<'a>) -> Option<Option<&'a str>> {
    if r.b()? { r.str_slice().map(Some) } else { Some(None) }
}

fn write_message(w: &mut W, m: &Message) {
    match m {
        Message::User { id, text } => { w.push(0); w.s(id); w.prose(text); }
        Message::Assistant(a) => { w.push(1); write_assistant_core(w, a, true); }
        Message::Note { id, text, failed, step } => { w.push(2); w.s(id); w.s(text); w.b(*failed); write_assistant_core(w, step, true); }
        Message::Compaction(c) => { w.push(3); write_compaction(w, c); }
        Message::Notice(n) => { w.push(4); write_notice_core(w, n, true); }
    }
}

fn read_message(r: &mut R<'_>) -> Option<Message> {
    Some(match r.u8()? {
        0 => Message::User { id: r.s()?, text: ProseText::settled(r.str_slice()?) },
        1 => Message::Assistant(read_assistant_core(r, None, true)?),
        2 => Message::Note { id: r.s()?, text: r.s()?, failed: r.b()?, step: Box::new(read_assistant_core(r, None, true)?) },
        3 => Message::Compaction(read_compaction(r, true)?),
        4 => Message::Notice(read_notice_core(r, true)?),
        _ => return None,
    })
}

pub(in crate::model) fn write_compaction(w: &mut W, Compaction { id, status, manual, summary, tokens, native, error, created }: &Compaction) {
    w.s(id);
    w.push(match status { CompactionStatus::Running => 0, CompactionStatus::Completed => 1, CompactionStatus::Failed => 2 });
    w.b(*manual); w.s(summary); write_tokens(w, tokens.as_ref()); w.b(*native);
    w.b(error.is_some());
    if let Some((kind, msg)) = error { w.s(kind); w.s(msg); }
    w.i(*created);
}

pub(in crate::model) fn read_compaction(r: &mut R<'_>, strict: bool) -> Option<Compaction> {
    Some(Compaction {
        id: r.s()?,
        status: match r.u8()? {
            0 => CompactionStatus::Running,
            1 => CompactionStatus::Completed,
            2 => CompactionStatus::Failed,
            _ if !strict => CompactionStatus::Failed,
            _ => return None,
        },
        manual: r.b()?, summary: r.s()?, tokens: read_tokens(r)?, native: r.b()?,
        error: if r.b()? { Some((r.s()?, r.s()?)) } else { None },
        created: r.i()?,
    })
}

pub(in crate::model) fn write_assistant_core(w: &mut W, a: &Assistant, lossless_cold: bool) {
    let Assistant { id, completed, parts, cost, tokens, created, first_token, streamed, model, agent, cold } = a;
    let empty_cold;
    let AssistantCold { text_phases, error, failure, retry, changed, tokens_overflow: _ } = match cold.as_deref() {
        Some(c) => c,
        None => { empty_cold = AssistantCold::default(); &empty_cold }
    };
    let full_tokens = tokens.get(cold.as_deref());
    w.s(id); w.oi(completed.get());
    w.n(parts.len()); for p in parts { write_part_core(w, p, lossless_cold); }
    if lossless_cold {
        w.n(parts.gens_len());
        parts.write_gens(|g| w.u64(g));
        w.n(text_phases.len());
        for &(idx, phase) in text_phases {
            w.n(idx); w.push(match phase { TextPhase::Commentary => 0, TextPhase::FinalAnswer => 1 });
        }
    }
    w.f(*cost); write_tokens(w, full_tokens.as_ref()); w.os(error.as_deref());
    w.b(failure.is_some());
    if let Some(f) = failure { write_step_error(w, f); }
    w.b(retry.is_some());
    if let Some(Retry { attempt, at, message }) = retry { w.u64(u64::from(*attempt)); w.i(*at); w.s(message); }
    w.i(*created); w.oi(first_token.get()); w.oi(streamed.get());
    write_model(w, model.as_deref()); w.os(agent.as_deref());
    w.n(changed.len()); for c in changed { w.s(c); }
}

pub(in crate::model) fn read_assistant_core(
    r: &mut R<'_>,
    preview_version: Option<u8>,
    compress_settled: bool,
) -> Option<Assistant> {
    let (id, completed) = (r.s()?, OptTimestamp::from_option(r.oi()?));
    let step_settled = compress_settled && completed.is_some();
    let items = (0..r.n()?).map(|_| read_part_core(r, preview_version, compress_settled, step_settled)).collect::<Option<Vec<_>>>()?;
    let (parts, text_phases) = if preview_version.is_none() {
        let gens = (0..r.n()?).map(|_| r.u64()).collect::<Option<Vec<_>>>()?;
        if gens.len() != items.len() { return None; }
        let phases = (0..r.n()?).map(|_| {
            let idx = r.n()?;
            let phase = match r.u8()? { 0 => TextPhase::Commentary, 1 => TextPhase::FinalAnswer, _ => return None };
            Some((idx, phase))
        }).collect::<Option<Vec<_>>>()?;
        (Parts::from_raw(items, gens), phases)
    } else {
        (Parts::from_vec(items), Vec::new())
    };
    let cost = r.f()?;
    let raw_tokens = read_tokens(r)?;
    if preview_version == Some(3) { r.oi()?; }
    let error = r.os()?;
    let failure = if r.b()? { Some(read_step_error(r, preview_version.is_some())?) } else { None };
    let retry = if r.b()? {
        Some(Retry { attempt: u32::try_from(r.u64()?).ok()?, at: r.i()?, message: r.s()? })
    } else { None };
    let (created, first_token, streamed, model, agent) = (
        r.i()?, OptTimestamp::from_option(r.oi()?), OptTimestamp::from_option(r.oi()?),
        read_model(r)?, opt_str_slice(r)?.map(intern_agent),
    );
    let changed = (0..r.n()?).map(|_| r.s()).collect::<Option<Vec<_>>>()?;
    let mut cold = AssistantCold { text_phases, error, failure, retry, changed, tokens_overflow: None };
    let tokens = PackedTokens::pack_with_cold(raw_tokens, &mut cold);
    Some(Assistant { id, completed, parts, cost, tokens, created, first_token, streamed, model, agent, cold: Assistant::box_cold(cold) })
}

fn write_part_core(w: &mut W, p: &Part, lossless_cold: bool) {
    match p {
        Part::Text { text } => { w.push(0); w.prose(text); }
        Part::Reasoning { text, started, completed } => { w.push(1); w.reasoning(text); w.i(*started); w.oi(completed.get()); }
        Part::Tool(tool) => {
            let ToolPart { id, name, payload, files, status } = &**tool;
            w.push(2); w.s(id); w.s(name);
            w.push(match status { ToolStatus::Pending => 0, ToolStatus::Running => 1, ToolStatus::Completed => 2, ToolStatus::Error => 3 });
            if !lossless_cold { w.s(&tool.title()); }
            write_files(w, files.as_deref().unwrap_or(&[]), (!lossless_cold).then_some(INLINE_MAX));
            payload.write_preview(w);
        }
    }
}

fn read_part_core(
    r: &mut R<'_>,
    preview_version: Option<u8>,
    compress_settled: bool,
    step_settled: bool,
) -> Option<Part> {
    Some(match r.u8()? {
        0 => {
            let raw = r.str_slice()?;
            let text = if step_settled {
                ProseText::settled(raw)
            } else {
                ProseText::live(raw.to_owned())
            };
            Part::Text { text }
        }
        1 => {
            let raw = r.str_slice()?;
            let started = r.i()?;
            let completed = OptTimestamp::from_option(r.oi()?);
            let text = if step_settled || (compress_settled && completed.is_some()) {
                ReasoningText::settled(raw)
            } else {
                ReasoningText::live(raw.to_owned())
            };
            Part::Reasoning { text, started, completed }
        }
        2 => {
            let id: Box<str> = r.str_slice()?.into();
            let name = intern_tool_name(r.str_slice()?);
            let status = match r.u8()? {
                0 => ToolStatus::Pending, 1 => ToolStatus::Running, 2 => ToolStatus::Completed, 3 => ToolStatus::Error,
                _ if preview_version.is_some() => ToolStatus::Error,
                _ => return None,
            };
            let settled = compress_settled && matches!(status, ToolStatus::Completed | ToolStatus::Error);
            if let Some(version) = preview_version {
                let _title = r.str_slice()?;
                if version < 6 {
                    let (files, mut payload) = read_legacy_tool_payload(r, &name)?;
                    if settled { payload.compress_settled(); }
                    let files = (!files.is_empty()).then(|| files.into_boxed_slice());
                    return Some(Part::Tool(Box::new(ToolPart { id, name, payload, files, status })));
                }
            }
            let files = read_files(r)?;
            let (in_raw, meta_raw) = (r.str_slice()?, r.str_slice()?);
            let (content_out, meta_out, err, ran) = (
                opt_str_slice(r)?, opt_str_slice(r)?, opt_str_slice(r)?, r.oi()?,
            );
            let payload = ToolPayload::from_preview_borrowed(&name, in_raw, meta_raw, content_out, meta_out, err, ran, settled);
            let files = (!files.is_empty()).then(|| files.into_boxed_slice());
            Part::Tool(Box::new(ToolPart { id, name, payload, files, status }))
        }
        _ => return None,
    })
}

fn write_step_error(w: &mut W, StepError { kind, message, status, retry_after_ms, body }: &StepError) {
    w.s(kind); w.s(message); w.oi(status.map(i64::from)); w.oi(*retry_after_ms); w.os(body.as_deref());
}

fn read_step_error(r: &mut R<'_>, lenient_status: bool) -> Option<StepError> {
    let (kind, message, raw_status) = (r.s()?, r.s()?, r.oi()?);
    let status = match raw_status {
        Some(s) => match u16::try_from(s).ok() {
            Some(v) => Some(v),
            None if lenient_status => None,
            None => return None,
        },
        None => None,
    };
    Some(StepError { kind, message, status, retry_after_ms: r.oi()?, body: r.os()? })
}

pub(in crate::model) fn write_notice_core(w: &mut W, Notice { id, kind }: &Notice, lossless_cold: bool) {
    w.s(id);
    match kind {
        NoticeKind::Agent { agent, previous } => { w.push(0); w.s(agent); w.os(previous.as_deref()); }
        NoticeKind::Model { model, previous } => { w.push(1); write_model(w, Some(model)); write_model(w, previous.as_deref()); }
        NoticeKind::Moved { directory, previous } if lossless_cold => { w.push(2); w.s(directory); w.os(previous.as_deref()); }
        NoticeKind::Moved { directory, previous: None } => { w.push(2); w.s(directory); }
        NoticeKind::Moved { directory, previous: Some(prev) } => { w.push(11); w.s(directory); w.s(prev); }
        NoticeKind::Instructions { sources } => { w.push(3); w.n(sources.len()); for s in sources { w.s(s); } }
        NoticeKind::Restart => w.push(4),
        NoticeKind::Finished(Finished { agent, subagent, outcome, data, required, shell, child, shell_result }) => {
            w.push(if shell_result.is_some() { 14 } else { 5 });
            w.os(agent.as_deref()); w.b(*subagent); w.push(outcome_byte(*outcome));
            w.os(data.as_deref()); w.b(*required); w.os(shell.as_deref()); w.os(child.as_deref());
            if let Some(sr) = shell_result {
                let ShellFinished { body, exit, signal, timeout, killed, truncated } = sr.as_ref();
                let (body_slice, trunc) = if lossless_cold {
                    (body.as_deref(), *truncated)
                } else {
                    let sliced = body.as_deref().map(|b| &b[..b.floor_char_boundary(b.len().min(INLINE_MAX))]);
                    (sliced, *truncated || body.as_deref().is_some_and(|b| b.len() > INLINE_MAX))
                };
                w.os(body_slice); w.oi(*exit); w.os(signal.as_deref());
                w.push(u8::from(*timeout) | (u8::from(*killed) << 1) | (u8::from(trunc) << 2));
            }
        }
        NoticeKind::Text(t) => { w.push(6); w.s(t); }
        NoticeKind::External(input) if lossless_cold => {
            w.push(15); w.s(&input.description); w.s(&input.message.to_string());
        }
        // The first-screen preview uses the existing text notice format. Only
        // server history and lossless chunks carry the payload and inline images.
        NoticeKind::External(input) => {
            let text = &input.description;
            w.push(6); w.s(&text[..text.floor_char_boundary(text.len().min(INLINE_MAX))]);
        }
        NoticeKind::Idle(None) => w.push(7),
        NoticeKind::Idle(Some(pair)) => { w.push(13); write_step_error(w, &pair.0); w.i(pair.1); }
        NoticeKind::Job { id, description, script, required, body } if lossless_cold => {
            w.push(8); w.s(id); w.s(description);
            w.push(match script {
                None => 0, Some(Outcome::Completed) => 1,
                Some(Outcome::Error) => 2, Some(Outcome::Cancelled) => 3,
            });
            w.b(*required); w.os(body.as_deref());
        }
        NoticeKind::Job { id, description, script: None, required, .. } => {
            w.push(if *required { 10 } else { 8 }); w.s(id); w.s(description);
        }
        NoticeKind::Job { id, description, script: Some(outcome), body, .. } => {
            w.push(if body.is_some() { 12 } else { 9 });
            w.s(id); w.s(description); w.push(outcome_byte(*outcome));
            if let Some(body) = body {
                let cap = body.len().min(INLINE_MAX);
                w.s(&body[..body.floor_char_boundary(cap)]);
            }
        }
    }
}

pub(in crate::model) fn read_notice_core(r: &mut R<'_>, lossless_cold: bool) -> Option<Notice> {
    let id = r.s()?;
    let kind = match r.u8()? {
        0 => NoticeKind::Agent { agent: r.s()?, previous: r.os()? },
        1 => NoticeKind::Model { model: read_model(r)??, previous: read_model(r)? },
        2 if lossless_cold => NoticeKind::Moved { directory: r.s()?, previous: r.os()? },
        2 => NoticeKind::Moved { directory: r.s()?, previous: None },
        11 if !lossless_cold => NoticeKind::Moved { directory: r.s()?, previous: Some(r.s()?) },
        3 => NoticeKind::Instructions { sources: (0..r.n()?).map(|_| r.s()).collect::<Option<Vec<_>>>()? },
        4 => NoticeKind::Restart,
        tag @ (5 | 14) => {
            let agent = r.os()?.map(String::into_boxed_str);
            let (subagent, outcome) = (r.b()?, read_outcome(r, lossless_cold)?);
            let (data, required, shell, child) = (r.os()?, r.b()?, r.os()?, r.os()?);
            let shell_result = if tag == 14 {
                let (body, did_cap) = match opt_str_slice(r)? {
                    Some(raw) => crate::model::notice::cap_shell_body(raw),
                    None => (None, false),
                };
                let (exit, signal, flags) = (r.oi()?, r.os()?.map(String::into_boxed_str), r.u8()?);
                Some(std::sync::Arc::new(ShellFinished {
                    body, exit, signal,
                    timeout: flags & 1 != 0, killed: flags & 2 != 0, truncated: (flags & 4 != 0) || did_cap,
                }))
            } else {
                None
            };
            NoticeKind::Finished(Finished { agent, subagent, outcome, data, required, shell, child, shell_result })
        }
        6 => NoticeKind::Text(r.s()?),
        15 if lossless_cold => NoticeKind::External(crate::model::ExternalInput::new(r.s()?, serde_json::from_str(r.str_slice()?).ok()?).into()),
        7 => NoticeKind::Idle(None),
        13 => NoticeKind::Idle(Some(Box::new((read_step_error(r, !lossless_cold)?, r.i()?)))),
        8 if lossless_cold => {
            let (id, description) = (r.s()?, r.s()?);
            let script = match r.u8()? {
                0 => None, 1 => Some(Outcome::Completed), 2 => Some(Outcome::Error), 3 => Some(Outcome::Cancelled),
                _ => return None,
            };
            let required = r.b()?;
            let body = if r.b()? { crate::model::notice::cap_job_body(r.str_slice()?) } else { None };
            NoticeKind::Job { id, description, script, required, body }
        }
        tag @ (8 | 10) if !lossless_cold => NoticeKind::Job {
            id: r.s()?, description: r.s()?, script: None, required: tag == 10, body: None,
        },
        tag @ (9 | 12) if !lossless_cold => {
            let (id, description, outcome) = (r.s()?, r.s()?, read_outcome(r, false)?);
            let body = if tag == 12 { crate::model::notice::cap_job_body(r.str_slice()?) } else { None };
            NoticeKind::Job { id, description, script: Some(outcome), required: outcome == Outcome::Error, body }
        }
        _ => return None,
    };
    Some(Notice { id, kind })
}
