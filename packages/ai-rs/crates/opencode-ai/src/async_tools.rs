//! Async tool lowering and history folding for routes without native async tools.
//!
//! Port of `packages/ai/src/async-tools.ts`.

use std::collections::{BTreeMap, BTreeSet};

use crate::protocols::prepare::tools_update;
use crate::schema::messages::{
    AssistantMessage, Message, SystemMessage, ToolMessage, ToolResultPart,
};
use crate::schema::request::Request;
use crate::schema::tools::{ToolChanges, ToolDefinition, ToolEntry, ToolNamespace};

/// Whether the request's route sends async tools: its protocol lowers them and its model accepts them.
pub fn async_tools_enabled(request: &Request, protocol_supports_async: bool) -> bool {
    protocol_supports_async
        && request
            .model
            .capabilities()
            .tools
            .as_ref()
            .and_then(|t| t.async_tools)
            == Some(true)
}

/// Return `request` unchanged when async tools are enabled on this route, or fold running/final
/// tool results into ordinary calls and strip `async` from tool definitions elsewhere.
pub fn apply_async_tools(request: &Request, protocol_supports_async: bool) -> Request {
    if async_tools_enabled(request, protocol_supports_async) {
        return request.clone();
    }
    let folded_messages = fold_results(&request.messages);
    let has_any_async = has_async(&request.tools)
        || request
            .messages
            .iter()
            .any(|msg| tools_update(msg).is_some_and(|c| has_async(&c.add)));
    if folded_messages.is_none() && !has_any_async {
        return request.clone();
    }

    let mut out = request.clone();
    out.tools = strip_async(&request.tools);
    let source_messages = folded_messages.as_deref().unwrap_or(&request.messages);
    out.messages = source_messages
        .iter()
        .map(|msg| match msg {
            Message::System(sys) => match &sys.tools {
                Some(changes) => Message::System(SystemMessage {
                    content: sys.content.clone(),
                    effort: sys.effort.clone(),
                    tools: Some(ToolChanges {
                        add: strip_async(&changes.add),
                        remove: changes.remove.clone(),
                    }),
                }),
                None => Message::System(sys.clone()),
            },
            other => other.clone(),
        })
        .collect();
    out
}

/// Fold running calls' final results into the first running result's place, dropping later
/// results for those call IDs and joining assistant messages left adjacent by an emptied tool message.
fn fold_results(messages: &[Message]) -> Option<Vec<Message>> {
    let mut running: BTreeSet<&str> = BTreeSet::new();
    let mut finals: BTreeMap<&str, &ToolResultPart> = BTreeMap::new();

    for message in messages {
        if let Message::Tool(tool_msg) = message {
            for part in &tool_msg.content {
                if part.running == Some(true) {
                    running.insert(part.id.as_str());
                } else if running.contains(part.id.as_str())
                    && !finals.contains_key(part.id.as_str())
                {
                    finals.insert(part.id.as_str(), part);
                }
            }
        }
    }

    if running.is_empty() {
        return None;
    }

    let mut placed: BTreeSet<&str> = BTreeSet::new();
    let mut folded: Vec<Message> = Vec::with_capacity(messages.len());
    let mut dropped = false;

    for message in messages {
        match message {
            Message::Assistant(assistant) if dropped => {
                if let Some(Message::Assistant(prev)) = folded.last_mut() {
                    let mut combined = prev.content.clone();
                    combined.extend(assistant.content.iter().cloned());
                    *prev = AssistantMessage::new(combined);
                } else {
                    folded.push(message.clone());
                }
                dropped = false;
            }
            Message::Tool(tool_msg) => {
                dropped = false;
                let mut content = Vec::new();
                for part in &tool_msg.content {
                    if !running.contains(part.id.as_str()) {
                        content.push(part.clone());
                        continue;
                    }
                    if placed.contains(part.id.as_str()) {
                        continue;
                    }
                    placed.insert(part.id.as_str());
                    let mut resolved = finals
                        .get(part.id.as_str())
                        .copied()
                        .unwrap_or(part)
                        .clone();
                    resolved.running = None;
                    content.push(resolved);
                }
                if content.is_empty() {
                    dropped = true;
                } else {
                    folded.push(Message::Tool(ToolMessage { content }));
                }
            }
            other => {
                folded.push(other.clone());
                dropped = false;
            }
        }
    }

    Some(folded)
}

fn has_async(tools: &[ToolEntry]) -> bool {
    tools.iter().any(|entry| match entry {
        ToolEntry::Tool(def) => def.is_async.is_some(),
        ToolEntry::Namespace(ns) => has_async(&ns.tools),
    })
}

fn strip_async(tools: &[ToolEntry]) -> Vec<ToolEntry> {
    tools
        .iter()
        .map(|entry| match entry {
            ToolEntry::Tool(def) => {
                let mut cloned: ToolDefinition = (**def).clone();
                cloned.is_async = None;
                ToolEntry::Tool(Box::new(cloned))
            }
            ToolEntry::Namespace(ns) => ToolEntry::Namespace(ToolNamespace {
                name: ns.name.clone(),
                description: ns.description.clone(),
                tools: strip_async(&ns.tools),
            }),
        })
        .collect()
}
