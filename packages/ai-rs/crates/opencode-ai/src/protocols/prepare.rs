//! Request preparation passes shared across protocols: tool history normalization,
//! mid-conversation tool & effort updates, automatic cache-breakpoint placement,
//! canonical JSON, and billing extraction.

#[cfg(any(test, proto_anthropic_messages, proto_open_responses))]
use std::borrow::Cow;
#[cfg(any(test, proto_anthropic_messages))]
use std::collections::BTreeMap;
use std::collections::{HashMap, HashSet};

#[cfg(any(test, proto_anthropic_messages))]
use serde_json::Value;

use crate::api::LanguageProtocol;
use crate::protocols::shared::flatten_tools;
#[cfg(any(test, proto_anthropic_messages))]
use crate::schema::events::{UsageCost, UsageCostSource};
use crate::schema::messages::{
    AssistantContentPart, AssistantMessage, EffortPart, Message, SystemMessage, SystemPart,
    ToolMessage, ToolResultPart, UserContentPart, UserMessage,
};
use crate::schema::options::{
    CacheHint, CacheMessagesPolicy, CachePolicy, CachePolicyObject, CacheTarget,
    ExplicitCacheCapability, ToolUpdateKind,
};
use crate::schema::request::Request;
use crate::schema::tools::{ToolChanges, ToolEntry, ToolResultContentPart, ToolResultValue};

const EMPTY_TOOL_OUTPUT: &str = "(no tool output)";
const MISSING_TOOL_RESULT: &str = "Tool result missing";

// =============================================================================
// Tool History Normalization (port of `packages/ai/src/tool-history.ts`)
// =============================================================================

struct PendingCall {
    id: String,
    name: String,
    namespace: Option<String>,
}

/// Ensure every local tool call has a matching tool result before the next user/assistant turn,
/// defer system updates until pending tool calls finish, and replace empty tool outputs with a
/// non-empty sentinel.
pub fn normalize_tool_history(messages: Vec<Message>) -> Vec<Message> {
    let mut normalized = Vec::with_capacity(messages.len());
    let mut pending: Vec<PendingCall> = Vec::new();
    let mut held: Vec<Message> = Vec::new();

    let release_held =
        |pending: &[PendingCall], held: &mut Vec<Message>, normalized: &mut Vec<Message>| {
            if !pending.is_empty() {
                return;
            }
            normalized.append(held);
        };

    let append_missing =
        |pending: &mut Vec<PendingCall>, held: &mut Vec<Message>, normalized: &mut Vec<Message>| {
            if !pending.is_empty() {
                let parts = pending
                    .drain(..)
                    .map(|call| ToolResultPart {
                        id: call.id,
                        name: call.name,
                        namespace: call.namespace,
                        result: ToolResultValue::error(MISSING_TOOL_RESULT),
                        running: None,
                        provider_executed: None,
                        cache: None,
                        native: None,
                    })
                    .collect();
                normalized.push(Message::Tool(ToolMessage { content: parts }));
            }
            normalized.append(held);
        };

    for message in messages {
        if matches!(message, Message::User(_) | Message::Assistant(_)) {
            append_missing(&mut pending, &mut held, &mut normalized);
        }

        match message {
            Message::Tool(tool_msg) => {
                let mut content = Vec::with_capacity(tool_msg.content.len());
                for part in tool_msg.content {
                    if part.provider_executed == Some(true) {
                        content.push(part);
                        continue;
                    }
                    let call = pending
                        .iter()
                        .position(|call| call.id == part.id)
                        .map(|idx| pending.remove(idx));
                    content.push(normalize_tool_result(part, call));
                }
                if !content.is_empty() {
                    normalized.push(Message::Tool(ToolMessage { content }));
                }
                release_held(&pending, &mut held, &mut normalized);
            }
            Message::System(_) if !pending.is_empty() => {
                held.push(message);
            }
            Message::Assistant(assistant) => {
                for part in &assistant.content {
                    if let AssistantContentPart::ToolCall(call) = part
                        && call.provider_executed != Some(true)
                    {
                        let entry = PendingCall {
                            id: call.id.clone(),
                            name: call.name.clone(),
                            namespace: call.namespace.clone(),
                        };
                        if let Some(pos) = pending.iter().position(|p| p.id == call.id) {
                            pending[pos] = entry;
                        } else {
                            pending.push(entry);
                        }
                    }
                }
                normalized.push(Message::Assistant(assistant));
            }
            other => {
                normalized.push(other);
            }
        }
    }

    append_missing(&mut pending, &mut held, &mut normalized);
    normalized
}

fn normalize_tool_result(mut part: ToolResultPart, call: Option<PendingCall>) -> ToolResultPart {
    if let Some(call) = call {
        part.name = call.name;
        part.namespace = call.namespace;
    }
    match &mut part.result {
        ToolResultValue::Text { value } if value.is_empty() => {
            *value = EMPTY_TOOL_OUTPUT.to_owned();
        }
        ToolResultValue::Error { value } if value.is_empty() => {
            *value = EMPTY_TOOL_OUTPUT.to_owned();
        }
        ToolResultValue::Content { value } => {
            value.retain(
                |item| !matches!(item, ToolResultContentPart::Text { text } if text.is_empty()),
            );
            if value.is_empty() {
                part.result = ToolResultValue::text(EMPTY_TOOL_OUTPUT);
            }
        }
        _ => {}
    }
    part
}

// =============================================================================
// Mid-Conversation Tool Updates (port of `packages/ai/src/tool-updates.ts`)
// =============================================================================

pub fn tools_update(message: &Message) -> Option<&ToolChanges> {
    match message {
        Message::System(sys) => sys.tools.as_ref(),
        _ => None,
    }
}

#[cfg(any(test, proto_anthropic_messages))]
pub fn adds_tools(request: &Request) -> bool {
    request
        .messages
        .iter()
        .any(|m| tools_update(m).is_some_and(|u| !u.add.is_empty()))
}

fn tool_entry_name(entry: &ToolEntry) -> &str {
    match entry {
        ToolEntry::Tool(def) => &def.name,
        ToolEntry::Namespace(ns) => &ns.name,
    }
}

/// Apply one tool update: removals first, then additions replace a same-named entry in place or append.
pub fn fold_tools(tools: &[ToolEntry], add: &[ToolEntry], remove: &[String]) -> Vec<ToolEntry> {
    let added: HashMap<&str, &ToolEntry> = add.iter().map(|t| (tool_entry_name(t), t)).collect();
    let mut kept: Vec<ToolEntry> = tools
        .iter()
        .filter(|t| !remove.iter().any(|r| r == tool_entry_name(t)))
        .map(|t| {
            added
                .get(tool_entry_name(t))
                .map(|replacement| (*replacement).clone())
                .unwrap_or_else(|| t.clone())
        })
        .collect();
    let mut names: HashSet<String> = kept.iter().map(|t| tool_entry_name(t).to_owned()).collect();
    for entry in add {
        let name = tool_entry_name(entry);
        if names.insert(name.to_owned())
            && let Some(latest) = added.get(name)
        {
            kept.push((*latest).clone());
        }
    }
    kept
}

/// Flattened names present in `before` that `after` no longer declares.
pub fn withdrawn_tools(before: &[ToolEntry], after: &[ToolEntry]) -> Vec<String> {
    let kept: HashSet<String> = flatten_tools(after).into_iter().map(|t| t.name).collect();
    flatten_tools(before)
        .into_iter()
        .map(|t| t.name)
        .filter(|name| !kept.contains(name))
        .collect()
}

/// Deduplicate sibling tool entries by `(type, name)` in `request.tools` and every
/// `Message::System` `tools.add`, recursively into namespaces.
///
/// Mirrors JS `new Map(tools.map(t => [`${t.type}:${t.name}`, t])).values()`: the last
/// definition wins while keeping the first-seen position, and a tool and namespace may share
/// a name. Avoids cloning or reallocating when no sibling duplicates exist.
pub(crate) fn dedupe_request_tools(request: &mut Request) {
    dedupe_tools(&mut request.tools);
    for msg in &mut request.messages {
        if let Message::System(sys) = msg
            && let Some(changes) = &mut sys.tools
        {
            dedupe_tools(&mut changes.add);
        }
    }
}

fn dedupe_tools(tools: &mut Vec<ToolEntry>) {
    if has_duplicate_sibling(tools) {
        let mut out: Vec<ToolEntry> = Vec::with_capacity(tools.len());
        let mut index: HashMap<(&'static str, String), usize> = HashMap::with_capacity(tools.len());
        for entry in tools.drain(..) {
            let key = (entry.kind_tag(), entry.name().to_owned());
            if let Some(&pos) = index.get(&key) {
                out[pos] = entry;
            } else {
                index.insert(key, out.len());
                out.push(entry);
            }
        }
        *tools = out;
    }
    for entry in tools {
        if let ToolEntry::Namespace(ns) = entry {
            dedupe_tools(&mut ns.tools);
        }
    }
}

fn has_duplicate_sibling(tools: &[ToolEntry]) -> bool {
    if tools.len() <= 1 {
        return false;
    }
    if tools.len() <= 16 {
        return tools.iter().enumerate().any(|(i, entry)| {
            let key = (entry.kind_tag(), entry.name());
            tools[..i]
                .iter()
                .any(|prev| (prev.kind_tag(), prev.name()) == key)
        });
    }
    let mut seen = HashSet::with_capacity(tools.len());
    tools
        .iter()
        .any(|entry| !seen.insert((entry.kind_tag(), entry.name())))
}

/// Fold tool-update markers up to the last one this route cannot emit in place into top-level
/// `request.tools`, keeping later markers trimmed to their effective changes.
pub fn plan_tool_updates(mut request: Request, protocol: Option<&dyn LanguageProtocol>) -> Request {
    let has_markers = request
        .messages
        .iter()
        .any(|m| matches!(m, Message::System(s) if s.tools.is_some()));
    if !has_markers {
        return request;
    }

    let protocol_kinds = protocol.map_or(&[][..], LanguageProtocol::tool_update_kinds);
    let caps = request.model.capabilities();
    let supported: Vec<ToolUpdateKind> = caps
        .tools
        .as_ref()
        .and_then(|t| t.updates.as_deref())
        .or(caps.tool_updates.as_deref())
        .unwrap_or(&[])
        .iter()
        .copied()
        .filter(|k| protocol_kinds.contains(k))
        .collect();

    let first_turn = request
        .messages
        .iter()
        .position(|m| !matches!(m, Message::System(_)));

    struct PlanStep {
        index: usize,
        native: bool,
        tools: Vec<ToolEntry>,
        changes: ToolChanges,
    }

    let mut cur_tools = request.tools.clone();
    let mut declared: HashSet<String> = cur_tools
        .iter()
        .map(|t| tool_entry_name(t).to_owned())
        .collect();
    let mut steps: Vec<PlanStep> = Vec::new();

    for (index, message) in request.messages.iter().enumerate() {
        let Some(change) = tools_update(message) else {
            continue;
        };
        let added_names: Vec<&str> = change.add.iter().map(tool_entry_name).collect();
        let removed: Vec<ToolEntry> = cur_tools
            .iter()
            .filter(|t| {
                let name = tool_entry_name(t);
                change.remove.iter().any(|r| r == name) && !added_names.contains(&name)
            })
            .cloned()
            .collect();
        let next_tools = fold_tools(&cur_tools, &change.add, &change.remove);
        let mut kinds = Vec::new();
        if !removed.is_empty() || !withdrawn_tools(&cur_tools, &next_tools).is_empty() {
            kinds.push(ToolUpdateKind::Remove);
        }
        for name in &added_names {
            if declared.contains(*name) {
                kinds.push(ToolUpdateKind::Replace);
            } else {
                kinds.push(ToolUpdateKind::Add);
            }
        }
        let native = first_turn.is_some_and(|ft| index > ft)
            && kinds.iter().all(|k| supported.contains(k))
            && change
                .add
                .iter()
                .chain(removed.iter())
                .all(|t| protocol.is_none_or(|p| p.tool_update_declarable(t)))
            && protocol.is_none_or(|p| p.tool_update_placeable(&request, index));
        for name in added_names {
            declared.insert(name.to_owned());
        }
        let step_changes = ToolChanges {
            add: change.add.clone(),
            remove: removed
                .iter()
                .map(|t| tool_entry_name(t).to_owned())
                .collect(),
        };
        cur_tools = next_tools.clone();
        steps.push(PlanStep {
            index,
            native,
            tools: next_tools,
            changes: step_changes,
        });
    }

    let cut = steps.iter().rposition(|s| !s.native);
    if let Some(cut_idx) = cut {
        request.tools = steps[cut_idx].tools.clone();
    }
    let slice_start = cut.map(|i| i + 1).unwrap_or(0);
    let kept: HashMap<usize, ToolChanges> = steps[slice_start..]
        .iter()
        .map(|s| (s.index, s.changes.clone()))
        .collect();

    let mut new_messages = Vec::with_capacity(request.messages.len());
    for (index, message) in request.messages.into_iter().enumerate() {
        match message {
            Message::System(mut sys) if sys.tools.is_some() => {
                if let Some(changes) = kept.get(&index)
                    && (!changes.add.is_empty() || !changes.remove.is_empty())
                {
                    sys.tools = Some(changes.clone());
                    new_messages.push(Message::System(sys));
                } else if !sys.content.is_empty() || sys.effort.is_some() {
                    sys.tools = None;
                    new_messages.push(Message::System(sys));
                }
            }
            other => new_messages.push(other),
        }
    }
    request.messages = new_messages;
    request
}

// =============================================================================
// Mid-Conversation Effort Updates (port of `packages/ai/src/effort-updates.ts`)
// =============================================================================

pub fn effort_update(message: &Message) -> Option<&EffortPart> {
    match message {
        Message::System(sys) if sys.content.is_empty() && sys.tools.is_none() => {
            sys.effort.as_ref()
        }
        _ => None,
    }
}

pub fn strip_effort_updates(mut request: Request) -> Request {
    request.messages.retain(|m| effort_update(m).is_none());
    request
}

pub fn apply_effort_updates(request: Request, protocol: Option<&dyn LanguageProtocol>) -> Request {
    if protocol.is_some_and(|p| p.supports_effort_updates(&request)) {
        request
    } else {
        strip_effort_updates(request)
    }
}

/// Reverted or forked history can leave the last effort marker disagreeing with the requested effort.
#[cfg(any(test, proto_anthropic_messages, proto_open_responses))]
pub fn resolve_effort_updates<'a>(
    request: &'a Request,
    current: Option<&str>,
) -> (Cow<'a, [Message]>, Option<String>) {
    let updates: Vec<&EffortPart> = request.messages.iter().filter_map(effort_update).collect();
    if updates.is_empty() {
        return (Cow::Borrowed(&request.messages), current.map(str::to_owned));
    }
    let last_effort = updates
        .last()
        .and_then(|u| u.effort.as_ref())
        .map(|e| e.as_str());
    if last_effort != current {
        let stripped = request
            .messages
            .iter()
            .filter(|m| effort_update(m).is_none())
            .cloned()
            .collect();
        return (Cow::Owned(stripped), current.map(str::to_owned));
    }
    let initial = updates
        .first()
        .and_then(|u| u.previous.as_ref())
        .map(|e| e.as_str().to_owned());
    (Cow::Borrowed(&request.messages), initial)
}

// =============================================================================
// Automatic Prompt Cache Policy (port of `packages/ai/src/cache-policy.ts`)
// =============================================================================

fn is_marker(message: &Message) -> bool {
    effort_update(message).is_some() || tools_update(message).is_some()
}

fn count_tool_hints(tools: &[ToolEntry]) -> usize {
    tools
        .iter()
        .map(|entry| match entry {
            ToolEntry::Tool(def) => usize::from(def.cache.is_some()),
            ToolEntry::Namespace(ns) => count_tool_hints(&ns.tools),
        })
        .sum()
}

fn count_hints(request: &Request) -> usize {
    let tool_count = count_tool_hints(&request.tools);
    let system_count = request.system.iter().filter(|p| p.cache.is_some()).count();
    let msg_count: usize = request
        .messages
        .iter()
        .map(|msg| match msg {
            Message::System(s) => s.content.iter().filter(|p| p.cache.is_some()).count(),
            Message::User(u) => u
                .content
                .iter()
                .filter(|p| match p {
                    UserContentPart::Text(t) => t.cache.is_some(),
                    UserContentPart::Media(m) => m.cache.is_some(),
                })
                .count(),
            Message::Assistant(a) => a
                .content
                .iter()
                .filter(|p| match p {
                    AssistantContentPart::Text(t) => t.cache.is_some(),
                    AssistantContentPart::Reasoning(r) => r.cache.is_some(),
                    AssistantContentPart::Media(m) => m.cache.is_some(),
                    AssistantContentPart::ToolCall(c) => c.cache.is_some(),
                    AssistantContentPart::ToolResult(r) => r.cache.is_some(),
                    AssistantContentPart::Compaction(_) | AssistantContentPart::Effort(_) => false,
                })
                .count(),
            Message::Tool(t) => t.content.iter().filter(|p| p.cache.is_some()).count(),
        })
        .sum();
    tool_count + system_count + msg_count
}

fn mark_last_tool(tools: &mut [ToolEntry], hint: &CacheHint, budget: &mut usize) {
    let Some(last) = tools.last_mut() else {
        return;
    };
    match last {
        ToolEntry::Namespace(ns) => mark_last_tool(&mut ns.tools, hint, budget),
        ToolEntry::Tool(def) => {
            if def.cache.is_some() || *budget == 0 {
                return;
            }
            *budget -= 1;
            def.cache = Some(hint.clone());
        }
    }
}

fn mark_system_boundaries(system: &mut [SystemPart], hint: &CacheHint, budget: &mut usize) {
    let len = system.len();
    if len == 0 {
        return;
    }
    for (idx, part) in system.iter_mut().enumerate() {
        if (idx != 0 && idx != len - 1) || part.cache.is_some() || *budget == 0 {
            continue;
        }
        *budget -= 1;
        part.cache = Some(hint.clone());
    }
}

fn mark_message(message: &mut Message, hint: &CacheHint, budget: &mut usize) {
    if *budget == 0 {
        return;
    }
    match message {
        Message::System(SystemMessage { content, .. }) => {
            if let Some(last) = content.last_mut()
                && last.cache.is_none()
            {
                *budget -= 1;
                last.cache = Some(hint.clone());
            }
        }
        Message::User(UserMessage { content, .. }) => {
            let idx = content
                .iter()
                .rposition(|p| matches!(p, UserContentPart::Text(_)))
                .or_else(|| (!content.is_empty()).then_some(content.len() - 1));
            if let Some(idx) = idx {
                match &mut content[idx] {
                    UserContentPart::Text(t) if t.cache.is_none() => {
                        *budget -= 1;
                        t.cache = Some(hint.clone());
                    }
                    UserContentPart::Media(m) if m.cache.is_none() => {
                        *budget -= 1;
                        m.cache = Some(hint.clone());
                    }
                    _ => {}
                }
            }
        }
        Message::Assistant(AssistantMessage { content, .. }) => {
            let is_cacheable = |p: &AssistantContentPart| {
                !matches!(
                    p,
                    AssistantContentPart::Compaction(_) | AssistantContentPart::Effort(_)
                )
            };
            let idx = content
                .iter()
                .rposition(|p| matches!(p, AssistantContentPart::Text(_)))
                .or_else(|| content.iter().rposition(is_cacheable));
            if let Some(idx) = idx {
                match &mut content[idx] {
                    AssistantContentPart::Text(t) if t.cache.is_none() => {
                        *budget -= 1;
                        t.cache = Some(hint.clone());
                    }
                    AssistantContentPart::Reasoning(r) if r.cache.is_none() => {
                        *budget -= 1;
                        r.cache = Some(hint.clone());
                    }
                    AssistantContentPart::Media(m) if m.cache.is_none() => {
                        *budget -= 1;
                        m.cache = Some(hint.clone());
                    }
                    AssistantContentPart::ToolCall(c) if c.cache.is_none() => {
                        *budget -= 1;
                        c.cache = Some(hint.clone());
                    }
                    AssistantContentPart::ToolResult(r) if r.cache.is_none() => {
                        *budget -= 1;
                        r.cache = Some(hint.clone());
                    }
                    _ => {}
                }
            }
        }
        Message::Tool(ToolMessage { content }) => {
            if let Some(last) = content.last_mut()
                && last.cache.is_none()
            {
                *budget -= 1;
                last.cache = Some(hint.clone());
            }
        }
    }
}

/// Inject automatic `CacheHint`s onto tools, system boundaries, and message tail when the model
/// accepts explicit inline cache markers and the request's cache policy allows them.
pub fn apply_cache_policy(mut request: Request) -> Request {
    let Some(explicit) = request.model.capabilities().explicit_cache() else {
        return request;
    };

    let (mut place_tools, mut place_system, mut place_messages, ttl) = match &request.cache {
        Some(CachePolicy::None) => return request,
        None | Some(CachePolicy::Auto) => (true, true, Some(CacheMessagesPolicy::Tail(1)), None),

        Some(CachePolicy::Custom(CachePolicyObject {
            tools,
            system,
            messages,
            ttl,
        })) => (
            tools.unwrap_or(true),
            system.unwrap_or(true),
            match messages {
                Some(CacheMessagesPolicy::Disabled) => None,
                Some(other) => Some(other.clone()),
                None => Some(CacheMessagesPolicy::Tail(1)),
            },
            *ttl,
        ),
    };

    let cap = match &explicit {
        ExplicitCacheCapability::All => 4,
        ExplicitCacheCapability::Configured {
            max_breakpoints,
            targets,
        } => {
            if let Some(targets) = targets {
                if !targets.contains(&CacheTarget::Tools) {
                    place_tools = false;
                }
                if !targets.contains(&CacheTarget::System) {
                    place_system = false;
                }
                if !targets.contains(&CacheTarget::Messages) {
                    place_messages = None;
                }
            }
            max_breakpoints.unwrap_or(4)
        }
    };

    if !place_tools && !place_system && place_messages.is_none() {
        return request;
    }

    let hint = match ttl {
        Some(ttl) => CacheHint::ephemeral().ttl(ttl),
        None => CacheHint::ephemeral(),
    };
    let mut budget = cap.saturating_sub(count_hints(&request));
    if budget == 0 {
        return request;
    }

    if place_tools {
        mark_last_tool(&mut request.tools, &hint, &mut budget);
    }
    if place_system {
        mark_system_boundaries(&mut request.system, &hint, &mut budget);
    }
    if let Some(strategy) = place_messages {
        match strategy {
            CacheMessagesPolicy::Disabled => {}
            CacheMessagesPolicy::LatestUserMessage => {
                if let Some(idx) = request
                    .messages
                    .iter()
                    .rposition(|m| matches!(m, Message::User(_)))
                {
                    mark_message(&mut request.messages[idx], &hint, &mut budget);
                }
            }
            CacheMessagesPolicy::LatestAssistant => {
                if let Some(idx) = request
                    .messages
                    .iter()
                    .rposition(|m| matches!(m, Message::Assistant(_)))
                {
                    mark_message(&mut request.messages[idx], &hint, &mut budget);
                }
            }
            CacheMessagesPolicy::Tail(n) => {
                let mut start = request.messages.len();
                let mut remaining = n;
                while remaining > 0 && start > 0 {
                    start -= 1;
                    if !is_marker(&request.messages[start]) {
                        remaining -= 1;
                    }
                }
                for idx in start..request.messages.len() {
                    if !is_marker(&request.messages[idx]) {
                        mark_message(&mut request.messages[idx], &hint, &mut budget);
                    }
                }
            }
        }
    }

    request
}

// =============================================================================
// Shared Protocol Helpers (Thinking Budget, System Wrap, Billing, Canonical JSON)
// =============================================================================

/// Cap an explicit thinking budget at half the output limit while respecting `minimum`.
#[cfg(any(test, proto_anthropic_messages, feature = "amazon-bedrock"))]
pub fn fit_thinking_budget(budget: u64, max_tokens: Option<u64>, minimum: u64) -> u64 {
    match max_tokens {
        None => budget,
        Some(max) if budget <= max / 2 => budget,
        Some(max) => minimum.max(max / 2),
    }
}

/// XML-escape and wrap a chronological system update for models without native mid-conversation
/// system messages.
#[cfg(any(test, any_language_protocol))]
pub fn wrap_system_update(parts: &[SystemPart]) -> String {
    let joined = parts
        .iter()
        .map(|p| p.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let escaped = joined
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    format!("<system-update>\n{escaped}\n</system-update>")
}

/// Extract provider-reported USD billing from `usage.cost` or `copilot_usage.total_nano_aiu`.
#[cfg(any(test, proto_anthropic_messages))]
pub fn reported_billing(usage: &Value, frame: Option<&Value>) -> Option<UsageCost> {
    if let Some(cost) = usage
        .as_object()
        .and_then(|o| o.get("cost"))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
    {
        return Some(UsageCost {
            usd: cost,
            source: UsageCostSource::Provider,
        });
    }
    let sources = [Some(usage), frame];
    for source in sources.into_iter().flatten() {
        if let Some(nano_aiu) = source
            .as_object()
            .and_then(|o| o.get("copilot_usage"))
            .and_then(Value::as_object)
            .and_then(|c| c.get("total_nano_aiu"))
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            return Some(UsageCost {
                usd: nano_aiu / 100_000_000_000.0,
                source: UsageCostSource::Provider,
            });
        }
    }
    None
}

/// Deterministic canonical JSON serialization with sorted object keys so equal values hash identically.
#[cfg(any(test, proto_anthropic_messages))]
pub fn canonical_json(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<&str, &Value> = map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            let mut out = String::from("{");
            for (i, (k, v)) in sorted.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).unwrap_or_default());
                out.push(':');
                out.push_str(&canonical_json(v));
            }
            out.push('}');
            out
        }
        Value::Array(arr) => {
            let mut out = String::from("[");
            for (i, v) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&canonical_json(v));
            }
            out.push(']');
            out
        }
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

#[cfg(test)]
mod parity_tests {
    use super::*;
    use crate::api::Api;
    use crate::provider::{ModelDefinition, Provider};
    use crate::schema::events::EventStream;
    use crate::schema::options::{
        CacheCapabilities, CacheTierConfig, Capabilities, ReasoningEffort,
    };
    use crate::schema::tools::ToolDefinition;

    fn model_with_caps(caps: Capabilities) -> crate::provider::Model {
        let api = Api::custom_language("stub", |_| {
            Ok(EventStream::new(futures_util::stream::empty()))
        });
        Provider::builder("stub")
            .api(api)
            .build()
            .unwrap()
            .try_model_with("m", ModelDefinition::default().capabilities(caps))
            .unwrap()
    }

    fn tool(name: &str, desc: &str) -> ToolEntry {
        ToolDefinition::new(name, desc, serde_json::json!({"type": "object"})).into()
    }

    #[test]
    fn fold_tools_dedupes_add_last_wins_first_seen_position() {
        let folded = fold_tools(
            &[],
            &[tool("a", "v1"), tool("b", "v1"), tool("a", "v2")],
            &[],
        );
        let pairs: Vec<(&str, &str)> = folded
            .iter()
            .map(|e| match e {
                ToolEntry::Tool(d) => (d.name.as_str(), d.description.as_str()),
                ToolEntry::Namespace(_) => unreachable!(),
            })
            .collect();
        assert_eq!(pairs, vec![("a", "v2"), ("b", "v1")]);
    }

    #[test]
    fn plan_tool_updates_keeps_empty_content_system_message_with_effort() {
        let req = Request::messages(
            model_with_caps(Capabilities::default()),
            vec![
                Message::System(SystemMessage {
                    content: Vec::new(),
                    effort: Some(EffortPart::new(Some(ReasoningEffort::High), None)),
                    tools: Some(ToolChanges::new().add([tool("a", "v1")])),
                }),
                Message::user("hi"),
            ],
        );
        let planned = plan_tool_updates(req, None);
        assert_eq!(planned.tools.len(), 1);
        assert_eq!(planned.messages.len(), 2);
        match &planned.messages[0] {
            Message::System(sys) => {
                assert!(sys.tools.is_none());
                assert!(sys.effort.is_some());
            }
            other => panic!("expected SystemMessage, got {other:?}"),
        }
    }

    #[test]
    fn apply_cache_policy_honors_cache_false_and_cache_explicit() {
        // cache: false overrides API-default explicit_cache: Some(All).
        let disabled = model_with_caps(Capabilities {
            explicit_cache: Some(ExplicitCacheCapability::All),
            cache: Some(CacheCapabilities::Enabled(false)),
            ..Capabilities::default()
        });
        let req = Request::prompt(disabled, "hello").system("sys");
        let applied = apply_cache_policy(req.clone());
        assert!(applied.system[0].cache.is_none());
        assert!(!crate::protocols::shared::places_markers(&req));

        // cache.explicit supplies targets and maxBreakpoints when explicit_cache is None.
        let detailed = model_with_caps(Capabilities {
            explicit_cache: None,
            cache: Some(CacheCapabilities::Detailed {
                implicit: None,
                explicit: Some(CacheTierConfig::Detailed {
                    ttl: None,
                    max_breakpoints: Some(1),
                    targets: Some(vec![CacheTarget::System]),
                    min_tokens: None,
                }),
                affinity: None,
            }),
            ..Capabilities::default()
        });
        let req = Request::prompt(detailed, "hello")
            .system("sys")
            .tool(ToolDefinition::new(
                "ping",
                "ping",
                serde_json::json!({"type": "object"}),
            ));
        assert!(crate::protocols::shared::places_markers(&req));
        let applied = apply_cache_policy(req);
        assert!(applied.system[0].cache.is_some());
        match &applied.tools[0] {
            ToolEntry::Tool(d) => assert!(d.cache.is_none()),
            ToolEntry::Namespace(_) => unreachable!(),
        }
    }
}
