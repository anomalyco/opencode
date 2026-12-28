//! Per-view [`StreamSourceKey`] derivation linking `opencode-kit`'s verified `TextAppendProof`
//! into `rune-kit`'s zero-copy verified-append Markdown streaming cache.

use std::any::TypeId;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_kit::model::{Message, TextAppendProof, Transcript};
use rune_kit::markdown::StreamSourceKey;

use super::super::row_height::{TextScan, text_scan, text_scan_prefix, thought_facts};
use crate::TimelineHost;
use crate::style::ThoughtStreamMeta;

/// Derives a view-isolated `StreamSourceKey::source_id` for one `(view/pane, session, message, part)`.
///
/// Mixes the host type, heap-pinned `MdStore` address (`Rc::as_ptr` — unique per `ViewState` and
/// move-stable across host moves), `transcript_source_id()`, `timeline_frame()`, and
/// `(session, message, part, row_key)` so two windows, split panes, or servers rendering the same
/// part (potentially at different Adaptive Drip reveal lengths) occupy independent `VerifiedCache`
/// slots and never alternate through `ShorterPrefix`.
#[inline]
pub(super) fn source_id<S: TimelineHost>(
    s: &S,
    session: &str,
    message: &str,
    part: usize,
    row_key: &str,
) -> u64 {
    source_id_in(
        TypeId::of::<S>(),
        HostIds {
            md_addr: Rc::as_ptr(&s.media_store().markdown).addr(),
            transcript_source: s.transcript_source_id(),
            frame: s.timeline_frame(),
        },
        session,
        message,
        part,
        row_key,
    )
}

#[derive(Clone, Copy)]
struct HostIds {
    md_addr: usize,
    transcript_source: u64,
    frame: Option<&'static str>,
}

#[inline(never)]
fn source_id_in(
    host_type: TypeId,
    host: HostIds,
    session: &str,
    message: &str,
    part: usize,
    row_key: &str,
) -> u64 {
    let mut h = DefaultHasher::new();
    host_type.hash(&mut h);
    host.md_addr.hash(&mut h);
    host.transcript_source.hash(&mut h);
    host.frame.hash(&mut h);
    session.hash(&mut h);
    message.hash(&mut h);
    part.hash(&mut h);
    row_key.hash(&mut h);
    h.finish()
}

/// Builds a verified [`StreamSourceKey`] for a live/draining `Part::Text` slice when `proof`
/// certifies append-only lineage on the backing transcript part.
///
/// - Settled non-streaming parts (`!streaming`), missing proofs (`None` on reconnect/rewrite/clone
///   or non-assistant messages), and out-of-range slices omit the key so `rune-kit` takes the
///   normal content-checked path.
/// - Both full unpaced streaming text (`displayed_len == full_len`) and monotonically advancing
///   Adaptive Drip prefixes (`displayed_len < full_len`) share `proof.epoch`; any rewind within
///   the same epoch hits `rune-kit`'s `StreamResolution::ShorterPrefix` fallback, and any
///   transcript replacement advances `proof.epoch` (`EpochMismatch`) or drops `proof` (`None`).
#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn for_text_part<S: TimelineHost>(
    s: &S,
    session: &str,
    message: &str,
    part: usize,
    row_key: &str,
    displayed_len: usize,
    full_len: usize,
    streaming: bool,
    proof: Option<TextAppendProof>,
) -> Option<StreamSourceKey> {
    for_text_part_in(displayed_len, full_len, streaming, proof, &|| {
        source_id(s, session, message, part, row_key)
    })
}

#[inline(never)]
fn for_text_part_in(
    displayed_len: usize,
    full_len: usize,
    streaming: bool,
    proof: Option<TextAppendProof>,
    read_source_id: &dyn Fn() -> u64,
) -> Option<StreamSourceKey> {
    if !streaming {
        return None;
    }
    let proof = proof?;
    if displayed_len > full_len || proof.prev_len > full_len {
        return None;
    }
    let id = read_source_id();
    Some(StreamSourceKey::new(id, proof.epoch.get(), displayed_len))
}

/// How Adaptive Drip pacing applies to a live reasoning part during this row build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::timeline) enum ReasoningPace {
    /// Show the full body without drip pacing (for example while `Disclosure::Opening`).
    Off,
    /// Show the actively dripping prefix with its live ink reveal fade.
    Live,
    /// Hold the last dripped prefix with `reveal = 0.0` while `Disclosure::Shutting`.
    Frozen,
}

impl ReasoningPace {
    #[inline]
    pub(in crate::timeline) const fn from_disclosure(settled_open: bool, shutting: bool) -> Self {
        if shutting {
            Self::Frozen
        } else if settled_open {
            Self::Live
        } else {
            Self::Off
        }
    }
}

/// Computes incremental `TextScan` and `(StreamSourceKey, MarkdownHints)` for one `Part::Reasoning`
/// slot so expanded live thinking parses appended chunks in `O(delta)`.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(in crate::timeline) fn reasoning_scan_and_meta<S: TimelineHost>(
    s: &S,
    t: &Transcript,
    mi: usize,
    pi: usize,
    msg_id: &str,
    row_key: &str,
    body: &str,
    streaming: bool,
    fade: f32,
    pace: ReasoningPace,
) -> (TextScan, ThoughtStreamMeta) {
    reasoning_scan_and_meta_in(
        ReasoningScan { t, mi, pi, body, streaming, fade, pace },
        &|| s.line_hold().presentation(&t.session, msg_id, pi, fade),
        &|| source_id(s, &t.session, msg_id, pi, row_key),
    )
}

struct ReasoningScan<'a> {
    t: &'a Transcript,
    mi: usize,
    pi: usize,
    body: &'a str,
    streaming: bool,
    fade: f32,
    pace: ReasoningPace,
}

#[inline(never)]
fn reasoning_scan_and_meta_in(
    req: ReasoningScan<'_>,
    presentation: &dyn Fn() -> (Option<usize>, f32),
    read_source_id: &dyn Fn() -> u64,
) -> (TextScan, ThoughtStreamMeta) {
    let ReasoningScan { t, mi, pi, body, streaming, fade, pace } = req;
    let part_gen = match t.messages.get(mi) {
        Some(Message::Assistant(a)) => a.part_gen(pi),
        Some(Message::Note { step, .. }) => step.part_gen(pi),
        _ => None,
    };
    let (raw_paced, raw_reveal) = if streaming {
        match pace {
            ReasoningPace::Off => (None, 0.0),
            ReasoningPace::Live => presentation(),
            ReasoningPace::Frozen => (presentation().0, 0.0),
        }
    } else {
        (None, 0.0)
    };
    let full_len = body.len();
    let paced = raw_paced.filter(|&n| body.is_char_boundary(n));
    let shown_body = paced.map_or(body, |n| &body[..n]);
    let reveal = if pace == ReasoningPace::Frozen {
        0.0
    } else if paced.is_some() {
        raw_reveal
    } else if streaming {
        fade
    } else {
        0.0
    };
    let proof = t.reasoning_append_proof(mi, pi);
    let scan = if shown_body.len() < full_len {
        text_scan_prefix(None, proof, shown_body, full_len)
            .unwrap_or_else(|| text_scan(None, None, shown_body, false))
    } else {
        text_scan(part_gen, proof, shown_body, streaming)
    };
    let stream_key = for_text_part_in(shown_body.len(), full_len, streaming, proof, read_source_id);
    let facts = (streaming && pace != ReasoningPace::Off)
        .then(|| thought_facts(shown_body, stream_key.map(|k| k.epoch)));
    let (release_floor, trim) = facts.map_or((false, None), |f| (f.release_floor, Some(f.trim)));
    (
        scan,
        ThoughtStreamMeta {
            stream_key,
            hints: Some(scan.markdown_hints()),
            paced,
            reveal,
            release_floor,
            trim,
        },
    )
}

pub(in crate::timeline) fn stack_turn_key<'a>(buf: &'a mut [u8; 160], owned: &'a mut String, session: &str, run: &str) -> &'a str {
    let total = session.len().saturating_add(1).saturating_add(run.len());
    if total <= buf.len() {
        let n = session.len();
        buf[..n].copy_from_slice(session.as_bytes());
        buf[n] = 0;
        buf[n + 1..total].copy_from_slice(run.as_bytes());
        std::str::from_utf8(&buf[..total]).unwrap_or("")
    } else {
        *owned = format!("{session}\u{0}{run}");
        owned.as_str()
    }
}