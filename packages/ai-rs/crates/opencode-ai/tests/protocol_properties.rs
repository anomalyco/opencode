//! Property tests powered by `tear-pbt` verifying every streaming protocol's decode-and-fold
//! produces the exact same `TextResponse` for a real cassette body under random rechunking.

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use opencode_ai::transport::{
    BodyStream, BoxFuture, HttpRequest, HttpResponse, Transport, TransportError,
};
use opencode_ai::{Client, TextRequest, TextResponse};
use opencode_ai_replay::{BodyEncoding, Interaction, load_cassette};
use tear_pbt::prelude::*;

static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio current_thread runtime")
});

struct RecordedBody {
    bytes: Bytes,
    headers: BTreeMap<String, String>,
}

fn first_http_response(cassette_name: &str) -> RecordedBody {
    let loaded = load_cassette(cassette_name).expect("cassette loads");
    let response = loaded
        .cassette
        .interactions
        .into_iter()
        .find_map(|ix| match ix {
            Interaction::Http(h) => Some(h.response),
            Interaction::Websocket(_) => None,
        })
        .expect("cassette has http interaction");
    let raw_bytes = match response.body_encoding {
        Some(BodyEncoding::Base64) => STANDARD
            .decode(response.body.as_bytes())
            .expect("valid base64 cassette body"),
        Some(BodyEncoding::Text) | None => response.body.into_bytes(),
    };
    RecordedBody {
        bytes: Bytes::from(raw_bytes),
        headers: response.headers,
    }
}

struct RechunkTransport {
    chunks: Vec<Bytes>,
    headers: BTreeMap<String, String>,
}

impl Transport for RechunkTransport {
    fn send(
        &self,
        _request: HttpRequest,
    ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
        let chunks: Vec<std::result::Result<Bytes, TransportError>> =
            self.chunks.iter().cloned().map(Ok).collect();
        let headers = self.headers.clone();
        Box::pin(async move {
            let body: BodyStream = Box::pin(futures_util::stream::iter(chunks));
            Ok(HttpResponse {
                status: 200,
                headers,
                body,
            })
        })
    }
}

fn split_bytes_at_cuts(raw: &Bytes, raw_cuts: &[usize]) -> Vec<Bytes> {
    if raw.is_empty() {
        return vec![Bytes::new()];
    }
    let mut cuts: Vec<usize> = raw_cuts.iter().map(|&c| c.min(raw.len())).collect();
    cuts.sort_unstable();
    let mut chunks = Vec::with_capacity(cuts.len() + 1);
    let mut start = 0usize;
    for end in cuts {
        chunks.push(raw.slice(start..end));
        start = end;
    }
    chunks.push(raw.slice(start..));
    chunks
}

fn decode_and_fold(
    request: &TextRequest,
    chunks: Vec<Bytes>,
    headers: &BTreeMap<String, String>,
) -> TextResponse {
    let client = Client::builder()
        .transport(Arc::new(RechunkTransport {
            chunks,
            headers: headers.clone(),
        }))
        .build()
        .expect("build client");
    RUNTIME.block_on(async {
        client
            .generate(request.clone())
            .await
            .expect("decode and fold")
    })
}

fn assert_rechunk_invariant(cassette_name: &str, request: TextRequest) {
    let recorded = first_http_response(cassette_name);
    let baseline = decode_and_fold(&request, vec![recorded.bytes.clone()], &recorded.headers);
    let len = recorded.bytes.len();
    let stride_cuts: Vec<usize> = (0..=len).step_by(7).collect();

    property(
        r#gen::vec(r#gen::usize_range(0..=len), 1..=64),
        |cx, cuts| {
            let chunks = split_bytes_at_cuts(&recorded.bytes, &cuts);
            cx.collect_in(
                "chunk_count",
                if chunks.len() <= 4 {
                    "1..=4"
                } else if chunks.len() <= 16 {
                    "5..=16"
                } else {
                    "17+"
                },
            );
            let actual = decode_and_fold(&request, chunks, &recorded.headers);
            prop_assert_eq!(actual, baseline.clone());
        },
    )
    .example(vec![1])
    .example(stride_cuts)
    .check();
}

#[cfg(feature = "cerebras")]
#[tear_pbt::test(runs = 32)]
fn openai_chat_decode_and_fold_is_rechunk_invariant() {
    let model = opencode_ai::providers::cerebras::Cerebras::from_env()
        .api_key("fixture")
        .model("gpt-oss-120b");
    assert_rechunk_invariant(
        "cerebras-chat/cerebras-gpt-oss-120b-tool-call",
        TextRequest::prompt(model, "rechunk"),
    );
}

#[cfg(feature = "openai")]
#[tear_pbt::test(runs = 32)]
fn openai_responses_decode_and_fold_is_rechunk_invariant() {
    let model = opencode_ai::providers::openai::OpenAi::from_env()
        .api_key("fixture")
        .model("gpt-5.5");
    assert_rechunk_invariant(
        "openai-responses/openai-responses-gpt-5-5-tool-loop",
        TextRequest::prompt(model, "rechunk"),
    );
}

#[cfg(feature = "openrouter")]
#[tear_pbt::test(runs = 32)]
fn open_responses_decode_and_fold_is_rechunk_invariant() {
    let model = opencode_ai::providers::openrouter::OpenRouter::from_env()
        .api_key("fixture")
        .model_with(
            "openai/gpt-5.4-mini",
            opencode_ai::provider::ModelDefinition::api("responses"),
        )
        .expect("openrouter responses model");
    assert_rechunk_invariant(
        "openrouter-responses/continues-a-tool-call",
        TextRequest::prompt(model, "rechunk"),
    );
}

#[cfg(feature = "xai")]
#[tear_pbt::test(runs = 32)]
fn xai_responses_decode_and_fold_is_rechunk_invariant() {
    let model = opencode_ai::providers::xai::Xai::from_env()
        .api_key("fixture")
        .model_with(
            "grok-4.5",
            opencode_ai::provider::ModelDefinition::api("responses"),
        )
        .expect("xai responses model");
    assert_rechunk_invariant("pdf/xai-user-input", TextRequest::prompt(model, "rechunk"));
}

#[cfg(feature = "alibaba")]
#[tear_pbt::test(runs = 32)]
fn alibaba_responses_decode_and_fold_is_rechunk_invariant() {
    let model = opencode_ai::providers::alibaba::Alibaba::region("ap-southeast-1")
        .expect("alibaba provider")
        .api_key("fixture")
        .model_with(
            "qwen3.8-max",
            opencode_ai::provider::ModelDefinition::api("responses"),
        )
        .expect("alibaba responses model");
    assert_rechunk_invariant(
        "alibaba-responses/qwen-3-8-max-replays-reasoning-through-a-tool-loop-and-follow-up",
        TextRequest::prompt(model, "rechunk"),
    );
}

#[cfg(feature = "meta")]
#[tear_pbt::test(runs = 32)]
fn meta_responses_decode_and_fold_is_rechunk_invariant() {
    let model = opencode_ai::providers::meta::Meta::from_env()
        .api_key("fixture")
        .model_with(
            "llama-4-maverick",
            opencode_ai::provider::ModelDefinition::api("responses"),
        )
        .expect("meta responses model");
    assert_rechunk_invariant(
        "meta-responses/replays-encrypted-reasoning-through-a-tool-loop",
        TextRequest::prompt(model, "rechunk"),
    );
}

#[cfg(feature = "anthropic")]
#[tear_pbt::test(runs = 32)]
fn anthropic_messages_decode_and_fold_is_rechunk_invariant() {
    let model = opencode_ai::providers::anthropic::Anthropic::from_env()
        .api_key("fixture")
        .model("claude-sonnet-4-6");
    assert_rechunk_invariant(
        "alibaba-messages/qwen-3-7-plus-streams-thinking-enabled",
        TextRequest::prompt(model, "rechunk"),
    );
}

#[cfg(feature = "amazon-bedrock")]
#[tear_pbt::test(runs = 32)]
fn bedrock_converse_decode_and_fold_is_rechunk_invariant() {
    let model = opencode_ai::providers::amazon_bedrock::AmazonBedrock::builder()
        .api_key("fixture")
        .region("us-east-1")
        .build()
        .expect("bedrock provider")
        .model("us.anthropic.claude-sonnet-4-6-v1:0");
    assert_rechunk_invariant(
        "bedrock-converse/streams-a-tool-call",
        TextRequest::prompt(model, "rechunk"),
    );
}

#[cfg(feature = "google")]
#[tear_pbt::test(runs = 32)]
fn gemini_decode_and_fold_is_rechunk_invariant() {
    let model = opencode_ai::providers::google::Google::from_env()
        .api_key("fixture")
        .model("gemini-2.5-flash");
    assert_rechunk_invariant(
        "gemini/gemini-2-5-flash-image",
        TextRequest::prompt(model, "rechunk"),
    );
}

#[cfg(feature = "google")]
#[tear_pbt::test(runs = 32)]
fn google_interactions_decode_and_fold_is_rechunk_invariant() {
    let model = opencode_ai::providers::google::Google::from_env()
        .api_key("fixture")
        .model_with(
            "gemini-2.5-flash",
            opencode_ai::provider::ModelDefinition::api("interactions"),
        )
        .expect("google interactions model");
    assert_rechunk_invariant(
        "google-interactions/streams-reasoning-and-retains-thought-signatures",
        TextRequest::prompt(model, "rechunk"),
    );
}

#[cfg(feature = "cohere")]
#[tear_pbt::test(runs = 32)]
fn cohere_chat_decode_and_fold_is_rechunk_invariant() {
    let model = opencode_ai::providers::cohere::Cohere::from_env()
        .api_key("fixture")
        .model("command-a-03-2025");
    assert_rechunk_invariant(
        "cohere/continues-a-native-tool-call",
        TextRequest::prompt(model, "rechunk"),
    );
}

#[cfg(feature = "mistral")]
#[tear_pbt::test(runs = 32)]
fn mistral_chat_decode_and_fold_is_rechunk_invariant() {
    let model = opencode_ai::providers::mistral::Mistral::from_env()
        .api_key("fixture")
        .model("mistral-large-latest");
    assert_rechunk_invariant(
        "mistral-chat/drives-a-tool-loop",
        TextRequest::prompt(model, "rechunk"),
    );
}

#[cfg(feature = "venice")]
#[tear_pbt::test(runs = 32)]
fn venice_chat_decode_and_fold_is_rechunk_invariant() {
    let model = opencode_ai::providers::venice::Venice::from_env()
        .api_key("fixture")
        .model("deepseek-v4-flash");
    assert_rechunk_invariant(
        "venice-chat/deepseek-v4-flash-preserves-reasoning-through-a-tool-loop-and-follow-up",
        TextRequest::prompt(model, "rechunk"),
    );
}

#[cfg(feature = "vercel-ai-gateway")]
#[tear_pbt::test(runs = 32)]
fn gateway_decode_and_fold_is_rechunk_invariant() {
    let model = opencode_ai::providers::vercel_ai_gateway::VercelAiGateway::from_env()
        .api_key("fixture")
        .model_with(
            "anthropic/claude-sonnet-4.6",
            opencode_ai::provider::ModelDefinition::api("chat-completions"),
        )
        .expect("vercel gateway chat model");
    assert_rechunk_invariant(
        "vercel-ai-gateway-reasoning",
        TextRequest::prompt(model, "rechunk"),
    );
}
