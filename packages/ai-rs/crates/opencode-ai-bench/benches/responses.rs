use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, LazyLock};

use bytes::Bytes;
use divan::counter::BytesCount;
use opencode_ai::providers::openai;
use opencode_ai::schema::messages::{
    AssistantContentPart, AssistantMessage, Message, TextPart, ToolCallPart, ToolResultPart,
};
use opencode_ai::schema::tools::{ToolChoice, ToolDefinition, ToolResultValue};
use opencode_ai::transport::{
    BodyStream, BoxFuture, HttpRequest, HttpResponse, Transport, TransportError, WebSocketChannel,
    WebSocketConnector, WebSocketFrame, WebSocketHandshake, WebSocketOptions, WsBoxFuture,
};
use opencode_ai::{Client, Request, RunOptions};
use opencode_ai_replay::{Interaction, WebSocketEvent, WsDirection, load_cassette};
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

fn first_ws_server_frames(cassette_name: &str) -> (Vec<String>, usize) {
    let loaded = load_cassette(cassette_name).expect("cassette exists");
    let ws = loaded
        .cassette
        .interactions
        .into_iter()
        .find_map(|ix| match ix {
            Interaction::Websocket(ws) => Some(ws),
            Interaction::Http(_) => None,
        })
        .expect("cassette has websocket interaction");
    let mut frames = Vec::new();
    let mut total_bytes = 0usize;
    let mut saw_first_client = false;
    for ev in ws.events {
        match ev {
            WebSocketEvent::Text {
                direction: WsDirection::Client,
                ..
            } => {
                if saw_first_client {
                    break;
                }
                saw_first_client = true;
            }
            WebSocketEvent::Text {
                direction: WsDirection::Server,
                body,
            } if saw_first_client => {
                total_bytes += body.len();
                frames.push(body);
            }
            _ => {}
        }
    }
    (frames, total_bytes)
}

static RESPONSES_TOOL_LOOP_SSE: LazyLock<Bytes> = LazyLock::new(|| {
    first_http_response_bytes("openai-responses/openai-responses-gpt-5-5-tool-loop")
});
static RESPONSES_REASONING_SSE: LazyLock<Bytes> = LazyLock::new(|| {
    first_http_response_bytes("openai-responses/openai-responses-gpt-5-5-reasoning")
});
static RESPONSES_WS_FRAMES: LazyLock<(Vec<String>, usize)> = LazyLock::new(|| {
    first_ws_server_frames("openai-responses-websocket/continues-a-tool-call-over-one-socket")
});

struct StaticSseTransport {
    raw: Bytes,
    chunk_size: usize,
}

impl Transport for StaticSseTransport {
    fn send(
        &self,
        _request: HttpRequest,
    ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
        let raw = self.raw.clone();
        let chunk_size = self.chunk_size.max(1);
        Box::pin(async move {
            let chunks: Vec<std::result::Result<Bytes, TransportError>> = (0..raw.len())
                .step_by(chunk_size)
                .map(|start| Ok(raw.slice(start..(start + chunk_size).min(raw.len()))))
                .collect();
            let body: BodyStream = Box::pin(futures_util::stream::iter(chunks));
            Ok(HttpResponse {
                status: 200,
                headers: BTreeMap::from([(
                    "content-type".to_owned(),
                    "text/event-stream; charset=utf-8".to_owned(),
                )]),
                body,
            })
        })
    }
}

struct StaticWsChannel {
    frames: VecDeque<String>,
}

impl WebSocketChannel for StaticWsChannel {
    fn send<'a>(&'a mut self, _frame: WebSocketFrame) -> WsBoxFuture<'a, opencode_ai::Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn recv<'a>(&'a mut self) -> WsBoxFuture<'a, opencode_ai::Result<Option<WebSocketFrame>>> {
        let next = self.frames.pop_front().map(WebSocketFrame::Text);
        Box::pin(async move { Ok(next) })
    }

    fn close<'a>(&'a mut self) -> WsBoxFuture<'a, opencode_ai::Result<()>> {
        Box::pin(async { Ok(()) })
    }
}

struct StaticWsConnector {
    frames: Vec<String>,
}

impl WebSocketConnector for StaticWsConnector {
    fn connect(
        &self,
        _session: &str,
        _handshake: WebSocketHandshake,
    ) -> WsBoxFuture<'_, opencode_ai::Result<Box<dyn WebSocketChannel>>> {
        let frames = VecDeque::from(self.frames.clone());
        Box::pin(
            async move { Ok(Box::new(StaticWsChannel { frames }) as Box<dyn WebSocketChannel>) },
        )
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
    let mut messages = Vec::with_capacity(25);
    for turn in 0..8 {
        messages.push(Message::user(format!(
            "Turn {turn}: inspect src/module_{turn}.rs and summarize any bottlenecks."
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
    messages.push(Message::user("Summarize all findings concisely."));
    messages
}

#[divan::bench_group(name = "responses_sse")]
mod responses_sse {
    use super::*;

    #[divan::bench]
    fn decode_and_fold_tool_loop(bencher: divan::Bencher) {
        let raw = &*RESPONSES_TOOL_LOOP_SSE;
        let model = openai::provider().api_key("bench").model("gpt-5.5");
        let req = Request::prompt(model, "bench");
        let client = Client::builder()
            .transport(Arc::new(StaticSseTransport {
                raw: raw.clone(),
                chunk_size: 256,
            }))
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
    fn decode_and_fold_reasoning(bencher: divan::Bencher) {
        let raw = &*RESPONSES_REASONING_SSE;
        let model = openai::provider().api_key("bench").model("gpt-5.5");
        let req = Request::prompt(model, "bench");
        let client = Client::builder()
            .transport(Arc::new(StaticSseTransport {
                raw: raw.clone(),
                chunk_size: 256,
            }))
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
                            .expect("decode reasoning"),
                    )
                })
            });
    }
}

#[divan::bench_group(name = "responses_ws")]
mod responses_ws {
    use super::*;

    #[divan::bench]
    fn driver_and_decode_tool_continuation(bencher: divan::Bencher) {
        let (frames, total_bytes) = &*RESPONSES_WS_FRAMES;
        let model = openai::provider().api_key("bench").model("gpt-5.5");
        let req = Request::prompt(model, "What is the weather in Paris?");
        let client = Client::builder()
            .websocket_connector(Arc::new(StaticWsConnector {
                frames: frames.clone(),
            }))
            .build()
            .expect("client");

        bencher.counter(BytesCount::new(*total_bytes)).bench(|| {
            RUNTIME.block_on(async {
                divan::black_box(
                    client
                        .generate_with(
                            req.clone(),
                            RunOptions::new().websocket(WebSocketOptions::session("bench")),
                        )
                        .await
                        .expect("decode ws"),
                )
            })
        });
    }
}

#[divan::bench_group(name = "responses_lower")]
mod responses_lower {
    use super::*;

    #[divan::bench]
    fn compile_20_tools_25_msgs(bencher: divan::Bencher) {
        let client = Client::builder().build().expect("client");
        let model = openai::provider().api_key("bench").model("gpt-5.5");
        let req = Request::messages(model, sample_conversation())
            .system("You are a concise Rust performance engineer.")
            .tools(sample_tools(20))
            .tool_choice(ToolChoice::tool("tool_0"))
            .max_tokens(4096);

        bencher.bench(|| {
            divan::black_box(
                client
                    .compile_request(&req)
                    .expect("compile responses request"),
            )
        });
    }
}
