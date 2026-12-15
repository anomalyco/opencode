//! Zero-DOM `session.text.{started,delta,ended}`, `session.reasoning.{started,delta,ended}`, and
//! `session.step.streamed` application for [`super::Transcript`], preserving cold-chunk unpack,
//! streaming guards, `TextPhase`, `AppendEvent` lineage proofs, and stream-gap barrier semantics.

use std::collections::HashSet;

use super::order::{new_stream_part, slot};
use super::streaming::{is_streaming, mark_streaming, stream_ordinal, unmark_streaming};
use super::super::{OptTimestamp, Part, ProseText, ReasoningText, TextPhase};
use super::{AppendEvent, Transcript, UNSEEN};

impl Transcript {
    /// Zero-DOM fast path for `session.text.delta` / `session.reasoning.delta`
    /// (matches [`Self::apply_from`]'s delta arm, including cold-chunk unpack).
    pub fn apply_delta_direct(
        &mut self,
        sid: &str,
        mid: &str,
        want_text: bool,
        ordinal: Option<usize>,
        delta: &str,
        now: i64,
    ) -> Option<usize> {
        if sid != self.session.as_str() {
            return None;
        }
        let unpacked = self.has_cold() && !mid.is_empty() && self.unpack_to_id(mid) > 0;
        let hit = self.apply_delta_hot(mid, want_text, ordinal, delta, now);
        if unpacked { Some(0) } else { hit }
    }

    /// Zero-DOM fast path for `session.text.delta` / `session.reasoning.delta` under an active
    /// stream-gap barrier (matches [`Self::apply_caught_from`]'s delta behavior).
    #[allow(clippy::too_many_arguments)]
    pub fn apply_caught_delta_direct(
        &mut self,
        sid: &str,
        mid: &str,
        want_text: bool,
        ordinal: Option<usize>,
        delta: &str,
        now: i64,
        gapped: &mut HashSet<String>,
    ) -> (Option<usize>, bool) {
        if sid != self.session.as_str() {
            return (None, false);
        }
        if gapped.contains(UNSEEN) && !mid.is_empty() && !self.contains_id(mid) {
            gapped.insert(mid.to_owned());
        }
        if gapped.contains(mid) {
            return (None, false);
        }
        (self.apply_delta_direct(sid, mid, want_text, ordinal, delta, now), false)
    }

    /// Zero-DOM fast path for `session.step.streamed`
    /// (matches [`Self::apply_from`]'s `"session.step.streamed"` arm, including cold-chunk unpack).
    pub fn apply_step_streamed_direct(&mut self, sid: &str, mid: &str, now: i64) -> Option<usize> {
        if sid != self.session.as_str() {
            return None;
        }
        let unpacked = self.has_cold() && !mid.is_empty() && self.unpack_to_id(mid) > 0;
        let hit = self.with_assistant_mut(mid, |a| a.streamed = OptTimestamp::some(now));
        if unpacked { Some(0) } else { hit }
    }

    /// Zero-DOM fast path for `session.text.started`, `session.text.ended`,
    /// `session.reasoning.started`, and `session.reasoning.ended` (matches [`Self::apply_from`]
    /// and [`Self::apply_caught_from`], including cold-chunk unpack, streaming guards,
    /// `TextPhase`, and `AppendEvent` lineage proofs).
    #[allow(clippy::too_many_arguments)]
    pub fn apply_part_lifecycle_direct(
        &mut self,
        sid: &str,
        mid: &str,
        is_text: bool,
        is_ended: bool,
        ordinal: Option<usize>,
        text: Option<&str>,
        text_phase: Option<TextPhase>,
        now: i64,
    ) -> Option<usize> {
        if sid != self.session.as_str() {
            return None;
        }
        let unpacked = self.has_cold() && !mid.is_empty() && self.unpack_to_id(mid) > 0;
        let hit = if is_ended {
            self.apply_part_ended_hot(mid, is_text, ordinal, text, text_phase, now)
        } else {
            self.apply_part_started_hot(mid, is_text, ordinal, text_phase, now)
        };
        if unpacked { Some(0) } else { hit }
    }

    pub(super) fn apply_part_started_hot(
        &mut self,
        mid: &str,
        is_text: bool,
        ordinal: Option<usize>,
        text_phase: Option<TextPhase>,
        now: i64,
    ) -> Option<usize> {
        let (msg_at, a) = self.assistant_at(mid)?;
        let part = new_stream_part(is_text, String::new(), now, OptTimestamp::NONE);
        let at = slot(&a.parts, is_text, ordinal);
        let idx = at.unwrap_or(a.parts.len());
        match at {
            Some(i) => a.parts.set(i, part),
            None => a.push_part(part),
        }
        mark_streaming(mid, is_text, stream_ordinal(&a.parts, is_text, ordinal));
        if is_text && let Some(phase) = text_phase {
            a.set_text_phase(idx, phase);
        }
        if let Some(part_gen) = a.part_gen(idx) {
            self.append_proofs.step(AppendEvent::Start {
                msg_id: mid,
                part_idx: idx,
                part_gen,
                len: 0,
            });
        }
        if is_text {
            self.index
                .get_mut()
                .on_assistant_text_changed(true, msg_at, &self.messages, self.structural_rev);
        } else {
            self.index
                .get_mut()
                .on_meta_only(true, &self.messages, self.structural_rev);
        }
        Some(msg_at)
    }

    pub(super) fn apply_part_ended_hot(
        &mut self,
        mid: &str,
        want_text: bool,
        ordinal: Option<usize>,
        full: Option<&str>,
        text_phase: Option<TextPhase>,
        now: i64,
    ) -> Option<usize> {
        let (msg_at, a) = self.assistant_at(mid)?;
        unmark_streaming(mid, want_text, stream_ordinal(&a.parts, want_text, ordinal));
        let idx = slot(&a.parts, want_text, ordinal).or_else(|| slot(&a.parts, want_text, None));
        if let Some(k) = idx {
            let before_gen = a.part_gen(k);
            let replaced = if want_text {
                let changed = a.parts.finish_text(k, full);
                if let Some(phase) = text_phase {
                    a.set_text_phase(k, phase);
                }
                changed
            } else {
                let len = a.parts.update(k, |part| {
                    let Part::Reasoning { text, completed, .. } = part else {
                        unreachable!()
                    };
                    if let Some(f) = full {
                        text.set_settled(f);
                    } else {
                        text.settle();
                    }
                    *completed = OptTimestamp::some(now);
                    text.len()
                })?;
                if full.is_none()
                    && let Some(after_gen) = a.part_gen(k)
                {
                    self.append_proofs.step(AppendEvent::NoopGenBump {
                        msg_id: mid,
                        part_idx: k,
                        before_gen,
                        after_gen,
                        len,
                    });
                }
                full.is_some()
            };
            if replaced {
                self.append_proofs.step(AppendEvent::InvalidatePart {
                    msg_id: mid,
                    part_idx: k,
                });
            }
        } else {
            let f = full?;
            let idx = a.parts.len();
            let part = if want_text {
                Part::Text { text: ProseText::live(f.to_owned()) }
            } else {
                Part::Reasoning {
                    text: ReasoningText::settled(f),
                    started: now,
                    completed: OptTimestamp::some(now),
                }
            };
            a.push_part(part);
            if want_text && let Some(phase) = text_phase {
                a.set_text_phase(idx, phase);
            }
            self.append_proofs.step(AppendEvent::InvalidatePart {
                msg_id: mid,
                part_idx: idx,
            });
        }
        if want_text {
            self.index
                .get_mut()
                .on_assistant_text_changed(true, msg_at, &self.messages, self.structural_rev);
        } else {
            self.index
                .get_mut()
                .on_meta_only(true, &self.messages, self.structural_rev);
        }
        Some(msg_at)
    }

    pub(super) fn apply_delta_hot(
        &mut self,
        mid: &str,
        want_text: bool,
        ordinal: Option<usize>,
        delta: &str,
        now: i64,
    ) -> Option<usize> {
        let (msg_at, a) = self.assistant_at(mid)?;
        let ord = stream_ordinal(&a.parts, want_text, ordinal);
        let at = slot(&a.parts, want_text, ordinal).or_else(|| slot(&a.parts, want_text, None));
        if let Some(k) = at {
            let (before_gen, before_len) = match a.parts.get(k) {
                Some(Part::Text { text }) => {
                    // A part read mid-stream came back empty and missed earlier deltas; wait
                    // for `session.text.ended`'s full text (`data.ts:1239`, `opencode#68097`).
                    if !is_streaming(mid, want_text, ord) && text.is_empty() {
                        return None;
                    }
                    (a.part_gen(k), text.len())
                }
                Some(Part::Reasoning { text, .. }) => {
                    if !is_streaming(mid, want_text, ord) && text.is_empty() {
                        return None;
                    }
                    (a.part_gen(k), text.len())
                }
                _ => unreachable!(),
            };
            a.parts.update(k, |part| match part {
                Part::Text { text } => text.push_str(delta),
                Part::Reasoning { text, .. } => text.push_str(delta),
                Part::Tool(_) => {}
            });
            if let Some(after_gen) = a.part_gen(k) {
                self.append_proofs.step(AppendEvent::Append {
                    msg_id: mid,
                    part_idx: k,
                    before_gen,
                    before_len,
                    after_gen,
                    after_len: before_len + delta.len(),
                });
            }
        } else {
            if !is_streaming(mid, want_text, ord) {
                return None;
            }
            let idx = a.parts.len();
            a.push_part(new_stream_part(want_text, delta.to_owned(), now, OptTimestamp::NONE));
            if let Some(part_gen) = a.part_gen(idx) {
                self.append_proofs.step(AppendEvent::Start {
                    msg_id: mid,
                    part_idx: idx,
                    part_gen,
                    len: delta.len(),
                });
            }
        }
        if want_text {
            self.index
                .get_mut()
                .on_assistant_text_changed(true, msg_at, &self.messages, self.structural_rev);
        } else {
            self.index
                .get_mut()
                .on_meta_only(true, &self.messages, self.structural_rev);
        }
        Some(msg_at)
    }
}
