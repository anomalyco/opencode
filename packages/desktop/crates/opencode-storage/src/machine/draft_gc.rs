//! When the document store next collects blobs no document (or outbox row) references, ported
//! from Desktop's `packages/desktop/src/main/storage/draft-gc-machine.ts` (lines 1-125). Any
//! document write can orphan a blob, and a sweep keeps orphans still inside the grace period,
//! so the machine stays `Scheduled` until a sweep finds none left.

use rune_core::machine::{Attempt, Effects, Seq};

/// Orphans left by an earlier session are collected once the window is up (`:3`).
pub const STARTUP_COLLECT_DELAY_MS: i64 = 10_000;
/// Editing a large paste retires one text chunk per save (`:6`).
pub const COLLECT_INTERVAL_MS: i64 = 60_000;
/// A blob stays safe from collection this long after its last upload or reference (`:11`).
pub const BLOB_GRACE_MS: i64 = 15 * 60_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DraftGcState {
    /// The last sweep left no unreferenced blob.
    Clean { attempt: Attempt, last_collected_ms: i64 },
    Scheduled { attempt: Attempt, last_collected_ms: i64, due_ms: i64 },
    Collecting { attempt: Attempt },
    Closed,
}

pub enum DraftGcEvent {
    BlobUploaded { at_ms: i64 },
    DocumentsWritten { at_ms: i64 },
    TimerFired { attempt: Attempt, at_ms: i64 },
    /// `oldest_orphan_ms`: the oldest `touched_at` among unreferenced blobs the sweep kept.
    CollectSucceeded { attempt: Attempt, at_ms: i64, oldest_orphan_ms: Option<i64> },
    CollectFailed { attempt: Attempt, at_ms: i64, error: String },
    CloseRequested,
}

#[derive(Debug, PartialEq, Eq)]
pub enum DraftGcEffect {
    /// Replaces the armed timer, if any.
    ArmTimer { attempt: Attempt, delay_ms: i64 },
    CancelTimer,
    /// Deletes unreferenced blobs last touched before `before_ms`.
    Collect { attempt: Attempt, at_ms: i64, before_ms: i64 },
    ReportError(String),
}

/// The machine as the store opens (`initialDraftGcTransition`, `:48-50`).
pub fn initial(seq: &mut Seq, open_ms: i64, startup_delay_ms: i64) -> (DraftGcState, Effects<DraftGcEffect>) {
    schedule(seq, open_ms, open_ms + startup_delay_ms, open_ms)
}

pub fn step(seq: &mut Seq, state: &mut DraftGcState, event: DraftGcEvent) -> Effects<DraftGcEffect> {
    let (next, effects) = transition(seq, state, event);
    if let Some(next) = next {
        *state = next;
    }
    effects
}

fn transition(seq: &mut Seq, state: &DraftGcState, event: DraftGcEvent) -> (Option<DraftGcState>, Effects<DraftGcEffect>) {
    let (last_collected_ms, scheduled_due) = match state {
        DraftGcState::Closed => return (None, Effects::none()),
        _ if matches!(event, DraftGcEvent::CloseRequested) => {
            let cancel = if matches!(state, DraftGcState::Scheduled { .. }) { Effects::one(DraftGcEffect::CancelTimer) } else { Effects::none() };
            return (Some(DraftGcState::Closed), cancel);
        }
        DraftGcState::Collecting { attempt } => return collected(seq, *attempt, event),
        DraftGcState::Clean { last_collected_ms, .. } => (*last_collected_ms, None),
        DraftGcState::Scheduled { last_collected_ms, due_ms, .. } => (*last_collected_ms, Some(*due_ms)),
    };
    match event {
        DraftGcEvent::BlobUploaded { at_ms } => {
            // A scheduled sweep finds the new blob itself and schedules again while it is inside the grace period.
            if scheduled_due.is_some() {
                return (None, Effects::none());
            }
            some(schedule(seq, last_collected_ms, (last_collected_ms + COLLECT_INTERVAL_MS).max(at_ms + BLOB_GRACE_MS + 1), at_ms))
        }
        DraftGcEvent::DocumentsWritten { at_ms } => {
            // Only a document write can orphan a blob, so collect right after one when the interval allows.
            if at_ms - last_collected_ms >= COLLECT_INTERVAL_MS {
                return some(collect(seq, at_ms));
            }
            let due_ms = last_collected_ms + COLLECT_INTERVAL_MS;
            if scheduled_due.is_some_and(|d| d <= due_ms) {
                return (None, Effects::none());
            }
            some(schedule(seq, last_collected_ms, due_ms, at_ms))
        }
        DraftGcEvent::TimerFired { attempt, at_ms } if matches!(state, DraftGcState::Scheduled { attempt: a, .. } if *a == attempt) => some(collect(seq, at_ms)),
        _ => (None, Effects::none()),
    }
}

fn collected(seq: &mut Seq, current: Attempt, event: DraftGcEvent) -> (Option<DraftGcState>, Effects<DraftGcEffect>) {
    match event {
        DraftGcEvent::CollectFailed { attempt, at_ms, error } if attempt == current => {
            let (state, mut effects) = schedule(seq, at_ms, at_ms + COLLECT_INTERVAL_MS, at_ms);
            effects.push(DraftGcEffect::ReportError(error));
            (Some(state), effects)
        }
        DraftGcEvent::CollectSucceeded { attempt, at_ms, oldest_orphan_ms } if attempt == current => match oldest_orphan_ms {
            None => (Some(DraftGcState::Clean { attempt: current, last_collected_ms: at_ms }), Effects::none()),
            Some(oldest) => some(schedule(seq, at_ms, (at_ms + COLLECT_INTERVAL_MS).max(oldest + BLOB_GRACE_MS + 1), at_ms)),
        },
        _ => (None, Effects::none()),
    }
}

fn some((state, effects): (DraftGcState, Effects<DraftGcEffect>)) -> (Option<DraftGcState>, Effects<DraftGcEffect>) {
    (Some(state), effects)
}

fn schedule(seq: &mut Seq, last_collected_ms: i64, due_ms: i64, at_ms: i64) -> (DraftGcState, Effects<DraftGcEffect>) {
    let attempt = seq.next();
    (DraftGcState::Scheduled { attempt, last_collected_ms, due_ms }, Effects::one(DraftGcEffect::ArmTimer { attempt, delay_ms: (due_ms - at_ms).max(0) }))
}

fn collect(seq: &mut Seq, at_ms: i64) -> (DraftGcState, Effects<DraftGcEffect>) {
    let attempt = seq.next();
    (DraftGcState::Collecting { attempt }, Effects::two(DraftGcEffect::CancelTimer, DraftGcEffect::Collect { attempt, at_ms, before_ms: at_ms - BLOB_GRACE_MS }))
}

#[cfg(target_arch = "wasm32")]
macro_rules! strict_scalars {
    ($lt:lifetime, $ty:ty, $default:expr) => {
        type Value = $ty;
        fn expecting(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result { f.write_str("any JSON") }
        fn visit_bool<E: ::serde::de::Error>(self, _: bool) -> ::std::result::Result<$ty, E> { ::std::result::Result::Ok($default) }
        fn visit_i64<E: ::serde::de::Error>(self, _: i64) -> ::std::result::Result<$ty, E> { ::std::result::Result::Ok($default) }
        fn visit_u64<E: ::serde::de::Error>(self, _: u64) -> ::std::result::Result<$ty, E> { ::std::result::Result::Ok($default) }
        fn visit_f64<E: ::serde::de::Error>(self, _: f64) -> ::std::result::Result<$ty, E> { ::std::result::Result::Ok($default) }
        fn visit_unit<E: ::serde::de::Error>(self) -> ::std::result::Result<$ty, E> { ::std::result::Result::Ok($default) }
        fn visit_none<E: ::serde::de::Error>(self) -> ::std::result::Result<$ty, E> { ::std::result::Result::Ok($default) }
        fn visit_some<D: ::serde::de::Deserializer<$lt>>(self, d: D) -> ::std::result::Result<$ty, D::Error> { d.deserialize_any(self) }
    };
}
#[cfg(target_arch = "wasm32")]
macro_rules! strict_map {
    ($lt:lifetime, $ty:ty, $default:expr, |$map:ident| $body:block) => {
        impl<$lt> ::serde::de::Deserialize<$lt> for $ty {
            fn deserialize<D: ::serde::de::Deserializer<$lt>>(d: D) -> ::std::result::Result<Self, D::Error> {
                struct V;
                impl<$lt> ::serde::de::Visitor<$lt> for V {
                    crate::machine::draft_gc::strict_scalars!($lt, $ty, $default);
                    fn visit_str<E: ::serde::de::Error>(self, _: &str) -> ::std::result::Result<$ty, E> { ::std::result::Result::Ok($default) }
                    fn visit_seq<A: ::serde::de::SeqAccess<$lt>>(self, mut seq: A) -> ::std::result::Result<$ty, A::Error> {
                        while seq.next_element::<crate::machine::draft_gc::StrictSkip>()?.is_some() {}
                        ::std::result::Result::Ok($default)
                    }
                    fn visit_map<A: ::serde::de::MapAccess<$lt>>(self, mut $map: A) -> ::std::result::Result<$ty, A::Error> $body
                }
                d.deserialize_any(V)
            }
        }
    };
}
#[cfg(target_arch = "wasm32")]
pub(crate) use strict_scalars;
#[cfg(target_arch = "wasm32")]
pub(crate) use strict_map;
#[cfg(target_arch = "wasm32")]
pub(crate) use scan::{KeyStr, StrictSkip, extract_doc_blob_refs, extract_outbox_blob_refs};

/// Shared wasm32 streaming JSON helpers (`opencode-storage` omits `opencode-kit` on `wasm32`) and
/// zero-DOM blob-reference scanning (`{ "blob": { "id" | "ids" } }`, `{ "blob": "<id>" }`, or
/// `"blob:<id>"` URI strings).
#[cfg(target_arch = "wasm32")]
mod scan {
    use std::borrow::Cow;
    use std::collections::{HashMap, HashSet};
    use std::fmt;
    use serde::de::{self, Deserialize, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};

    /// Zero-allocation strict JSON drain: uses `deserialize_any` so skipped values reject lone
    /// surrogates (`\uD800`) and out-of-range numbers (`1e999`) identically to `serde_json::Value`.
    pub(crate) struct StrictSkip;
    strict_map!('de, StrictSkip, StrictSkip, |map| {
        while map.next_entry::<StrictSkip, StrictSkip>()?.is_some() {}
        Ok(StrictSkip)
    });

    /// Zero-copy JSON object key borrowing unescaped keys directly from the input slice.
    pub(crate) struct KeyStr<'a>(pub(crate) Cow<'a, str>);
    impl<'de> Deserialize<'de> for KeyStr<'de> {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = KeyStr<'de>;
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("a string key") }
                fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> { Ok(KeyStr(Cow::Borrowed(v))) }
                fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> { Ok(KeyStr(Cow::Owned(v.to_owned()))) }
                fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> { Ok(KeyStr(Cow::Owned(v))) }
            }
            d.deserialize_str(V)
        }
    }

    fn has_blob_hint(raw: &str) -> bool { raw.contains("blob") || raw.contains("\\u") || raw.contains("\\U") }
    fn push_uri_prefix(s: &str, out: &mut Vec<Option<String>>) {
        if let Some(id) = s.strip_prefix("blob:").filter(|id| !id.is_empty()) { out.push(Some(id.to_owned())); }
    }

    #[derive(Clone, Copy)]
    enum Scan { Any, Blob, Id, Ids, Outbox, Nested(usize) }
    #[derive(Default)]
    struct ScanCtx { staged: Vec<Option<String>>, nested: [Option<String>; 2] }
    struct ScanSeed<'a>(&'a mut ScanCtx, Scan);

    fn scan_map<'de, A: MapAccess<'de>>(mut map: A, ctx: &mut ScanCtx, mode: Scan) -> Result<(), A::Error> {
        let (is_blob, is_outbox) = (matches!(mode, Scan::Blob), matches!(mode, Scan::Outbox));
        let mut emitted: HashMap<String, (usize, usize)> = HashMap::new();
        while let Some(KeyStr(k)) = map.next_key::<KeyStr<'de>>()? {
            if !emitted.is_empty() && let Some((a, b)) = emitted.remove(&*k) {
                for slot in &mut ctx.staged[a..b] { *slot = None; }
            }
            let (sub_mode, nest) = match &*k {
                "blob" => (Scan::Blob, None),
                "id" if is_blob => (Scan::Id, None),
                "ids" if is_blob => (Scan::Ids, None),
                "prompt_json" if is_outbox => (Scan::Nested(0), Some(0)),
                "draft_json" if is_outbox => (Scan::Nested(1), Some(1)),
                _ => (Scan::Any, None),
            };
            if let Some(i) = nest { ctx.nested[i] = None; }
            let start = ctx.staged.len();
            map.next_value_seed(ScanSeed(&mut *ctx, sub_mode))?;
            if ctx.staged.len() > start { emitted.insert(k.into_owned(), (start, ctx.staged.len())); }
        }
        Ok(())
    }

    impl<'de> DeserializeSeed<'de> for ScanSeed<'_> {
        type Value = ();
        fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> { d.deserialize_any(self) }
    }
    impl<'de> Visitor<'de> for ScanSeed<'_> {
        strict_scalars!('de, (), ());
        fn visit_str<E: de::Error>(self, s: &str) -> Result<(), E> {
            match self.1 {
                Scan::Blob | Scan::Id if !s.is_empty() => self.0.staged.push(Some(s.to_owned())),
                Scan::Nested(slot) => self.0.nested[slot] = has_blob_hint(s).then(|| s.to_owned()),
                _ => {}
            }
            push_uri_prefix(s, &mut self.0.staged);
            Ok(())
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
            let elem = if matches!(self.1, Scan::Ids) { Scan::Id } else { Scan::Any };
            while seq.next_element_seed(ScanSeed(&mut *self.0, elem))?.is_some() {}
            Ok(())
        }
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<(), A::Error> { scan_map(map, self.0, self.1) }
    }

    fn extract_uri_blob_refs(raw: &str, out: &mut HashSet<String>) {
        let mut rest = raw;
        while let Some(idx) = rest.find("blob:") {
            let after = &rest[idx + 5..];
            let end = after.bytes().take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')).count();
            if end >= 16 { out.insert(after[..end].to_owned()); }
            rest = &after[end..];
        }
    }

    fn scan_json(raw: &str, mode: Scan, out: &mut HashSet<String>) {
        extract_uri_blob_refs(raw, out);
        if !has_blob_hint(raw) { return; }
        let mut ctx = ScanCtx::default();
        let mut de = serde_json::Deserializer::from_str(raw);
        if de.deserialize_any(ScanSeed(&mut ctx, mode)).is_ok() && de.end().is_ok() {
            out.extend(ctx.staged.into_iter().flatten());
            for inner in ctx.nested.into_iter().flatten() { extract_doc_blob_refs(&inner, out); }
        }
    }

    /// Extracts all referenced blob IDs from a single document row into `out`.
    pub(crate) fn extract_doc_blob_refs(raw: &str, out: &mut HashSet<String>) { scan_json(raw, Scan::Any, out); }

    /// Extracts all referenced blob IDs from a single outbox row (including embedded `prompt_json`
    /// and `draft_json` strings) into `out`.
    pub(crate) fn extract_outbox_blob_refs(raw: &str, out: &mut HashSet<String>) { scan_json(raw, Scan::Outbox, out); }
}
