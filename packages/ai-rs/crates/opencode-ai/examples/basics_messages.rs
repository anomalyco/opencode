//! Canonical message data model — mirrors `packages/ai/examples/basics/messages.ts`.

use opencode_ai::providers::openai;
use opencode_ai::schema::options::CacheMessagesPolicy;
use opencode_ai::{
    AssistantContentPart, CacheHint, CachePolicy, CachePolicyObject, CompactionPart, Message,
    ReasoningEffort, ReasoningPart, Result, SystemPart, TextPart, TextRequest, ToolCallPart,
    ToolDefinition, ToolResultPart, ToolResultValue, UserContentPart,
};
use serde_json::json;

fn build_request() -> TextRequest {
    // #region messages
    let call = ToolCallPart::new("call_1", "weather", json!({ "city": "Paris" }));
    let messages = vec![
        Message::user_parts([UserContentPart::Text(TextPart::new(
            "What's the weather in Paris?",
        ))]),
        Message::assistant_parts([
            AssistantContentPart::Reasoning(ReasoningPart::new("I should call the weather tool.")),
            AssistantContentPart::ToolCall(call.clone()),
        ]),
        Message::tool(ToolResultPart::new(
            &call.id,
            &call.name,
            ToolResultValue::json(json!({ "celsius": 18 })),
        )),
        // An operator instruction at this point in the conversation, distinct from `system`.
        Message::system("Answer in French from now on."),
        Message::effort(Some(ReasoningEffort::Low), None),
        Message::assistant_parts([AssistantContentPart::Compaction(CompactionPart::summary(
            "anthropic",
            None,
            Some("Summary so far...".into()),
        ))]),
    ];

    let request = TextRequest::messages(openai::OpenAi::from_env().model("gpt-5.4-mini"), messages)
        .system_parts([SystemPart::new("You are concise.").cache(CacheHint::ephemeral())])
        .tool(ToolDefinition::new(
            "weather",
            "Get the weather.",
            json!({ "type": "object" }),
        ))
        .cache(CachePolicy::Custom(CachePolicyObject {
            tools: Some(false),
            messages: Some(CacheMessagesPolicy::Tail(2)),
            ttl: Some(std::time::Duration::from_secs(3600)),
            ..Default::default()
        }));
    // #endregion
    request
}

fn main() -> Result<()> {
    let request = build_request();
    println!(
        "model={} messages={}",
        request.model.id(),
        request.messages.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::build_request;

    #[test]
    fn builds_canonical_messages_request() {
        let request = build_request();
        assert_eq!(request.model.id(), "gpt-5.4-mini");
        assert_eq!(request.messages.len(), 6);
        assert_eq!(request.system.len(), 1);
        assert_eq!(request.tools.len(), 1);
    }
}
