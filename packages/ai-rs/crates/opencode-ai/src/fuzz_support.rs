//! Internal entrypoints compiled only under `--cfg fuzzing` for `packages/ai-rs/fuzz`.
//!
//! Not part of the public API: normal builds, docs, and tests do not compile this module.

use std::collections::{BTreeMap, VecDeque};
use std::sync::LazyLock;

use bytes::Bytes;
use futures_util::StreamExt;
use serde_json::{Map, Value};

use crate::api::ApiImpl;
use crate::providers::{
    alibaba, amazon_bedrock, anthropic, cerebras, cohere, google, meta, mistral, openai,
    openrouter, venice, vercel_ai_gateway, xai,
};
use crate::response::ResponseFold;
use crate::schema::media::{MediaAsset, decode_base64_str, detect_media_type, kind_of};
use crate::schema::request::Request;
use crate::transport::aws_eventstream::{TypedAwsEventStream, crc32, decode_typed_frame};
use crate::transport::sse::{SseDecoder, SseEvent, SseOptions};
use crate::transport::websocket::{
    WebSocketChannelDriver, WebSocketChannelExecution, decode_ws_frame, to_websocket_url,
};
use crate::transport::{ExecutedResponse, TimedBodyStream, WebSocketFrame};
use crate::{Model, ModelDefinition};

static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio fuzz runtime")
});

fn split_chunks(data: &[u8], chunk_size: usize) -> Vec<Bytes> {
    if data.is_empty() {
        return vec![Bytes::new()];
    }
    let step = chunk_size.max(1);
    data.chunks(step).map(Bytes::copy_from_slice).collect()
}

fn body_from_chunks(chunks: Vec<Bytes>) -> TimedBodyStream {
    Box::pin(futures_util::stream::iter(chunks.into_iter().map(Ok)))
}

fn decode_sse_all(chunks: &[&[u8]], options: SseOptions) -> crate::Result<Vec<SseEvent>> {
    let mut decoder = SseDecoder::new(options);
    let mut out = VecDeque::new();
    for chunk in chunks {
        decoder.push_into(chunk, &mut out)?;
    }
    decoder.finish_into(&mut out)?;
    Ok(out.into_iter().collect())
}

/// Fuzz the incremental SSE decoder across option combinations and chunk boundaries.
pub fn fuzz_sse(data: &[u8]) {
    let (&mode, payload) = match data.split_first() {
        Some(pair) => pair,
        None => (&0u8, data),
    };
    let options = SseOptions {
        include_done: (mode & 1) != 0,
        allowed_events: match (mode >> 1) & 3 {
            0 => None,
            1 => Some(vec!["message", "content_block_delta"]),
            2 => Some(vec!["response.output_text.delta", "response.completed"]),
            _ => Some(vec!["custom"]),
        },
    };
    let single = decode_sse_all(&[payload], options.clone());
    let chunk_size = ((mode >> 3) as usize % 17) + 1;
    let chunks: Vec<&[u8]> = if payload.is_empty() {
        vec![&[]]
    } else {
        payload.chunks(chunk_size).collect()
    };
    let chunked = decode_sse_all(&chunks, options);
    assert_eq!(
        single.is_ok(),
        chunked.is_ok(),
        "SSE decoder error/ok mismatch between single-chunk and {chunk_size}-byte chunks"
    );
    if let (Ok(a), Ok(b)) = (single, chunked) {
        assert_eq!(a, b, "SSE decoder events differed across chunk boundaries");
    }
}

fn wrap_valid_crc_frame(raw_headers: &[u8], payload: &[u8]) -> Vec<u8> {
    let total_len = match 16usize
        .checked_add(raw_headers.len())
        .and_then(|n| n.checked_add(payload.len()))
        .and_then(|n| u32::try_from(n).ok())
    {
        Some(len) => len,
        None => return Vec::new(),
    };
    let Ok(headers_len) = u32::try_from(raw_headers.len()) else {
        return Vec::new();
    };
    let mut frame = Vec::with_capacity(total_len as usize);
    frame.extend_from_slice(&total_len.to_be_bytes());
    frame.extend_from_slice(&headers_len.to_be_bytes());
    frame.extend_from_slice(&crc32(&frame[0..8]).to_be_bytes());
    frame.extend_from_slice(raw_headers);
    frame.extend_from_slice(payload);
    frame.extend_from_slice(&crc32(&frame).to_be_bytes());
    frame
}

fn encode_string_headers(headers: &[(&str, &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, value) in headers {
        let nb = name.as_bytes();
        let vb = value.as_bytes();
        if nb.len() > u8::MAX as usize || vb.len() > u16::MAX as usize {
            continue;
        }
        out.push(nb.len() as u8);
        out.extend_from_slice(nb);
        out.push(7u8);
        out.extend_from_slice(&(vb.len() as u16).to_be_bytes());
        out.extend_from_slice(vb);
    }
    out
}

/// Fuzz the AWS binary event-stream decoder (raw frame decoding + streaming + lazy JSON wrapping).
pub fn fuzz_aws_eventstream(data: &[u8]) {
    let bytes = Bytes::copy_from_slice(data);
    let _ = decode_typed_frame(&bytes);

    let (&mode, payload) = match data.split_first() {
        Some(pair) => pair,
        None => (&0u8, data),
    };
    let chunk_size = ((mode & 0x3f) as usize % 19) + 1;

    // On half of inputs, wrap fuzzer bytes in a CRC-valid frame so coverage penetrates header decoding.
    let framed: Vec<u8> = if (mode & 0x80) != 0 && payload.len() >= 2 {
        let split = (payload[0] as usize) % payload.len().max(1);
        let (hdrs, body) = payload[1..].split_at(split.min(payload.len() - 1));
        wrap_valid_crc_frame(hdrs, body)
    } else {
        payload.to_vec()
    };

    let run = |chunks: Vec<Bytes>| -> crate::Result<Vec<(String, Option<Value>)>> {
        RUNTIME.block_on(async move {
            let mut stream =
                TypedAwsEventStream::new(body_from_chunks(chunks), "bedrock-converse", None);
            let mut out = Vec::new();
            while let Some(item) = stream.next().await {
                let frame = item?;
                let raw = frame.diagnostic_raw_body();
                let wrapped = frame.to_wrapped_json().ok();
                out.push((raw, wrapped));
            }
            Ok(out)
        })
    };

    let single = run(vec![Bytes::copy_from_slice(&framed)]);
    let chunked = run(split_chunks(&framed, chunk_size));
    assert_eq!(
        single.is_ok(),
        chunked.is_ok(),
        "AWS event-stream error/ok mismatch between single-chunk and {chunk_size}-byte chunks"
    );
    if let (Ok(a), Ok(b)) = (single, chunked) {
        assert_eq!(
            a, b,
            "AWS event-stream frames differed across chunk boundaries"
        );
    }
}

fn decode_protocol_stream(request: &Request, content_type: &str, data: &[u8]) {
    let ApiImpl::Language(protocol) = &request.model.api().implementation else {
        return;
    };
    let mut headers = BTreeMap::new();
    headers.insert("content-type".to_owned(), content_type.to_owned());

    let mut req = request.clone();
    // Flip include_raw based on input length parity so both fast path and raw path are fuzzed.
    req.include_raw = (data.len() & 1) == 1;

    let chunks = if data.len() > 64 {
        split_chunks(data, 61)
    } else {
        vec![Bytes::copy_from_slice(data)]
    };

    let response = ExecutedResponse {
        url: "https://fuzz.invalid/v1/stream".to_owned(),
        status: 200,
        headers,
        body: body_from_chunks(chunks),
    };
    let mut stream = protocol.decode_stream(&req, response);
    RUNTIME.block_on(async {
        let mut fold = ResponseFold::new();
        while let Some(item) = stream.next().await {
            match item {
                Ok(ev) => fold.push(ev),
                Err(_) => break,
            }
        }
        let _ = fold.complete();
    });
}

fn req_for(model: Model) -> Request {
    Request::prompt(model, "fuzz")
}

pub fn fuzz_protocol_openai_chat(data: &[u8]) {
    static REQ: LazyLock<Request> = LazyLock::new(|| {
        req_for(
            cerebras::Cerebras::from_env()
                .api_key("fuzz")
                .model("gpt-oss-120b"),
        )
    });
    decode_protocol_stream(&REQ, "text/event-stream; charset=utf-8", data);
}

pub fn fuzz_protocol_openai_responses(data: &[u8]) {
    static REQ: LazyLock<Request> =
        LazyLock::new(|| req_for(openai::OpenAi::from_env().api_key("fuzz").model("gpt-5.5")));
    decode_protocol_stream(&REQ, "text/event-stream; charset=utf-8", data);
}

pub fn fuzz_protocol_open_responses(data: &[u8]) {
    static BASE_REQ: LazyLock<Request> = LazyLock::new(|| {
        req_for(
            openrouter::OpenRouter::from_env()
                .api_key("fuzz")
                .model_with("openai/gpt-5.4-mini", ModelDefinition::api("responses"))
                .expect("openrouter responses"),
        )
    });
    static XAI_REQ: LazyLock<Request> = LazyLock::new(|| {
        req_for(
            xai::Xai::from_env()
                .api_key("fuzz")
                .model_with("grok-4.5", ModelDefinition::api("responses"))
                .expect("xai responses"),
        )
    });
    static ALIBABA_REQ: LazyLock<Request> = LazyLock::new(|| {
        req_for(
            alibaba::Alibaba::region("ap-southeast-1")
                .expect("alibaba provider")
                .api_key("fuzz")
                .model_with("qwen3.8-max", ModelDefinition::api("responses"))
                .expect("alibaba responses"),
        )
    });
    static META_REQ: LazyLock<Request> = LazyLock::new(|| {
        req_for(
            meta::Meta::from_env()
                .api_key("fuzz")
                .model_with("llama-4-maverick", ModelDefinition::api("responses"))
                .expect("meta responses"),
        )
    });

    let (&selector, payload) = match data.split_first() {
        Some(pair) => pair,
        None => (&0u8, data),
    };
    let req = match selector & 3 {
        0 => &*BASE_REQ,
        1 => &*XAI_REQ,
        2 => &*ALIBABA_REQ,
        _ => &*META_REQ,
    };
    decode_protocol_stream(req, "text/event-stream; charset=utf-8", payload);
}

pub fn fuzz_protocol_anthropic_messages(data: &[u8]) {
    static REQ: LazyLock<Request> = LazyLock::new(|| {
        req_for(
            anthropic::Anthropic::from_env()
                .api_key("fuzz")
                .model("claude-sonnet-4-6"),
        )
    });
    decode_protocol_stream(&REQ, "text/event-stream; charset=utf-8", data);
}

pub fn fuzz_protocol_bedrock_converse(data: &[u8]) {
    static REQ: LazyLock<Request> = LazyLock::new(|| {
        req_for(
            amazon_bedrock::AmazonBedrock::builder()
                .api_key("fuzz")
                .region("us-east-1")
                .build()
                .expect("bedrock provider")
                .model("us.anthropic.claude-sonnet-4-6-v1:0"),
        )
    });
    decode_protocol_stream(&REQ, "application/vnd.amazon.eventstream", data);

    // Also wrap fuzzer payload bytes into CRC-valid Bedrock event frames so coverage reaches JSON decoding.
    if let Some((&kind_byte, payload)) = data.split_first() {
        const EVENT_TYPES: &[&str] = &[
            "messageStart",
            "contentBlockStart",
            "contentBlockDelta",
            "contentBlockStop",
            "messageStop",
            "metadata",
            "internalServerException",
            "modelStreamErrorException",
            "throttlingException",
            "validationException",
        ];
        let et = EVENT_TYPES[kind_byte as usize % EVENT_TYPES.len()];
        let is_exception = kind_byte as usize % EVENT_TYPES.len() >= 6;
        let headers = if is_exception {
            encode_string_headers(&[(":message-type", "exception"), (":exception-type", et)])
        } else {
            encode_string_headers(&[(":message-type", "event"), (":event-type", et)])
        };
        let frame = wrap_valid_crc_frame(&headers, payload);
        decode_protocol_stream(&REQ, "application/vnd.amazon.eventstream", &frame);
    }
}

pub fn fuzz_protocol_gemini(data: &[u8]) {
    static REQ: LazyLock<Request> = LazyLock::new(|| {
        req_for(
            google::Google::from_env()
                .api_key("fuzz")
                .model("gemini-2.5-flash"),
        )
    });
    decode_protocol_stream(&REQ, "text/event-stream; charset=utf-8", data);
}

pub fn fuzz_protocol_google_interactions(data: &[u8]) {
    static REQ: LazyLock<Request> = LazyLock::new(|| {
        req_for(
            google::Google::from_env()
                .api_key("fuzz")
                .model_with("gemini-2.5-flash", ModelDefinition::api("interactions"))
                .expect("google interactions"),
        )
    });
    decode_protocol_stream(&REQ, "text/event-stream; charset=utf-8", data);
}

pub fn fuzz_protocol_cohere_chat(data: &[u8]) {
    static REQ: LazyLock<Request> = LazyLock::new(|| {
        req_for(
            cohere::Cohere::from_env()
                .api_key("fuzz")
                .model("command-a-03-2025"),
        )
    });
    decode_protocol_stream(&REQ, "text/event-stream; charset=utf-8", data);
}

pub fn fuzz_protocol_mistral_chat(data: &[u8]) {
    static REQ: LazyLock<Request> = LazyLock::new(|| {
        req_for(
            mistral::Mistral::from_env()
                .api_key("fuzz")
                .model("mistral-large-latest"),
        )
    });
    decode_protocol_stream(&REQ, "text/event-stream; charset=utf-8", data);
}

pub fn fuzz_protocol_venice_chat(data: &[u8]) {
    static REQ: LazyLock<Request> = LazyLock::new(|| {
        req_for(
            venice::Venice::from_env()
                .api_key("fuzz")
                .model("deepseek-v4-flash"),
        )
    });
    decode_protocol_stream(&REQ, "text/event-stream; charset=utf-8", data);
}

pub fn fuzz_protocol_gateway(data: &[u8]) {
    static REQ: LazyLock<Request> = LazyLock::new(|| {
        req_for(
            vercel_ai_gateway::VercelAiGateway::from_env()
                .api_key("fuzz")
                .model_with(
                    "anthropic/claude-sonnet-4.6",
                    ModelDefinition::api("chat-completions"),
                )
                .expect("vercel gateway chat"),
        )
    });
    decode_protocol_stream(&REQ, "text/event-stream; charset=utf-8", data);
}

/// Fuzz WebSocket URL conversion, frame decoding, continuation driver observation, and WS stream decoding.
pub fn fuzz_websocket_frames(data: &[u8]) {
    static REQ: LazyLock<Request> =
        LazyLock::new(|| req_for(openai::OpenAi::from_env().api_key("fuzz").model("gpt-5.5")));

    // Exercise binary frame rejection.
    let _ = decode_ws_frame(
        WebSocketFrame::Binary(Bytes::copy_from_slice(data)),
        "wss://api.openai.com/v1/responses",
    );

    let text = String::from_utf8_lossy(data);
    let _ = to_websocket_url(&text);

    // Split input by newline into a sequence of WebSocket frames.
    let raw_frames: Vec<String> = text
        .split('\n')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();

    let mut body = Map::new();
    body.insert("model".into(), Value::String("gpt-5.5".into()));
    body.insert("input".into(), Value::Array(Vec::new()));
    let mut driver = crate::protocols::openai_responses::OpenResponsesContinuationDriver::new(
        "openai/responses",
        "OpenAI Responses",
        body,
    );
    if let Ok(create) = driver.create(None) {
        for frame in &raw_frames {
            if let Ok(decoded) =
                decode_ws_frame(WebSocketFrame::Text(frame.clone()), "wss://fuzz.invalid/v1")
            {
                let _ = driver.observe(&create, &decoded);
            }
        }
    }

    // Also drive the WebSocket frame stream decoder + ResponseFold.
    let frame_stream = Box::pin(futures_util::stream::iter(raw_frames.into_iter().map(Ok)));
    let exec = WebSocketChannelExecution::from_frames(frame_stream, None);
    let mut req = REQ.clone();
    req.include_raw = (data.len() & 1) == 1;
    let mut events = crate::protocols::openai_responses::decode_ws_frame_stream(&req, exec, true);
    RUNTIME.block_on(async {
        let mut fold = ResponseFold::new();
        while let Some(item) = events.next().await {
            match item {
                Ok(ev) => fold.push(ev),
                Err(_) => break,
            }
        }
        let _ = fold.complete();
    });
}

/// Fuzz data URL parsing, media asset normalization, base64 decoding, and magic-byte sniffing.
pub fn fuzz_data_url(data: &[u8]) {
    let _ = detect_media_type(data);

    let text = String::from_utf8_lossy(data);
    let s = text.as_ref();

    let _ = kind_of(s);
    let _ = decode_base64_str(s);
    if let Some(asset) = MediaAsset::parse_data_url(s) {
        let _ = asset.kind();
        let _ = asset.inline();
        let _ = asset.wire_url();
        let _ = asset.decode_inline_bytes();
    }
    let _ = MediaAsset::from_data_url(s);
    let _ = MediaAsset::make(s, None);
    let _ = MediaAsset::make(s, Some("image/png"));
    let _ = MediaAsset::image(s, None);
    let _ = MediaAsset::from_tool_file(Some(s), None, "image/png");
}
