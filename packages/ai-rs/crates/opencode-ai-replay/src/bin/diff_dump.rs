//! Replays a JSON manifest of cassette calls through `opencode-ai`'s public `Client` over a
//! single-response stub transport (no network) and writes one NDJSON result per call to stdout.
//! Driven by `packages/ai-rs/script/diff-cassettes.ts`.

use std::collections::{BTreeMap, HashMap};
use std::io::{self, BufWriter, Read, Write};
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use opencode_ai::provider::ModelDefinition;
use opencode_ai::providers::{
    Alibaba, AmazonBedrock, Anthropic, AnthropicCompatible, AssemblyAi, Azure, Baseten, Cartesia,
    Cerebras, CloudflareAiGateway, CloudflareWorkersAi, Cohere, DeepInfra, Deepgram, DigitalOcean,
    ElevenLabs, Google, GoogleVertex, Groq, Meta, MiniMax, Mistral, Moonshot, OpenAi,
    OpenAiCompatible, OpenCode, OpenRouter, TypesafeAi, Venice, VercelAiGateway, Xai, Zai,
};
use opencode_ai::transport::{BoxFuture, HttpRequest, HttpResponse, Transport, TransportError};
use opencode_ai::{
    AiError, AiErrorReason, ChoiceOption, Client, DecisionQuestion, DecisionRequest,
    EmbeddingRequest, Freeform, ImageRequest, JobStatus, MediaAsset, Provider, ScoreLevel,
    SpeechRequest, SpeechVoice, TextRequest, Tool, TranscriptionRequest, VideoRequest,
};
use opencode_ai_replay::{
    BodyEncoding, Cassette, Interaction, WebSocketEvent, WsDirection, load_cassette,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

type AnyError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CallSpec {
    id: String,
    cassette: String,
    index: usize,
    ws_turn: Option<usize>,
    kind: String,
    provider: String,
    api: Option<String>,
    model: String,
    #[serde(default)]
    include_raw: bool,
    freeform_tool: Option<String>,
    job_id: Option<String>,
    voice: Option<String>,
    #[serde(default)]
    example_decision: bool,
}

struct StubTransport {
    status: u16,
    headers: BTreeMap<String, String>,
    body: Bytes,
}

impl Transport for StubTransport {
    fn send(&self, _req: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        let (status, headers, body) = (self.status, self.headers.clone(), self.body.clone());
        Box::pin(async move {
            let chunks = (!body.is_empty()).then_some(Ok(body));
            Ok(HttpResponse {
                status,
                headers,
                body: Box::pin(futures_util::stream::iter(chunks)),
            })
        })
    }
}

fn stub_for(cassette: &Cassette, spec: &CallSpec) -> Result<StubTransport, AnyError> {
    let ix = cassette
        .interactions
        .get(spec.index)
        .ok_or_else(|| format!("missing interaction {} in {}", spec.index, spec.cassette))?;
    match ix {
        Interaction::Http(http) => {
            let headers = http
                .response
                .headers
                .iter()
                .filter(|(k, _)| {
                    !matches!(
                        k.to_ascii_lowercase().as_str(),
                        "content-encoding" | "transfer-encoding" | "content-length"
                    )
                })
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let body = match http.response.body_encoding {
                Some(BodyEncoding::Base64) => Bytes::from(STANDARD.decode(&http.response.body)?),
                _ => Bytes::from(http.response.body.as_bytes().to_vec()),
            };
            Ok(StubTransport {
                status: http.response.status,
                headers,
                body,
            })
        }
        Interaction::Websocket(ws) => {
            let turn = spec.ws_turn.ok_or("wsTurn required for websocket")?;
            let turns = ws
                .events
                .iter()
                .fold(Vec::<Vec<&str>>::new(), |mut acc, ev| {
                    if ev.direction() == WsDirection::Client {
                        acc.push(Vec::new());
                    } else if let WebSocketEvent::Text { body, .. } = ev {
                        if acc.is_empty() {
                            acc.push(Vec::new());
                        }
                        if let Some(last) = acc.last_mut() {
                            last.push(body);
                        }
                    }
                    acc
                });
            let frames = turns
                .into_iter()
                .filter(|t| !t.is_empty())
                .nth(turn)
                .ok_or_else(|| format!("missing ws turn {turn} in {}", spec.id))?;
            let sse: String = frames
                .into_iter()
                .flat_map(|f| {
                    f.split('\n')
                        .map(|l| format!("data: {l}\n"))
                        .chain(["\n".into()])
                })
                .collect();
            let headers = BTreeMap::from([("content-type".into(), "text/event-stream".into())]);
            Ok(StubTransport {
                status: 200,
                headers,
                body: Bytes::from(sse),
            })
        }
    }
}

fn build_provider(id: &str) -> Result<Provider, AnyError> {
    macro_rules! env_p {
        ($t:ty) => {
            <$t>::from_env().api_key("fixture").into_provider()
        };
    }
    let p = match id {
        "alibaba" => Alibaba::region("ap-southeast-1")?
            .api_key("fixture")
            .into_provider(),
        "amazon-bedrock" => AmazonBedrock::builder()
            .region("us-east-1")
            .api_key("fixture")
            .build()?
            .into_provider(),
        "anthropic" => env_p!(Anthropic),
        "anthropic-compatible" => AnthropicCompatible::new("https://example.test/v1")
            .api_key("fixture")
            .into_provider(),
        "assemblyai" => env_p!(AssemblyAi),
        "azure" => Azure::resource("fixture")
            .api_key("fixture")
            .build()?
            .into_provider(),
        "baseten" => env_p!(Baseten),
        "cartesia" => env_p!(Cartesia),
        "cerebras" => env_p!(Cerebras),
        "cloudflare-ai-gateway" => CloudflareAiGateway::account("fixture")
            .gateway_id("fixture")
            .build()
            .api_key("fixture")
            .into_provider(),
        "cloudflare-workers-ai" => CloudflareWorkersAi::account("fixture")
            .build()
            .api_key("fixture")
            .into_provider(),
        "cohere" => env_p!(Cohere),
        "deepgram" => env_p!(Deepgram),
        "deepinfra" => env_p!(DeepInfra),
        "digitalocean" => env_p!(DigitalOcean),
        "elevenlabs" => env_p!(ElevenLabs),
        "google" => env_p!(Google),
        "google-vertex" => GoogleVertex::builder()
            .project("fixture")
            .location("us-central1")
            .api_key("fixture")
            .build()
            .into_provider(),
        "groq" => env_p!(Groq),
        "meta" => env_p!(Meta),
        "minimax" => env_p!(MiniMax),
        "mistral" => env_p!(Mistral),
        "moonshot" => env_p!(Moonshot),
        "openai" => env_p!(OpenAi),
        "openai-compatible" => OpenAiCompatible::new("https://example.test/v1")
            .api_key("fixture")
            .into_provider(),
        "opencode" => env_p!(OpenCode),
        "openrouter" => env_p!(OpenRouter),
        "typesafe-ai" => env_p!(TypesafeAi),
        "venice" => env_p!(Venice),
        "vercel-ai-gateway" => env_p!(VercelAiGateway),
        "xai" => env_p!(Xai),
        "zai" => env_p!(Zai),
        other => return Err(format!("unknown provider: {other}").into()),
    };
    Ok(p)
}

fn put_opt<T: Serialize>(map: &mut Map<String, Value>, key: &str, val: Option<T>) {
    if let Some(v) = val
        && let Ok(j) = serde_json::to_value(v)
    {
        map.insert(key.into(), j);
    }
}

fn ser_error(err: &AiError) -> Value {
    let mut m = Map::new();
    let tag = match err.reason() {
        AiErrorReason::RateLimit { rate_limit, .. } => {
            put_opt(&mut m, "rateLimit", rate_limit.as_ref());
            "RateLimit"
        }
        AiErrorReason::QuotaExceeded { .. } => "QuotaExceeded",
        AiErrorReason::ContextOverflow => "ContextOverflow",
        AiErrorReason::PayloadTooLarge => "PayloadTooLarge",
        AiErrorReason::MediaLimit => "MediaLimit",
        AiErrorReason::InvalidReasoning => "InvalidReasoning",
        AiErrorReason::InvalidRequest { parameter } => {
            put_opt(&mut m, "parameter", parameter.as_ref());
            "InvalidRequest"
        }
        AiErrorReason::Authentication => "Authentication",
        AiErrorReason::ContentFilter => "ContentFilter",
        AiErrorReason::Provider { problem, .. } => {
            put_opt(&mut m, "problem", Some(problem));
            "Provider"
        }
        AiErrorReason::InvalidOutput { route } => {
            put_opt(&mut m, "route", route.as_ref());
            "InvalidOutput"
        }
        AiErrorReason::Timeout { .. } => "Timeout",
        AiErrorReason::Network { .. } => "Network",
        AiErrorReason::Unsupported { .. } => "Unsupported",
        AiErrorReason::ProviderConfiguration { .. } => "ProviderConfiguration",
        AiErrorReason::Incomplete { .. } => "Incomplete",
        AiErrorReason::JobIncomplete { state, job_id } => {
            put_opt(&mut m, "state", Some(state));
            put_opt(&mut m, "jobId", Some(job_id));
            "JobIncomplete"
        }
        _ => "Unknown",
    };
    m.insert("tag".into(), json!(tag));
    m.insert("message".into(), json!(err.message()));
    m.insert("isRetryable".into(), json!(err.is_retryable()));
    m.insert("isContextOverflow".into(), json!(err.is_context_overflow()));
    put_opt(&mut m, "status", err.status());
    put_opt(&mut m, "code", err.code());
    put_opt(&mut m, "body", err.body());
    put_opt(
        &mut m,
        "retryAfterMs",
        err.retry_after().map(|d| d.as_millis() as u64),
    );
    put_opt(&mut m, "partial", err.partial());
    Value::Object(m)
}

fn wrap<T: Serialize>(res: Result<T, AiError>) -> Result<Value, AnyError> {
    Ok(match res {
        Ok(v) => json!({ "ok": serde_json::to_value(v)? }),
        Err(e) => json!({ "error": ser_error(&e) }),
    })
}

fn wrap_status(res: Result<JobStatus, AiError>) -> Result<Value, AnyError> {
    let status = match res {
        Ok(s) => s,
        Err(e) => return Ok(json!({ "error": ser_error(&e) })),
    };
    let val = match status {
        JobStatus::Running(progress) => {
            let mut m = serde_json::to_value(*progress)?
                .as_object()
                .cloned()
                .unwrap_or_default();
            m.insert("status".into(), json!("running"));
            Value::Object(m)
        }
        JobStatus::Completed => json!({ "status": "completed" }),
        JobStatus::Failed { error } => json!({ "status": "failed", "error": ser_error(&error) }),
        JobStatus::Cancelled => json!({ "status": "cancelled" }),
        JobStatus::Expired => json!({ "status": "expired" }),
        _ => json!({ "status": "unknown" }),
    };
    Ok(json!({ "ok": val }))
}

fn decision_questions(example: bool) -> Vec<DecisionQuestion> {
    let refund = DecisionQuestion::predicate("refund", "Is the customer asking for a refund?");
    let levels = |a, b, c| [ScoreLevel::new(a), ScoreLevel::new(b), ScoreLevel::new(c)];
    if example {
        let dept = DecisionQuestion::choice(
            "department",
            "Which team should handle this?",
            [
                ChoiceOption::with_description("billing", "Payments and refunds"),
                ChoiceOption::new("technical"),
            ],
        );
        let urg = DecisionQuestion::score(
            "urgency",
            "How urgent is this?",
            levels("Can wait", "Needs prompt attention", "Blocking revenue"),
        );
        return vec![refund, dept, urg];
    }
    let dept = DecisionQuestion::choice(
        "department",
        "Which team should handle this support request?",
        [
            ChoiceOption::with_description(
                "billing",
                "Payments, invoices, refunds, or failed charges",
            ),
            ChoiceOption::with_description("technical", "Bugs, outages, or integrations"),
            ChoiceOption::with_description("sales", "Pricing, upgrades, or new accounts"),
        ],
    );
    let urg = DecisionQuestion::score(
        "urgency",
        "How urgent is this support request?",
        levels(
            "Can wait for normal support",
            "Needs prompt attention",
            "Actively blocking revenue",
        ),
    );
    vec![dept, urg, refund]
}

macro_rules! drain_stream {
    ($res:expr) => {
        match $res {
            Err(err) => json!({ "events": [], "error": ser_error(&err) }),
            Ok(mut stream) => {
                let mut events = Vec::new();
                let mut error = None;
                while let Some(item) = stream.next().await {
                    match item {
                        Ok(ev) => events.push(serde_json::to_value(ev)?),
                        Err(err) => {
                            error = Some(ser_error(&err));
                            break;
                        }
                    }
                }
                match error {
                    Some(err) => json!({ "events": events, "error": err }),
                    None => json!({ "events": events }),
                }
            }
        }
    };
}

async fn run_call(c: &Client, spec: &CallSpec) -> Result<Value, AnyError> {
    if spec.kind == "extraction" {
        return run_extraction(c, &spec.model).await;
    }
    let p = build_provider(&spec.provider)?;
    let def = spec
        .api
        .as_deref()
        .map_or_else(ModelDefinition::default, ModelDefinition::api);
    let job = spec.job_id.as_deref().unwrap_or("job-1");
    let m = spec.model.as_str();
    let out = match spec.kind.as_str() {
        "language" => {
            let mut req =
                TextRequest::prompt(p.try_model_with(m, def)?, "hi").include_raw(spec.include_raw);
            if let Some(name) = &spec.freeform_tool {
                let schema = json!({"type":"object","properties":{"input":{"type":"string"}},"required":["input"],"additionalProperties":false});
                req = req.tool(Tool::raw(name, "freeform", schema).freeform(Freeform::text())?);
            }
            drain_stream!(c.stream(req).await)
        }
        "compact" => wrap(
            c.compact(TextRequest::prompt(p.try_model_with(m, def)?, "hi"))
                .await,
        )?,
        "compact-checkpoint" => wrap(
            c.compact_checkpoint(TextRequest::prompt(p.try_model_with(m, def)?, "hi"))
                .await,
        )?,
        "embedding" => wrap(
            c.embed(EmbeddingRequest::new(p.try_embedding_with(m, def)?, ["hi"]))
                .await,
        )?,
        "decision" => {
            let qs = decision_questions(spec.example_decision);
            wrap(
                c.decide(DecisionRequest::text(
                    p.try_decision_with(m, def)?,
                    "hi",
                    qs,
                ))
                .await,
            )?
        }
        "image" => wrap(
            c.image()
                .generate(ImageRequest::new(p.try_image_with(m, def)?, "hi"))
                .await,
        )?,
        "image-stream" => drain_stream!(
            c.image()
                .stream(ImageRequest::new(p.try_image_with(m, def)?, "hi"))
                .await
        ),
        "image-start" => wrap(
            c.image()
                .start(ImageRequest::new(p.try_image_with(m, def)?, "hi"))
                .await,
        )?,
        "image-status" => wrap_status(c.image().status(&p.try_image_with(m, def)?, job).await)?,
        "image-result" => wrap(c.image().result(&p.try_image_with(m, def)?, job).await)?,
        "image-cancel" => wrap(c.image().cancel(&p.try_image_with(m, def)?, job).await)?,
        "video-start" => wrap(
            c.video()
                .start(VideoRequest::new(p.try_video_with(m, def)?, "hi"))
                .await,
        )?,
        "video-status" => wrap_status(c.video().status(&p.try_video_with(m, def)?, job).await)?,
        "video-result" => wrap(c.video().result(&p.try_video_with(m, def)?, job).await)?,
        "speech" | "speech-stream" => {
            let mut req = SpeechRequest::new(p.try_speech_with(m, def)?, "hi");
            if let Some(v) = &spec.voice {
                req = req.voice(SpeechVoice::name(v));
            }
            if spec.kind == "speech" {
                wrap(c.speech().generate(req).await)?
            } else {
                drain_stream!(c.speech().stream(req).await)
            }
        }
        "transcription" | "transcription-stream" | "transcription-start" => {
            let audio = if spec.kind == "transcription-start" {
                MediaAsset::from_url("https://example.test/a.mp3")
            } else {
                MediaAsset::from_bytes(Bytes::from_static(&[0; 4]), "audio/mpeg")
            };
            let req = TranscriptionRequest::new(p.try_transcription_with(m, def)?, audio);
            match spec.kind.as_str() {
                "transcription" => wrap(c.transcription().generate(req).await)?,
                "transcription-stream" => drain_stream!(c.transcription().stream(req).await),
                _ => wrap(c.transcription().start(req).await)?,
            }
        }
        "transcription-status" => wrap_status(
            c.transcription()
                .status(&p.try_transcription_with(m, def)?, job)
                .await,
        )?,
        "transcription-result" => wrap(
            c.transcription()
                .result(&p.try_transcription_with(m, def)?, job)
                .await,
        )?,
        other => return Err(format!("unknown kind: {other}").into()),
    };
    Ok(out)
}

#[cfg(feature = "experimental")]
async fn run_extraction(client: &Client, model_id: &str) -> Result<Value, AnyError> {
    use opencode_ai::experimental::{
        CloudflareExtractionSettings, ExtractionField, ExtractionRequest,
        cloudflare_workers_ai_extraction_model,
    };
    let settings = CloudflareExtractionSettings::account("fixture").api_key("fixture");
    let model = cloudflare_workers_ai_extraction_model(model_id, settings)?;
    let fields = [
        ("invoiceNumber", ExtractionField::text()),
        ("dueDate", ExtractionField::date()),
        ("total", ExtractionField::number()),
        ("contacts", ExtractionField::list("text")),
        ("poNumber", ExtractionField::text()),
    ];
    wrap(
        client
            .extract(ExtractionRequest::new(model, "hi", fields))
            .await,
    )
}

#[cfg(not(feature = "experimental"))]
async fn run_extraction(_client: &Client, _model_id: &str) -> Result<Value, AnyError> {
    Err("diff_dump must be built with --all-features for extraction cassettes".into())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), AnyError> {
    let mut input = String::new();
    io::stdin().read_to_string(&mut input)?;
    let specs: Vec<CallSpec> = serde_json::from_str(&input)?;
    let mut cache: HashMap<String, Cassette> = HashMap::new();
    let mut out = BufWriter::new(io::stdout().lock());
    for spec in &specs {
        if !cache.contains_key(&spec.cassette) {
            let loaded = load_cassette(&spec.cassette)?.cassette;
            cache.insert(spec.cassette.clone(), loaded);
        }
        let stub = stub_for(&cache[&spec.cassette], spec)?;
        let client = Client::builder()
            .transport(Arc::new(stub))
            .no_retry()
            .build()?;
        let result = run_call(&client, spec)
            .await
            .map_err(|e| format!("{}: {e}", spec.id))?;
        serde_json::to_writer(&mut out, &json!({ "id": spec.id, "result": result }))?;
        out.write_all(b"\n")?;
    }
    out.flush()?;
    Ok(())
}
