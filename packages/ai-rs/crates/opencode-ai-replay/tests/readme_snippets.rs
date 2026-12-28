//! Ensures every `<!-- example: <name>#<region> -->` and `<!-- quickstart: <region> -->`
//! block in `packages/ai-rs/README.md` stays byte-for-byte in sync with compiled Rust code
//! in `crates/opencode-ai/examples/<name>.rs` and the quick-start modules below, mirroring
//! `packages/ai/test/examples.test.ts`'s README snippet sync check.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

fn ai_rs_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("packages/ai-rs root exists")
}

fn extract_regions(source: &str, file_label: &str) -> BTreeMap<String, String> {
    let lines: Vec<&str> = source.lines().collect();
    let mut parts_by_id: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim();
        if let Some(id) = trimmed.strip_prefix("// #region ") {
            let id = id.trim();
            assert!(!id.is_empty(), "empty #region id in {file_label}:{}", i + 1);
            let Some(end_rel) = lines[i + 1..]
                .iter()
                .position(|line| line.trim() == "// #endregion")
            else {
                panic!("unclosed #region {id} in {file_label}:{}", i + 1);
            };
            let end = i + 1 + end_rel;
            let body = &lines[i + 1..end];
            let indent = body
                .iter()
                .filter(|line| !line.trim().is_empty())
                .map(|line| line.bytes().take_while(|&b| b == b' ').count())
                .min()
                .unwrap_or(0);
            let dedented: String = body
                .iter()
                .map(|line| {
                    if line.len() >= indent {
                        &line[indent..]
                    } else {
                        line.trim_start()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            parts_by_id.entry(id.to_owned()).or_default().push(dedented);
            i = end + 1;
            continue;
        }
        i += 1;
    }
    parts_by_id
        .into_iter()
        .map(|(id, parts)| (id, parts.join("\n\n")))
        .collect()
}

fn collect_all_regions(examples_dir: &Path) -> BTreeMap<String, String> {
    let mut all = BTreeMap::new();
    let mut entries: Vec<PathBuf> = fs::read_dir(examples_dir)
        .expect("examples directory exists")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("rs"))
        .collect();
    entries.sort();

    for path in entries {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .expect("utf-8 example file stem");
        let source = fs::read_to_string(&path).expect("readable example file");
        for (id, code) in extract_regions(&source, stem) {
            all.insert(format!("{stem}#{id}"), code);
        }
    }
    all
}

#[test]
fn readme_example_snippets_match_regions() {
    let root = ai_rs_root();
    let readme_path = root.join("README.md");
    let readme = fs::read_to_string(&readme_path).expect("packages/ai-rs/README.md exists");
    let examples_dir = root.join("crates/opencode-ai/examples");
    let snippets = collect_all_regions(&examples_dir);
    let quickstart_snippets =
        extract_regions(include_str!("readme_snippets.rs"), "readme_snippets");

    let lines: Vec<&str> = readme.lines().collect();
    let mut checked = 0usize;
    let mut quickstart_checked = 0usize;
    let mut idx = 0;

    while idx < lines.len() {
        let line = lines[idx].trim();
        let marker = if let Some(rest) = line.strip_prefix("<!-- example: ")
            && let Some(key) = rest.strip_suffix(" -->")
        {
            Some((false, key))
        } else if let Some(rest) = line.strip_prefix("<!-- quickstart: ")
            && let Some(key) = rest.strip_suffix(" -->")
        {
            Some((true, key))
        } else {
            None
        };

        if let Some((is_quickstart, key)) = marker {
            let expected = if is_quickstart {
                quickstart_snippets.get(key).unwrap_or_else(|| {
                    panic!(
                        "README.md:{} references missing quickstart region `{key}`",
                        idx + 1
                    )
                })
            } else {
                snippets.get(key).unwrap_or_else(|| {
                    panic!(
                        "README.md:{} references missing example region `{key}`",
                        idx + 1
                    )
                })
            };
            let mut fence_start = idx + 1;
            while fence_start < lines.len() && lines[fence_start].trim().is_empty() {
                fence_start += 1;
            }
            assert!(
                fence_start < lines.len() && lines[fence_start].trim() == "```rust",
                "README.md:{} marker `{key}` must be followed by a ```rust fenced block",
                idx + 1
            );
            let Some(fence_end_rel) = lines[fence_start + 1..]
                .iter()
                .position(|l| l.trim() == "```")
            else {
                panic!(
                    "README.md:{} unclosed ```rust block for `{key}`",
                    fence_start + 1
                );
            };
            let fence_end = fence_start + 1 + fence_end_rel;
            let actual = lines[fence_start + 1..fence_end].join("\n");
            assert_eq!(
                actual, *expected,
                "README.md snippet for `{key}` is out of sync"
            );
            if is_quickstart {
                quickstart_checked += 1;
            } else {
                checked += 1;
            }
            idx = fence_end + 1;
            continue;
        }
        idx += 1;
    }

    assert!(
        checked >= 20,
        "expected README.md to verify at least 20 synced example blocks, found {checked}"
    );
    assert_eq!(
        quickstart_checked,
        quickstart_snippets.len(),
        "expected README.md to verify all quickstart blocks"
    );
}

#[allow(dead_code)]
mod quickstart_text {
    // #region text
    use opencode_ai::providers::openai::OpenAi;
    use opencode_ai::{Client, Result, TextRequest};

    #[tokio::main]
    async fn main() -> Result<()> {
        let client = Client::default_http();
        let provider = OpenAi::from_env();
        let model = provider.model("gpt-4.1-mini");

        let answer = client
            .text(TextRequest::prompt(
                model,
                "Name the largest planet in one word.",
            ))
            .await?;
        println!("{answer}");
        Ok(())
    }
    // #endregion
}

#[allow(dead_code)]
mod quickstart_generate {
    // #region generate
    use opencode_ai::providers::openai::OpenAi;
    use opencode_ai::{Client, Result, TextRequest};

    #[tokio::main]
    async fn main() -> Result<()> {
        let client = Client::default_http();
        let provider = OpenAi::from_env();

        let response = client
            .generate(
                TextRequest::prompt(
                    provider.model("gpt-4.1-mini"),
                    "Say hello in one short sentence.",
                )
                .system("You are concise.")
                .max_tokens(40)
                .temperature(0.0),
            )
            .await?;

        let text = response.message.text(); // also response.message.reasoning() and response.message.tool_calls()
        let tokens = response.usage.as_ref().and_then(|u| u.total_tokens);
        let reason = response.finish.reason; // Stop, Length, ToolCalls, ContentFilter, Error or Unknown
        println!("{text} ({tokens:?} tokens, {reason:?})");
        Ok(())
    }
    // #endregion
}

#[allow(dead_code)]
mod quickstart_stream {
    // #region stream
    use opencode_ai::providers::openai::OpenAi;
    use opencode_ai::{Client, Result, StreamEvent, TextRequest};

    #[tokio::main]
    async fn main() -> Result<()> {
        let client = Client::default_http();
        let provider = OpenAi::from_env();

        // A TextRequest is plain, provider-neutral data you can keep, clone, edit and send again.
        let request = TextRequest::prompt(provider.model("gpt-4.1-mini"), "Count from 1 to 5.")
            .temperature(0.0);

        let mut text = String::new();
        let mut stream = client.stream(request).await?;
        while let Some(event) = stream.next().await {
            match event? {
                StreamEvent::TextDelta(d) => text.push_str(&d.text),
                StreamEvent::Finish(f) => {
                    let _ = (
                        f.finish.reason,
                        f.usage.as_ref().and_then(|u| u.total_tokens),
                    );
                }
                _ => {}
            }
        }
        println!("{text}");
        Ok(())
    }
    // #endregion
}

#[allow(dead_code)]
mod quickstart_collect {
    // #region collect
    use opencode_ai::providers::openai::OpenAi;
    use opencode_ai::{Client, Result, TextRequest};

    #[tokio::main]
    async fn main() -> Result<()> {
        let client = Client::default_http();
        let request = TextRequest::prompt(
            OpenAi::from_env().model("gpt-4.1-mini"),
            "Count from 1 to 5.",
        )
        .temperature(0.0);

        // `collect_response` folds the events of `stream` into one `TextResponse` instead.
        let result = client.stream(request).await?.collect_response().await?;
        println!("{}", result.message.text());
        Ok(())
    }
    // #endregion
}

#[allow(dead_code)]
mod quickstart_conversation {
    // #region conversation
    use opencode_ai::providers::openai::OpenAi;
    use opencode_ai::{Client, Message, Result, TextRequest};

    #[tokio::main]
    async fn main() -> Result<()> {
        let client = Client::default_http();
        let model = OpenAi::from_env().model("gpt-4.1-mini");

        let first = TextRequest::messages(
            model,
            [Message::user("My favorite color is teal. Remember it.")],
        )
        .system("Answer in one word.")
        .temperature(0.0);
        let reply = client.generate(first.clone()).await?;

        // A request is plain data: clone it to append the reply and the next turn.
        let mut second = first;
        second.messages.push(Message::assistant(reply.message));
        second
            .messages
            .push(Message::user("What is my favorite color?"));
        let answer = client.generate(second).await?.message.text();
        println!("{answer}");
        Ok(())
    }
    // #endregion
}

#[allow(dead_code)]
mod quickstart_messages {
    // #region messages
    use opencode_ai::providers::openai::OpenAi;
    use opencode_ai::schema::options::CacheMessagesPolicy;
    use opencode_ai::{
        AssistantContentPart, CacheHint, CachePolicy, CachePolicyObject, CompactionPart, Message,
        ReasoningEffort, ReasoningPart, SystemPart, TextPart, TextRequest, ToolCallPart,
        ToolDefinition, ToolResultPart, ToolResultValue, UserContentPart,
    };
    use serde_json::json;

    fn main() {
        let call = ToolCallPart::new("call_1", "weather", json!({ "city": "Paris" }));
        let messages =
            vec![
                Message::user_parts([UserContentPart::Text(TextPart::new(
                    "What's the weather in Paris?",
                ))]),
                Message::assistant_parts([
                    AssistantContentPart::Reasoning(ReasoningPart::new(
                        "I should call the weather tool.",
                    )),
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
                Message::assistant_parts([AssistantContentPart::Compaction(
                    CompactionPart::summary("anthropic", None, Some("Summary so far...".into())),
                )]),
            ];

        let request = TextRequest::messages(OpenAi::from_env().model("gpt-5.4-mini"), messages)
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
        println!(
            "{} ({} messages)",
            request.model.id(),
            request.messages.len()
        );
    }
    // #endregion
}
