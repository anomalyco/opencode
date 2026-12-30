use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};

use bytes::Bytes;
use divan::counter::BytesCount;
use opencode_ai::provider::ModelDefinition;
use opencode_ai::providers::anthropic::{AnthropicOptions, AnthropicThinking};
use opencode_ai::providers::{amazon_bedrock, anthropic, google, openai_compatible, opencode};
use opencode_ai::schema::events::{
    EventStream, FinishEvent, ReasoningDeltaEvent, ReasoningEndEvent, ReasoningStartEvent,
    StreamEvent, TextDeltaEvent, TextEndEvent, TextStartEvent,
};
use opencode_ai::schema::finish::{FinishDetails, FinishReason};
use opencode_ai::schema::messages::{
    AssistantContentPart, AssistantMessage, Message, TextPart, ToolCallPart, ToolResultPart,
};
use opencode_ai::schema::options::CachePolicy;
use opencode_ai::schema::tools::{ToolChoice, ToolDefinition, ToolResultValue};
use opencode_ai::transport::{
    BodyStream, BoxFuture, HttpRequest, HttpResponse, Transport, TransportError,
};
use opencode_ai::{Client, TextRequest};
use opencode_ai_replay::{Cassette, CassetteTransport, Interaction, RedactOptions, load_cassette};
use serde_json::{Map, json};

#[global_allocator]
static ALLOC: divan::AllocProfiler = divan::AllocProfiler::system();

fn main() {
    divan::main();
}

static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio bench runtime")
});

fn first_http_response_bytes(cassette_name: &str) -> Bytes {
    let loaded = load_cassette(cassette_name).expect("cassette exists");
    let body = loaded
        .cassette
        .interactions
        .into_iter()
        .find_map(|ix| match ix {
            Interaction::Http(h) => Some(h.response.body),
            Interaction::Websocket(_) => None,
        })
        .expect("cassette has http interaction");
    Bytes::from(body.into_bytes())
}

static OPENAI_CHAT_SSE: LazyLock<Bytes> =
    LazyLock::new(|| first_http_response_bytes("groq-chat/streams-qwen-parsed-reasoning"));
static OPENAI_RESPONSES_SSE: LazyLock<Bytes> = LazyLock::new(|| {
    first_http_response_bytes("openai-responses/openai-responses-gpt-5-5-tool-loop")
});
static ANTHROPIC_SSE: LazyLock<Bytes> = LazyLock::new(|| {
    first_http_response_bytes("alibaba-messages/qwen-3-7-plus-streams-thinking-enabled")
});
static GEMINI_INTERACTIONS_SSE: LazyLock<Bytes> = LazyLock::new(|| {
    first_http_response_bytes(
        "google-interactions/streams-reasoning-and-retains-thought-signatures",
    )
});
static BEDROCK_EVENTSTREAM: LazyLock<Bytes> = LazyLock::new(|| {
    let loaded = load_cassette(
        "bedrock-converse-thinking-binding/keeps-a-session-working-after-the-system-prompt-changes",
    )
    .expect("bedrock cassette");
    let first_req = loaded
        .cassette
        .interactions
        .iter()
        .find_map(|ix| match ix {
            Interaction::Http(h) => Some(h.request.clone()),
            Interaction::Websocket(_) => None,
        })
        .expect("bedrock http interaction");
    let transport = CassetteTransport::from_cassette(
        "bedrock-bench",
        loaded.cassette,
        RedactOptions::default(),
        None,
        None,
    );
    let mut req = HttpRequest::new(first_req.method, first_req.url);
    req.headers = first_req.headers;
    req.body = Some(Bytes::from(first_req.body.into_bytes()));
    RUNTIME.block_on(async {
        transport
            .send(req)
            .await
            .expect("replay bedrock bytes")
            .bytes()
            .await
            .expect("read bedrock bytes")
    })
});

static TOGETHER_CASSETTE: LazyLock<Cassette> = LazyLock::new(|| {
    load_cassette("openai-compatible-chat/togetherai-streams-text")
        .expect("togetherai cassette")
        .cassette
});
static OPENCODE_MESSAGES_CASSETTE: LazyLock<Cassette> = LazyLock::new(|| {
    load_cassette("opencode/answers-over-messages")
        .expect("opencode messages cassette")
        .cassette
});

struct StaticChunkTransport {
    raw: Bytes,
    chunk_size: usize,
    content_type: &'static str,
}

impl StaticChunkTransport {
    fn sse(raw: Bytes, chunk_size: usize) -> Arc<Self> {
        Arc::new(Self {
            raw,
            chunk_size,
            content_type: "text/event-stream; charset=utf-8",
        })
    }

    fn eventstream(raw: Bytes, chunk_size: usize) -> Arc<Self> {
        Arc::new(Self {
            raw,
            chunk_size,
            content_type: "application/vnd.amazon.eventstream",
        })
    }
}

impl Transport for StaticChunkTransport {
    fn send(
        &self,
        _request: HttpRequest,
    ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
        let raw = self.raw.clone();
        let chunk_size = self.chunk_size.max(1);
        let content_type = self.content_type;
        Box::pin(async move {
            let chunks: Vec<std::result::Result<Bytes, TransportError>> = (0..raw.len())
                .step_by(chunk_size)
                .map(|start| Ok(raw.slice(start..(start + chunk_size).min(raw.len()))))
                .collect();
            let body: BodyStream = Box::pin(futures_util::stream::iter(chunks));
            Ok(HttpResponse {
                status: 200,
                headers: BTreeMap::from([("content-type".to_owned(), content_type.to_owned())]),
                body,
            })
        })
    }
}

fn sample_tools(count: usize) -> Vec<ToolDefinition> {
    (0..count)
        .map(|i| {
            let schema: Map<String, serde_json::Value> = serde_json::from_value(json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to inspect" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 1000 }
                },
                "required": ["path"]
            }))
            .expect("valid schema");
            ToolDefinition::new(
                format!("tool_{i}"),
                format!("Perform operation {i} on the target workspace."),
                schema,
            )
        })
        .collect()
}

fn sample_conversation() -> Vec<Message> {
    let mut messages = Vec::with_capacity(24);
    for turn in 0..8 {
        messages.push(Message::user(format!(
            "Turn {turn}: inspect src/module_{turn}.rs and summarize any performance bottlenecks."
        )));
        messages.push(Message::assistant(AssistantMessage::new(vec![
            AssistantContentPart::Text(TextPart::new(format!("Checking module_{turn}.rs now."))),
            AssistantContentPart::ToolCall(ToolCallPart::new(
                format!("call_{turn}"),
                format!("tool_{}", turn % 4),
                json!({ "path": format!("src/module_{turn}.rs"), "limit": 200 }),
            )),
        ])));
        messages.push(Message::tool(ToolResultPart::new(
            format!("call_{turn}"),
            format!("tool_{}", turn % 4),
            ToolResultValue::text(format!(
                "pub fn process_{turn}(input: &[u8]) -> usize {{ input.len() }}"
            )),
        )));
    }
    messages.push(Message::user(
        "Now combine all findings into a short summary.",
    ));
    messages
}

// =============================================================================
// 1. Protocol Stream Decoding + Folding (real cassette bodies via public Client)
// =============================================================================

#[divan::bench_group(name = "protocol_decode")]
mod protocol_decode {
    use super::*;

    #[divan::bench]
    fn openai_chat_single_chunk(bencher: divan::Bencher) {
        let raw = &*OPENAI_CHAT_SSE;
        let model =
            openai_compatible::OpenAiCompatible::with_id("groq", "https://api.groq.com/openai/v1")
                .api_key("bench")
                .model("qwen/qwen3.6-27b");
        let req = TextRequest::prompt(model, "bench");
        let client = Client::builder()
            .transport(StaticChunkTransport::sse(raw.clone(), raw.len()))
            .build()
            .expect("client");

        bencher
            .counter(BytesCount::of_slice(raw.as_ref()))
            .bench(|| {
                RUNTIME.block_on(async {
                    divan::black_box(client.generate(req.clone()).await.expect("decode chat"))
                })
            });
    }

    #[divan::bench]
    fn openai_chat_decode_and_fold(bencher: divan::Bencher) {
        let raw = &*OPENAI_CHAT_SSE;
        let model =
            openai_compatible::OpenAiCompatible::with_id("groq", "https://api.groq.com/openai/v1")
                .api_key("bench")
                .model("qwen/qwen3.6-27b");
        let req = TextRequest::prompt(model, "bench");
        let client = Client::builder()
            .transport(StaticChunkTransport::sse(raw.clone(), 256))
            .build()
            .expect("client");

        bencher
            .counter(BytesCount::of_slice(raw.as_ref()))
            .bench(|| {
                RUNTIME.block_on(async {
                    divan::black_box(client.generate(req.clone()).await.expect("decode chat"))
                })
            });
    }

    #[divan::bench]
    fn anthropic_messages_decode_and_fold(bencher: divan::Bencher) {
        let raw = &*ANTHROPIC_SSE;
        let model = anthropic::Anthropic::from_env()
            .api_key("bench")
            .model("claude-sonnet-4-6");
        let req = TextRequest::prompt(model, "bench");
        let client = Client::builder()
            .transport(StaticChunkTransport::sse(raw.clone(), 256))
            .build()
            .expect("client");

        bencher
            .counter(BytesCount::of_slice(raw.as_ref()))
            .bench(|| {
                RUNTIME.block_on(async {
                    divan::black_box(
                        client
                            .generate(req.clone())
                            .await
                            .expect("decode anthropic"),
                    )
                })
            });
    }

    #[divan::bench]
    fn bedrock_converse_decode_and_fold(bencher: divan::Bencher) {
        let raw = &*BEDROCK_EVENTSTREAM;
        let model = amazon_bedrock::AmazonBedrock::builder()
            .api_key("bench")
            .region("us-east-1")
            .build()
            .expect("bedrock provider")
            .model("us.anthropic.claude-sonnet-4-6-v1:0");
        let req = TextRequest::prompt(model, "bench");
        let client = Client::builder()
            .transport(StaticChunkTransport::eventstream(raw.clone(), 256))
            .build()
            .expect("client");

        bencher
            .counter(BytesCount::of_slice(raw.as_ref()))
            .bench(|| {
                RUNTIME.block_on(async {
                    divan::black_box(client.generate(req.clone()).await.expect("decode bedrock"))
                })
            });
    }

    #[divan::bench]
    fn open_responses_decode_and_fold(bencher: divan::Bencher) {
        let raw = &*OPENAI_RESPONSES_SSE;
        let model = opencode::OpenCode::from_env()
            .api_key("bench")
            .model("gpt-5.5");
        let req = TextRequest::prompt(model, "bench");
        let client = Client::builder()
            .transport(StaticChunkTransport::sse(raw.clone(), 256))
            .build()
            .expect("client");

        bencher
            .counter(BytesCount::of_slice(raw.as_ref()))
            .bench(|| {
                RUNTIME.block_on(async {
                    divan::black_box(
                        client
                            .generate(req.clone())
                            .await
                            .expect("decode responses"),
                    )
                })
            });
    }

    #[divan::bench]
    fn google_interactions_decode_and_fold(bencher: divan::Bencher) {
        let raw = &*GEMINI_INTERACTIONS_SSE;
        let model = google::Google::from_env()
            .api_key("bench")
            .model_with("gemini-2.5-flash", ModelDefinition::api("interactions"))
            .expect("google interactions model");
        let req = TextRequest::prompt(model, "bench");
        let client = Client::builder()
            .transport(StaticChunkTransport::sse(raw.clone(), 256))
            .build()
            .expect("client");

        bencher
            .counter(BytesCount::of_slice(raw.as_ref()))
            .bench(|| {
                RUNTIME.block_on(async {
                    divan::black_box(
                        client
                            .generate(req.clone())
                            .await
                            .expect("decode interactions"),
                    )
                })
            });
    }

    #[divan::bench]
    fn response_fold_1000_deltas(bencher: divan::Bencher) {
        let mut events = Vec::with_capacity(1006);
        events.push(StreamEvent::ReasoningStart(ReasoningStartEvent {
            id: "r-0".into(),
            native: None,
        }));
        for _ in 0..400 {
            events.push(StreamEvent::ReasoningDelta(ReasoningDeltaEvent {
                id: "r-0".into(),
                text: "thinking token ".into(),
                native: None,
            }));
        }
        events.push(StreamEvent::ReasoningEnd(ReasoningEndEvent {
            id: "r-0".into(),
            text: None,
            native: None,
        }));
        events.push(StreamEvent::TextStart(TextStartEvent {
            id: "t-0".into(),
            native: None,
        }));
        for _ in 0..600 {
            events.push(StreamEvent::TextDelta(TextDeltaEvent {
                id: "t-0".into(),
                text: "output token ".into(),
                native: None,
            }));
        }
        events.push(StreamEvent::TextEnd(TextEndEvent {
            id: "t-0".into(),
            text: None,
            native: None,
        }));
        events.push(StreamEvent::Finish(FinishEvent {
            finish: FinishDetails::new(FinishReason::Stop),
            usage: None,
            message: None,
            native: None,
        }));

        bencher.bench_local(|| {
            let batch = events.clone();
            let stream = EventStream::new(Box::pin(futures_util::stream::iter(
                batch.into_iter().map(Ok),
            )));
            RUNTIME.block_on(async {
                divan::black_box(stream.collect_response().await.expect("complete"))
            })
        });
    }
}

// =============================================================================
// 2. Request Lowering (Client::compile_request)
// =============================================================================

#[divan::bench_group(name = "request_lower")]
mod request_lower {
    use super::*;

    #[divan::bench]
    fn openai_chat_20_tools_25_msgs(bencher: divan::Bencher) {
        let client = Client::builder().build().expect("client");
        let model = openai_compatible::OpenAiCompatible::with_id(
            "togetherai",
            "https://api.together.xyz/v1",
        )
        .api_key("bench")
        .model("meta-llama/Llama-3.3-70B-Instruct-Turbo");
        let req = TextRequest::messages(model, sample_conversation())
            .system("You are a concise Rust performance engineer.")
            .tools(sample_tools(20))
            .tool_choice(ToolChoice::tool("tool_0"))
            .max_tokens(4096)
            .temperature(0.2);

        bencher.bench(|| divan::black_box(client.compile_request(&req).expect("compile chat")));
    }

    #[divan::bench]
    fn anthropic_messages_20_tools_25_msgs(bencher: divan::Bencher) {
        let client = Client::builder().build().expect("client");
        let model = anthropic::Anthropic::from_env()
            .api_key("bench")
            .model("claude-opus-5-1");
        let req = TextRequest::messages(model, sample_conversation())
            .system("You are a concise Rust performance engineer.")
            .tools(sample_tools(20))
            .tool_choice(ToolChoice::tool("tool_0"))
            .max_tokens(8192)
            .cache(CachePolicy::Auto)
            .native(AnthropicOptions::new().thinking(AnthropicThinking::enabled(2048)));

        bencher
            .bench(|| divan::black_box(client.compile_request(&req).expect("compile anthropic")));
    }
}

// =============================================================================
// 3. End-to-End Replay Transport (CassetteTransport + RequestExecutor + decode)
// =============================================================================

#[divan::bench_group(name = "replay_e2e")]
mod replay_e2e {
    use super::*;

    #[divan::bench]
    fn openai_chat_cassette_single_chunk(bencher: divan::Bencher) {
        let cassette = &*TOGETHER_CASSETTE;
        let model = openai_compatible::OpenAiCompatible::with_id(
            "togetherai",
            "https://api.together.xyz/v1",
        )
        .api_key("fixture")
        .model("meta-llama/Llama-3.3-70B-Instruct-Turbo");
        let req = TextRequest::prompt(model, "Reply with exactly: Hello!")
            .system("You are concise.")
            .max_tokens(20)
            .temperature(0.0);

        bencher.bench(|| {
            let transport = CassetteTransport::from_cassette(
                "togetherai-streams-text",
                cassette.clone(),
                RedactOptions::default(),
                None,
                None,
            );
            let client = Client::builder()
                .transport(Arc::new(transport))
                .build()
                .expect("client");
            RUNTIME.block_on(async {
                divan::black_box(client.generate(req.clone()).await.expect("replay chat"))
            })
        });
    }

    #[divan::bench]
    fn openai_chat_cassette_64b_chunks(bencher: divan::Bencher) {
        let cassette = &*TOGETHER_CASSETTE;
        let model = openai_compatible::OpenAiCompatible::with_id(
            "togetherai",
            "https://api.together.xyz/v1",
        )
        .api_key("fixture")
        .model("meta-llama/Llama-3.3-70B-Instruct-Turbo");
        let req = TextRequest::prompt(model, "Reply with exactly: Hello!")
            .system("You are concise.")
            .max_tokens(20)
            .temperature(0.0);

        bencher.bench(|| {
            let transport = CassetteTransport::from_cassette(
                "togetherai-streams-text",
                cassette.clone(),
                RedactOptions::default(),
                None,
                Some(64),
            );
            let client = Client::builder()
                .transport(Arc::new(transport))
                .build()
                .expect("client");
            RUNTIME.block_on(async {
                divan::black_box(client.generate(req.clone()).await.expect("replay chat 64b"))
            })
        });
    }

    #[divan::bench]
    fn anthropic_messages_cassette_64b_chunks(bencher: divan::Bencher) {
        let cassette = &*OPENCODE_MESSAGES_CASSETTE;
        let model = opencode::OpenCode::from_env()
            .api_key("fixture")
            .model_with("claude-haiku-5-5", ModelDefinition::api("messages"))
            .expect("opencode messages model");
        let req = TextRequest::prompt(model, "Reply with exactly one word: hello").max_tokens(1024);

        bencher.bench(|| {
            let transport = CassetteTransport::from_cassette(
                "opencode/answers-over-messages",
                cassette.clone(),
                RedactOptions::default(),
                None,
                Some(64),
            );
            let client = Client::builder()
                .transport(Arc::new(transport))
                .build()
                .expect("client");
            RUNTIME.block_on(async {
                divan::black_box(client.generate(req.clone()).await.expect("replay messages"))
            })
        });
    }
}
