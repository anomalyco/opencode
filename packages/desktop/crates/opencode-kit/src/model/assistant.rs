//! Packed [`Assistant`] message step and boxed [`AssistantCold`] rare fields.

use std::num::NonZeroU64;
use std::sync::Arc;

use super::{
    InternedStr, ModelRef, OptTimestamp, PackedTokens, Part, Parts, Retry, StepError, TextPhase,
    Tokens,
};

/// A preview is rendered as loading only while its disclosure is open.
/// A failed read leaves the original preview available for a manual retry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum HistoryDetails {
    #[default]
    Full,
    Preview,
    Failed,
}

impl HistoryDetails {
    pub fn from_preview(deferred: bool) -> Self {
        if deferred { Self::Preview } else { Self::Full }
    }
}

/// Sparse per-step fields boxed behind [`Assistant::cold`] (`None` on most healthy steps).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AssistantCold {
    /// At least one collapsed part must be fetched before display.
    pub details: HistoryDetails,
    /// Optional provider `native.phase` labels by `parts` index (empty unless the provider sent one).
    pub text_phases: Vec<(usize, TextPhase)>,
    pub error: Option<String>,
    /// The error's details, beside its message in `error`.
    pub failure: Option<StepError>,
    /// The server is waiting to try this step again.
    pub retry: Option<Retry>,
    /// The files the step changed, by path (`snapshot.files`), for its turn's Changed files.
    pub changed: Vec<String>,
    /// Exact 64-bit token counters when any field exceeds `u32::MAX`.
    pub tokens_overflow: Option<Tokens>,
}

impl AssistantCold {
    pub fn is_empty(&self) -> bool {
        self.details == HistoryDetails::Full && self.text_phases.is_empty()
            && self.error.is_none()
            && self.failure.is_none()
            && self.retry.is_none()
            && self.changed.is_empty()
            && self.tokens_overflow.is_none()
    }
}

#[derive(Clone, Debug, Default)]
pub struct Assistant {
    pub id: String,
    pub completed: OptTimestamp,
    pub parts: Parts,
    pub cost: f64,
    /// Inline 32-bit step tokens; counters exceeding `u32::MAX` spill into `cold.tokens_overflow`.
    /// Mutate via [`Self::set_tokens`] / [`Self::update_tokens`] to keep `tokens` and `cold` in sync.
    pub tokens: PackedTokens,
    /// When it started, or 0 when unknown.
    pub created: i64,
    /// When the provider streamed its first output token (`time.firstToken`); none before then,
    /// or for steps recorded before the server kept it.
    pub first_token: OptTimestamp,
    /// When the provider's response body ended (`time.streamed`), before its tools ran.
    pub streamed: OptTimestamp,
    /// The model that ran it (`model` in `/api` and `session.step.started`), as Desktop's reply
    /// footer names it; `None` until known. Interned across steps via [`super::intern_model`].
    pub model: Option<Arc<ModelRef>>,
    /// The agent that ran it, as the footer names it when agents are shown. Interned via [`super::intern_agent`].
    pub agent: Option<InternedStr>,
    /// Rare per-step fields (`error`, `failure`, `retry`, `text_phases`, `changed`, token overflow).
    /// Mutate via [`Self::set_tokens`] / `set_*` helpers so overflow tokens and empty boxes stay in sync.
    pub cold: Option<Box<AssistantCold>>,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<Assistant>() <= 160);
    assert!(size_of::<super::NoticeKind>() <= 112);
    assert!(size_of::<super::Notice>() <= 136);
    assert!(size_of::<super::Message>() <= 168);
};

impl Assistant {
    pub fn details(&self) -> HistoryDetails { self.cold.as_ref().map_or(HistoryDetails::Full, |c| c.details) }
    pub fn deferred(&self) -> bool { self.details() != HistoryDetails::Full }

    pub fn set_details(&mut self, details: HistoryDetails) {
        if self.details() == details { return; }
        self.cold_mut().details = details;
        self.prune_cold();
        self.parts.restamp();
    }

    pub fn part_gen(&self, part: usize) -> Option<NonZeroU64> {
        self.parts.gen_of(part)
    }

    pub(super) fn restamp_parts(&mut self) {
        self.parts.restamp();
    }

    pub(super) fn push_part(&mut self, part: Part) {
        self.parts.push(part);
    }

    fn cold_mut(&mut self) -> &mut AssistantCold {
        self.cold.get_or_insert_with(Default::default)
    }

    fn prune_cold(&mut self) {
        if self.cold.as_deref().is_some_and(AssistantCold::is_empty) {
            self.cold = None;
        }
    }

    pub(super) fn box_cold(cold: AssistantCold) -> Option<Box<AssistantCold>> {
        (!cold.is_empty()).then(|| Box::new(cold))
    }

    #[inline]
    pub fn has_tokens(&self) -> bool {
        self.tokens().is_some()
    }

    #[inline]
    pub fn tokens(&self) -> Option<Tokens> {
        self.tokens.get(self.cold.as_deref())
    }

    pub fn set_tokens(&mut self, tokens: Option<Tokens>) {
        match tokens {
            None => {
                self.tokens = PackedTokens::default();
                if let Some(c) = self.cold.as_deref_mut() {
                    c.tokens_overflow = None;
                    self.prune_cold();
                }
            }
            Some(t) => match PackedTokens::try_inline(t) {
                Some(packed) => {
                    self.tokens = packed;
                    if let Some(c) = self.cold.as_deref_mut() {
                        c.tokens_overflow = None;
                        self.prune_cold();
                    }
                }
                None => {
                    self.tokens = PackedTokens::overflow();
                    self.cold_mut().tokens_overflow = Some(t);
                }
            },
        }
    }

    pub fn update_tokens(&mut self, f: impl FnOnce(&mut Tokens)) {
        if let Some(mut t) = self.tokens() {
            f(&mut t);
            self.set_tokens(Some(t));
        }
    }

    #[inline]
    pub fn error(&self) -> Option<&str> {
        self.cold.as_deref().and_then(|c| c.error.as_deref())
    }

    #[inline]
    pub fn has_error(&self) -> bool {
        self.error().is_some()
    }

    pub fn set_error(&mut self, error: Option<String>) {
        match error {
            Some(mut e) => {
                shrink_exact(&mut e);
                self.cold_mut().error = Some(e);
            }
            None if self.cold.is_some() => {
                if let Some(c) = self.cold.as_deref_mut() {
                    c.error = None;
                }
                self.prune_cold();
            }
            None => {}
        }
    }

    #[inline]
    pub fn failure(&self) -> Option<&StepError> {
        self.cold.as_deref().and_then(|c| c.failure.as_ref())
    }

    pub fn set_failure(&mut self, failure: Option<StepError>) {
        match failure {
            Some(f) => self.cold_mut().failure = Some(f),
            None if self.cold.is_some() => {
                if let Some(c) = self.cold.as_deref_mut() {
                    c.failure = None;
                }
                self.prune_cold();
            }
            None => {}
        }
    }

    #[inline]
    pub fn retry(&self) -> Option<&Retry> {
        self.cold.as_deref().and_then(|c| c.retry.as_ref())
    }

    pub fn set_retry(&mut self, retry: Option<Retry>) {
        match retry {
            Some(r) => self.cold_mut().retry = Some(r),
            None if self.cold.is_some() => {
                if let Some(c) = self.cold.as_deref_mut() {
                    c.retry = None;
                }
                self.prune_cold();
            }
            None => {}
        }
    }

    pub fn take_retry(&mut self) -> Option<Retry> {
        let taken = self.cold.as_deref_mut().and_then(|c| c.retry.take());
        if taken.is_some() {
            self.prune_cold();
        }
        taken
    }

    pub fn clear_error_state(&mut self) {
        if let Some(c) = self.cold.as_deref_mut() {
            c.retry = None;
            c.error = None;
            c.failure = None;
            self.prune_cold();
        }
    }

    #[inline]
    pub fn text_phases(&self) -> &[(usize, TextPhase)] {
        self.cold.as_deref().map_or(&[], |c| c.text_phases.as_slice())
    }

    #[inline]
    pub fn changed(&self) -> &[String] {
        self.cold.as_deref().map_or(&[], |c| c.changed.as_slice())
    }

    pub fn set_changed(&mut self, mut changed: Vec<String>) {
        if changed.is_empty() {
            if let Some(c) = self.cold.as_deref_mut() {
                c.changed.clear();
                c.changed.shrink_to_fit();
                self.prune_cold();
            }
        } else {
            if changed.capacity() > changed.len() {
                changed.shrink_to_fit();
            }
            for path in &mut changed {
                shrink_exact(path);
            }
            self.cold_mut().changed = changed;
        }
    }

    pub(super) fn shrink_settled(&mut self) {
        shrink_exact(&mut self.id);
        self.parts.shrink_settled();
        if let Some(c) = self.cold.as_deref_mut() {
            if c.text_phases.capacity() > c.text_phases.len() {
                c.text_phases.shrink_to_fit();
            }
            if c.changed.capacity() > c.changed.len() {
                c.changed.shrink_to_fit();
            }
            for path in &mut c.changed {
                shrink_exact(path);
            }
            if let Some(err) = &mut c.error {
                shrink_exact(err);
            }
            if let Some(f) = &mut c.failure {
                shrink_exact(&mut f.kind);
                shrink_exact(&mut f.message);
                if let Some(body) = &mut f.body {
                    shrink_exact(body);
                }
            }
            if let Some(r) = &mut c.retry {
                shrink_exact(&mut r.message);
            }
            self.prune_cold();
        }
    }

    pub fn text_phase(&self, part: usize) -> Option<TextPhase> {
        self.text_phases().iter().find_map(|&(idx, phase)| (idx == part).then_some(phase))
    }

    pub fn set_text_phase(&mut self, part: usize, phase: TextPhase) {
        let phases = &mut self.cold_mut().text_phases;
        if let Some((_, existing)) = phases.iter_mut().find(|(idx, _)| *idx == part) {
            *existing = phase;
        } else {
            phases.push((part, phase));
        }
    }
}

#[inline]
fn shrink_exact(s: &mut String) {
    if s.capacity() > s.len() {
        s.shrink_to_fit();
    }
}
