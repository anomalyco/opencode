//! Folds provider-neutral [`StreamEvent`]s into an [`AssistantMessage`], [`TextResponse`],
//! and [`PartialResponse`] — port of `ResponseFold` in `packages/ai/src/schema/events.ts`.

use std::collections::HashMap;

use crate::schema::events::{StreamEvent, TextResponse, ToolInputErrorEvent, Usage};
use crate::schema::finish::{FinishDetails, PartialResponse};
use crate::schema::media::MediaAsset;
use crate::schema::messages::{
    AssistantContentPart, AssistantMessage, MediaPart, ReasoningPart, TextPart, ToolCallPart,
    ToolResultPart,
};
use crate::schema::options::NativeMetadata;

/// Stateful accumulator folding one model call's [`StreamEvent`]s into a [`TextResponse`].
///
/// `content` is the single source of truth for accumulated text and reasoning parts;
/// `text_slots` and `reasoning_slots` store only indices into `content` so every delta
/// appends in amortized O(1) without cloning accumulated text.
#[derive(Default)]
pub struct ResponseFold {
    saw_non_step_start: bool,
    content: Vec<AssistantContentPart>,
    invalid_inputs: Vec<ToolInputErrorEvent>,
    usage: Option<Usage>,
    finish: Option<FinishDetails>,
    text_slots: HashMap<String, usize>,
    reasoning_slots: HashMap<String, usize>,
}

impl ResponseFold {
    pub fn new() -> Self {
        Self::default()
    }

    /// Fold an owned [`StreamEvent`] into this accumulator.
    pub fn push(&mut self, event: StreamEvent) {
        if matches!(event, StreamEvent::Raw(_)) {
            return;
        }
        if !matches!(event, StreamEvent::StepStart(_)) {
            self.saw_non_step_start = true;
        }
        match event {
            StreamEvent::Compaction(part) => {
                self.content.push(AssistantContentPart::Compaction(part));
            }
            StreamEvent::TextStart(ev) => {
                self.ensure_text(&ev.id, ev.native);
            }
            StreamEvent::TextDelta(ev) => {
                self.push_text_delta(&ev.id, &ev.text, ev.native);
            }
            StreamEvent::TextEnd(ev) => {
                self.finish_text(&ev.id, ev.text.as_deref(), ev.native);
            }
            StreamEvent::ReasoningStart(ev) => {
                self.ensure_reasoning(&ev.id, ev.native);
            }
            StreamEvent::ReasoningDelta(ev) => {
                self.push_reasoning_delta(&ev.id, &ev.text, ev.native);
            }
            StreamEvent::ReasoningEnd(ev) => {
                self.finish_reasoning(&ev.id, ev.text.as_deref(), ev.native);
            }
            StreamEvent::ToolCall(ev) => {
                self.content
                    .push(AssistantContentPart::ToolCall(ToolCallPart {
                        id: ev.id,
                        name: ev.name,
                        namespace: ev.namespace,
                        input: ev.input,
                        provider_executed: ev.provider_executed,
                        cache: None,
                        native: ev.native,
                    }));
            }
            StreamEvent::ToolResult(ev) => {
                self.content
                    .push(AssistantContentPart::ToolResult(ToolResultPart {
                        id: ev.id,
                        name: ev.name,
                        namespace: ev.namespace,
                        result: ev.result,
                        running: None,
                        provider_executed: ev.provider_executed,
                        cache: None,
                        native: ev.native,
                    }));
            }
            StreamEvent::Media(ev) => {
                let MediaAsset { .. } = &ev.media;
                self.content.push(AssistantContentPart::Media(MediaPart {
                    media: ev.media,
                    filename: None,
                    cache: None,
                    native: ev.native,
                }));
            }
            StreamEvent::StepFinish(ev) => {
                if ev.usage.is_some() {
                    self.usage = ev.usage;
                }
            }
            StreamEvent::Finish(ev) => {
                if ev.usage.is_some() {
                    self.usage = ev.usage;
                }
                self.finish = Some(ev.finish);
            }
            StreamEvent::ToolInputError(ev) => {
                self.invalid_inputs.push(ev);
            }
            StreamEvent::StepStart(_)
            | StreamEvent::ToolInputStart(_)
            | StreamEvent::ToolInputDelta(_)
            | StreamEvent::ToolInputEnd(_)
            | StreamEvent::Raw(_) => {}
        }
    }

    /// Fold a borrowed [`StreamEvent`] without cloning text/reasoning deltas on the hot path.
    pub fn push_ref(&mut self, event: &StreamEvent) {
        if matches!(event, StreamEvent::Raw(_)) {
            return;
        }
        if !matches!(event, StreamEvent::StepStart(_)) {
            self.saw_non_step_start = true;
        }
        match event {
            StreamEvent::Compaction(part) => {
                self.content
                    .push(AssistantContentPart::Compaction(part.clone()));
            }
            StreamEvent::TextStart(ev) => {
                self.ensure_text(&ev.id, ev.native.clone());
            }
            StreamEvent::TextDelta(ev) => {
                self.push_text_delta(&ev.id, &ev.text, ev.native.clone());
            }
            StreamEvent::TextEnd(ev) => {
                self.finish_text(&ev.id, ev.text.as_deref(), ev.native.clone());
            }
            StreamEvent::ReasoningStart(ev) => {
                self.ensure_reasoning(&ev.id, ev.native.clone());
            }
            StreamEvent::ReasoningDelta(ev) => {
                self.push_reasoning_delta(&ev.id, &ev.text, ev.native.clone());
            }
            StreamEvent::ReasoningEnd(ev) => {
                self.finish_reasoning(&ev.id, ev.text.as_deref(), ev.native.clone());
            }
            StreamEvent::ToolCall(ev) => {
                self.content
                    .push(AssistantContentPart::ToolCall(ToolCallPart {
                        id: ev.id.clone(),
                        name: ev.name.clone(),
                        namespace: ev.namespace.clone(),
                        input: ev.input.clone(),
                        provider_executed: ev.provider_executed,
                        cache: None,
                        native: ev.native.clone(),
                    }));
            }
            StreamEvent::ToolResult(ev) => {
                self.content
                    .push(AssistantContentPart::ToolResult(ToolResultPart {
                        id: ev.id.clone(),
                        name: ev.name.clone(),
                        namespace: ev.namespace.clone(),
                        result: ev.result.clone(),
                        running: None,
                        provider_executed: ev.provider_executed,
                        cache: None,
                        native: ev.native.clone(),
                    }));
            }
            StreamEvent::Media(ev) => {
                let MediaAsset { .. } = &ev.media;
                self.content.push(AssistantContentPart::Media(MediaPart {
                    media: ev.media.clone(),
                    filename: None,
                    cache: None,
                    native: ev.native.clone(),
                }));
            }
            StreamEvent::StepFinish(ev) => {
                if ev.usage.is_some() {
                    self.usage = ev.usage.clone();
                }
            }
            StreamEvent::Finish(ev) => {
                if ev.usage.is_some() {
                    self.usage = ev.usage.clone();
                }
                self.finish = Some(ev.finish.clone());
            }
            StreamEvent::ToolInputError(ev) => {
                self.invalid_inputs.push(ev.clone());
            }
            StreamEvent::StepStart(_)
            | StreamEvent::ToolInputStart(_)
            | StreamEvent::ToolInputDelta(_)
            | StreamEvent::ToolInputEnd(_)
            | StreamEvent::Raw(_) => {}
        }
    }

    /// Return the completed [`TextResponse`] only when a terminal `Finish` event was observed.
    pub fn complete(self) -> Option<TextResponse> {
        let finish = self.finish?;
        Some(TextResponse {
            message: AssistantMessage::new(self.content),
            usage: self.usage,
            finish,
        })
    }

    /// Consume this fold and return both the completed [`TextResponse`] and any malformed tool-input events.
    pub fn into_parts(self) -> (Option<TextResponse>, Vec<ToolInputErrorEvent>) {
        let invalid = self.invalid_inputs;
        let response = self.finish.map(|finish| TextResponse {
            message: AssistantMessage::new(self.content),
            usage: self.usage,
            finish,
        });
        (response, invalid)
    }

    /// Borrow accumulated malformed tool-input events from this step.
    #[allow(dead_code)]
    pub fn invalid_inputs(&self) -> &[ToolInputErrorEvent] {
        &self.invalid_inputs
    }

    /// Snapshot the assistant message accumulated so far.
    pub fn assistant_message(&self) -> AssistantMessage {
        AssistantMessage::new(self.content.clone())
    }

    /// Borrow the latest usage observed in this step.
    pub fn usage(&self) -> Option<&Usage> {
        self.usage.as_ref()
    }

    /// Output arrived before a failure, or `None` if nothing meaningful arrived yet.
    pub fn partial(&self) -> Option<PartialResponse> {
        if !self.saw_non_step_start {
            return None;
        }
        let text = self
            .content
            .iter()
            .filter_map(|part| match part {
                AssistantContentPart::Text(t) => Some(t.text.as_str()),
                _ => None,
            })
            .collect();
        Some(PartialResponse { text })
    }

    /// Build a [`PartialResponse`] directly from an [`AssistantMessage`].
    pub fn partial_of(message: &AssistantMessage) -> PartialResponse {
        PartialResponse {
            text: message.text(),
        }
    }

    fn ensure_text(&mut self, id: &str, native: Option<NativeMetadata>) -> usize {
        if let Some(&idx) = self.text_slots.get(id) {
            return idx;
        }
        let idx = self.content.len();
        self.content.push(AssistantContentPart::Text(TextPart {
            text: String::new(),
            cache: None,
            native,
        }));
        self.text_slots.insert(id.to_owned(), idx);
        idx
    }

    fn push_text_delta(&mut self, id: &str, delta: &str, native: Option<NativeMetadata>) {
        let idx = self.ensure_text(id, native.clone());
        if let Some(AssistantContentPart::Text(part)) = self.content.get_mut(idx) {
            part.text.push_str(delta);
            if native.is_some() {
                part.native = native;
            }
        }
    }

    fn finish_text(&mut self, id: &str, final_text: Option<&str>, native: Option<NativeMetadata>) {
        let idx = if final_text.is_some() {
            Some(self.ensure_text(id, native.clone()))
        } else {
            self.text_slots.get(id).copied()
        };
        if let Some(idx) = idx
            && let Some(AssistantContentPart::Text(part)) = self.content.get_mut(idx)
        {
            if let Some(text) = final_text {
                part.text.clear();
                part.text.push_str(text);
            }
            if native.is_some() {
                part.native = native;
            }
        }
    }

    fn ensure_reasoning(&mut self, id: &str, native: Option<NativeMetadata>) -> usize {
        if let Some(&idx) = self.reasoning_slots.get(id) {
            return idx;
        }
        let idx = self.content.len();
        self.content
            .push(AssistantContentPart::Reasoning(ReasoningPart {
                text: String::new(),
                encrypted: None,
                cache: None,
                native,
            }));
        self.reasoning_slots.insert(id.to_owned(), idx);
        idx
    }

    fn push_reasoning_delta(&mut self, id: &str, delta: &str, native: Option<NativeMetadata>) {
        let idx = self.ensure_reasoning(id, native.clone());
        if let Some(AssistantContentPart::Reasoning(part)) = self.content.get_mut(idx) {
            part.text.push_str(delta);
            if native.is_some() {
                part.native = native;
            }
        }
    }

    fn finish_reasoning(
        &mut self,
        id: &str,
        final_text: Option<&str>,
        native: Option<NativeMetadata>,
    ) {
        let idx = if final_text.is_some() {
            Some(self.ensure_reasoning(id, native.clone()))
        } else {
            self.reasoning_slots.get(id).copied()
        };
        if let Some(idx) = idx
            && let Some(AssistantContentPart::Reasoning(part)) = self.content.get_mut(idx)
        {
            if let Some(text) = final_text {
                part.text.clear();
                part.text.push_str(text);
            }
            if native.is_some() {
                part.native = native;
            }
        }
    }
}
