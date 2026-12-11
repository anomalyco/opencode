//! Folds provider-neutral [`StreamEvent`]s into an [`AssistantMessage`], [`TextResponse`],
//! and [`PartialResponse`] — port of `ResponseFold` in `packages/ai/src/schema/events.ts`.

use std::collections::HashMap;

use crate::schema::events::{StreamEvent, TextResponse, Usage};
use crate::schema::finish::{FinishDetails, PartialResponse};
use crate::schema::media::MediaAsset;
use crate::schema::messages::{
    AssistantContentPart, AssistantMessage, MediaPart, ReasoningPart, TextPart, ToolCallPart,
    ToolResultPart,
};
use crate::schema::options::NativeMetadata;

struct ContentSlot {
    content_index: usize,
    text: String,
    native: Option<NativeMetadata>,
}

/// Stateful accumulator folding one model call's [`StreamEvent`]s into a [`TextResponse`].
#[derive(Default)]
pub struct ResponseFold {
    saw_non_step_start: bool,
    content: Vec<AssistantContentPart>,
    usage: Option<Usage>,
    finish: Option<FinishDetails>,
    text_slots: HashMap<String, ContentSlot>,
    reasoning_slots: HashMap<String, ContentSlot>,
}

impl ResponseFold {
    pub fn new() -> Self {
        Self::default()
    }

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
                self.finish_text(&ev.id, ev.text, ev.native);
            }
            StreamEvent::ReasoningStart(ev) => {
                self.ensure_reasoning(&ev.id, ev.native);
            }
            StreamEvent::ReasoningDelta(ev) => {
                self.push_reasoning_delta(&ev.id, &ev.text, ev.native);
            }
            StreamEvent::ReasoningEnd(ev) => {
                self.finish_reasoning(&ev.id, ev.text, ev.native);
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
            StreamEvent::StepStart(_)
            | StreamEvent::ToolInputStart(_)
            | StreamEvent::ToolInputDelta(_)
            | StreamEvent::ToolInputEnd(_)
            | StreamEvent::ToolInputError(_)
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

    /// Output arrived before a failure, or `None` if nothing meaningful arrived yet.
    pub fn partial(&self) -> Option<PartialResponse> {
        if !self.saw_non_step_start {
            return None;
        }
        let msg = AssistantMessage::new(self.content.clone());
        Some(PartialResponse { text: msg.text() })
    }

    fn ensure_text(&mut self, id: &str, native: Option<NativeMetadata>) {
        if self.text_slots.contains_key(id) {
            return;
        }
        let idx = self.content.len();
        self.content.push(AssistantContentPart::Text(TextPart {
            text: String::new(),
            cache: None,
            native: native.clone(),
        }));
        self.text_slots.insert(
            id.to_owned(),
            ContentSlot {
                content_index: idx,
                text: String::new(),
                native,
            },
        );
    }

    fn push_text_delta(&mut self, id: &str, delta: &str, native: Option<NativeMetadata>) {
        self.ensure_text(id, native.clone());
        if let Some(slot) = self.text_slots.get_mut(id) {
            slot.text.push_str(delta);
            if native.is_some() {
                slot.native = native;
            }
            self.content[slot.content_index] = AssistantContentPart::Text(TextPart {
                text: slot.text.clone(),
                cache: None,
                native: slot.native.clone(),
            });
        }
    }

    fn finish_text(
        &mut self,
        id: &str,
        final_text: Option<String>,
        native: Option<NativeMetadata>,
    ) {
        if final_text.is_some() {
            self.ensure_text(id, native.clone());
        }
        if let Some(slot) = self.text_slots.get_mut(id) {
            if let Some(text) = final_text {
                slot.text = text;
            }
            if native.is_some() {
                slot.native = native;
            }
            self.content[slot.content_index] = AssistantContentPart::Text(TextPart {
                text: slot.text.clone(),
                cache: None,
                native: slot.native.clone(),
            });
        }
    }

    fn ensure_reasoning(&mut self, id: &str, native: Option<NativeMetadata>) {
        if self.reasoning_slots.contains_key(id) {
            return;
        }
        let idx = self.content.len();
        self.content
            .push(AssistantContentPart::Reasoning(ReasoningPart {
                text: String::new(),
                encrypted: None,
                cache: None,
                native: native.clone(),
            }));
        self.reasoning_slots.insert(
            id.to_owned(),
            ContentSlot {
                content_index: idx,
                text: String::new(),
                native,
            },
        );
    }

    fn push_reasoning_delta(&mut self, id: &str, delta: &str, native: Option<NativeMetadata>) {
        self.ensure_reasoning(id, native.clone());
        if let Some(slot) = self.reasoning_slots.get_mut(id) {
            slot.text.push_str(delta);
            if native.is_some() {
                slot.native = native;
            }
            self.content[slot.content_index] = AssistantContentPart::Reasoning(ReasoningPart {
                text: slot.text.clone(),
                encrypted: None,
                cache: None,
                native: slot.native.clone(),
            });
        }
    }

    fn finish_reasoning(
        &mut self,
        id: &str,
        final_text: Option<String>,
        native: Option<NativeMetadata>,
    ) {
        if final_text.is_some() {
            self.ensure_reasoning(id, native.clone());
        }
        if let Some(slot) = self.reasoning_slots.get_mut(id) {
            if let Some(text) = final_text {
                slot.text = text;
            }
            if native.is_some() {
                slot.native = native;
            }
            self.content[slot.content_index] = AssistantContentPart::Reasoning(ReasoningPart {
                text: slot.text.clone(),
                encrypted: None,
                cache: None,
                native: slot.native.clone(),
            });
        }
    }
}
