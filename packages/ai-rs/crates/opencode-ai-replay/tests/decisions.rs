//! Cross-language conformance and unit tests for decisions.
//!
//! Replays all 9 TS decision cassettes IN PLACE from `packages/ai/test/fixtures/recordings/`
//! and ports every test case from `packages/ai/test/decision.test.ts` and
//! `packages/ai/test/provider/decision.recorded.test.ts`.

#![cfg(feature = "decision")]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use opencode_ai::error::TimeoutScope;
use opencode_ai::provider::ModelDefinition;
use opencode_ai::providers::{
    azure, baseten,
    cloudflare_ai_gateway::{self, CloudflareAiGatewayConfig},
    cloudflare_workers_ai::{self, CloudflareWorkersAiConfig},
    digitalocean, google, google_vertex, openai, opencode, openrouter, typesafe_ai,
    vercel_ai_gateway,
};
use opencode_ai::schema::events::{UsageCost, UsageCostSource};
use opencode_ai::transport::{BoxFuture, HttpRequest, HttpResponse, Transport, TransportError};
use opencode_ai::{
    AiErrorReason, ChoiceOption, ChoiceProbability, ChoiceValue, Client, DecisionAnswer,
    DecisionErrorReason, DecisionPart, DecisionQuestion, DecisionRequest, DecisionResponse,
    HttpOptions, MediaAsset, Model, PredicateCriteria, ScoreLevel, ScoreProbability, Timeout,
    TimeoutOptions, Usage,
};
use opencode_ai_replay::{CassetteTransport, RedactOptions, ReplayOptions};
use regex::Regex;
use serde_json::{Map, Value, json};

const TICKET: &str =
    "I was charged twice for the same invoice. Please refund the duplicate payment today.";

fn recorded_questions() -> Vec<DecisionQuestion> {
    vec![
        DecisionQuestion::choice(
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
        ),
        DecisionQuestion::score(
            "urgency",
            "How urgent is this support request?",
            [
                ScoreLevel::new("Can wait for normal support"),
                ScoreLevel::new("Needs prompt attention"),
                ScoreLevel::new("Actively blocking revenue"),
            ],
        ),
        DecisionQuestion::predicate("refund", "Is the customer asking for a refund?"),
    ]
}

fn unit_questions() -> Vec<DecisionQuestion> {
    vec![
        DecisionQuestion::choice(
            "department",
            "Which team should handle this?",
            [
                ChoiceOption::with_description("billing", "Payments and refunds"),
                ChoiceOption::new("technical"),
            ],
        ),
        DecisionQuestion::score(
            "urgency",
            "How urgent is this?",
            [
                ScoreLevel::new("Can wait"),
                ScoreLevel::with_description("Needs attention", "Same day"),
                ScoreLevel::new("Blocking"),
            ],
        ),
        DecisionQuestion::predicate("refund", "Is the customer asking for a refund?"),
    ]
}

fn defect_question() -> DecisionQuestion {
    DecisionQuestion::predicate_with_criteria(
        "defect",
        "Is the customer reporting a product defect?",
        PredicateCriteria::new(
            Some("The product itself is broken or faulty."),
            Some("Preference, sizing, shipping, or pricing complaint."),
        ),
    )
}

fn system_one_wire_answers() -> Value {
    json!({
        "department": {
            "type": "choice",
            "choice": "billing",
            "probabilities": { "technical": 0.1, "billing": 0.9 },
            "confidence": 0.8
        },
        "urgency": {
            "type": "score",
            "score": 1.2,
            "probabilities": { "2": 0.2, "0": 0, "1": 0.8 },
            "legend": { "0": "Can wait", "1": "Needs attention: Same day", "2": "Blocking" },
            "confidence": 0.6
        },
        "refund": { "type": "noul", "noul": 0.97 }
    })
}

fn expected_unit_answers() -> Vec<DecisionAnswer> {
    vec![
        DecisionAnswer::Choice {
            name: "department".into(),
            choice: ChoiceValue::from("billing"),
            probabilities: vec![
                ChoiceProbability {
                    value: ChoiceValue::from("billing"),
                    probability: 0.9,
                },
                ChoiceProbability {
                    value: ChoiceValue::from("technical"),
                    probability: 0.1,
                },
            ],
            confidence: 0.8,
        },
        DecisionAnswer::Score {
            name: "urgency".into(),
            score: 1.2,
            probabilities: vec![
                ScoreProbability {
                    value: 0,
                    label: "Can wait".into(),
                    probability: 0.0,
                },
                ScoreProbability {
                    value: 1,
                    label: "Needs attention".into(),
                    probability: 0.8,
                },
                ScoreProbability {
                    value: 2,
                    label: "Blocking".into(),
                    probability: 0.2,
                },
            ],
            confidence: 0.6,
        },
        DecisionAnswer::Predicate {
            name: "refund".into(),
            probability: 0.97,
        },
    ]
}

fn cassette_client(cassette: &str, options: ReplayOptions) -> (Client, CassetteTransport) {
    let transport = CassetteTransport::load(cassette, options).expect("cassette loads");
    let client = Client::builder()
        .transport(Arc::new(transport.clone()))
        .build()
        .unwrap();
    (client, transport)
}

fn cloudflare_replay_options() -> ReplayOptions {
    let re = Regex::new(r"/client/v4/accounts/[^/]+/").unwrap();
    ReplayOptions {
        redact: RedactOptions {
            url: Some(Arc::new(move |u| {
                re.replace(u, "/client/v4/accounts/{account}/").into_owned()
            })),
            ..RedactOptions::default()
        },
        ..ReplayOptions::default()
    }
}

struct FnTransport<F>(F);

impl<F> Transport for FnTransport<F>
where
    F: Fn(HttpRequest) -> Result<HttpResponse, TransportError> + Send + Sync + 'static,
{
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        let res = (self.0)(request);
        Box::pin(async move { res })
    }
}

fn mock_client<F>(handler: F) -> Client
where
    F: Fn(HttpRequest) -> Result<HttpResponse, TransportError> + Send + Sync + 'static,
{
    Client::builder()
        .transport(Arc::new(FnTransport(handler)))
        .build()
        .unwrap()
}

fn offline_client() -> Client {
    mock_client(|req| {
        panic!(
            "an invalid decision request reached the network: {}",
            req.url
        )
    })
}

fn json_response(status: u16, body: Value) -> Result<HttpResponse, TransportError> {
    let bytes = Bytes::from(serde_json::to_vec(&body).unwrap());
    let mut headers = BTreeMap::new();
    headers.insert("content-type".into(), "application/json".into());
    Ok(HttpResponse {
        status,
        headers,
        body: Box::pin(futures_util::stream::iter(vec![Ok(bytes)])),
    })
}

fn raw_response(
    status: u16,
    content_type: &str,
    body: Vec<u8>,
) -> Result<HttpResponse, TransportError> {
    let mut headers = BTreeMap::new();
    headers.insert("content-type".into(), content_type.into());
    Ok(HttpResponse {
        status,
        headers,
        body: Box::pin(futures_util::stream::iter(vec![Ok(Bytes::from(body))])),
    })
}

fn parse_req_body(req: &HttpRequest) -> Value {
    let bytes = req.body.as_ref().expect("request body present");
    serde_json::from_slice(bytes).expect("valid JSON request body")
}

fn png() -> MediaAsset {
    MediaAsset::from_bytes(vec![1u8, 2, 3], "image/png")
}

async fn assert_recorded_decision(
    client: &Client,
    model: Model,
    input: Vec<DecisionPart>,
) -> DecisionResponse {
    let questions = recorded_questions();
    let response = client
        .decide(DecisionRequest::new(model, input, questions))
        .await
        .unwrap();
    assert_eq!(response.answers.len(), 3);
    match &response.answers[0] {
        DecisionAnswer::Choice {
            choice,
            probabilities,
            confidence,
            ..
        } => {
            assert_eq!(choice, &ChoiceValue::from("billing"));
            let billing_p = probabilities
                .iter()
                .find(|p| p.value == ChoiceValue::from("billing"))
                .unwrap()
                .probability;
            assert!(billing_p > 0.5);
            assert!(*confidence > 0.0);
        }
        other => panic!("expected choice answer, got {other:?}"),
    }
    match &response.answers[1] {
        DecisionAnswer::Score {
            score,
            probabilities,
            confidence,
            ..
        } => {
            let labels: Vec<&str> = probabilities.iter().map(|p| p.label.as_str()).collect();
            assert_eq!(
                labels,
                vec![
                    "Can wait for normal support",
                    "Needs prompt attention",
                    "Actively blocking revenue",
                ]
            );
            assert!((0.0..=2.0).contains(score));
            assert!(*confidence > 0.0);
        }
        other => panic!("expected score answer, got {other:?}"),
    }
    match &response.answers[2] {
        DecisionAnswer::Predicate { probability, .. } => assert!(*probability > 0.5),
        other => panic!("expected predicate answer, got {other:?}"),
    }
    assert!(
        response
            .usage
            .as_ref()
            .and_then(|u| u.input_tokens)
            .unwrap_or(0)
            > 0
    );
    response
}

// ---------------------------------------------------------------------------
// Recorded cassette conformance tests (9 / 9)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn replays_typesafe_decision() {
    let (client, transport) = cassette_client(
        "typesafe-decision/decides-choice-score-and-predicate-questions",
        ReplayOptions::default(),
    );
    let model = typesafe_ai::TypesafeAi::from_env()
        .api_key("fixture")
        .decision_with("jev-latest", ModelDefinition::api("system-one"))
        .unwrap();
    assert_recorded_decision(&client, model, vec![DecisionPart::text(TICKET)]).await;
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_opencode_decision() {
    let (client, transport) = cassette_client(
        "opencode-decision/decides-choice-score-and-predicate-questions",
        ReplayOptions::default(),
    );
    let model = opencode::OpenCode::from_env()
        .api_key("fixture")
        .decision_with("jev-1.13-free", ModelDefinition::api("system-one"))
        .unwrap();
    assert_recorded_decision(&client, model, vec![DecisionPart::text(TICKET)]).await;
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_openrouter_decision() {
    let (client, transport) = cassette_client(
        "openrouter-decision/decides-choice-score-and-predicate-questions",
        ReplayOptions::default(),
    );
    let model = openrouter::OpenRouter::from_env()
        .api_key("fixture")
        .decision_with("typesafe/jev-1.13", ModelDefinition::api("system-one"))
        .unwrap();
    assert_recorded_decision(&client, model, vec![DecisionPart::text(TICKET)]).await;
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_openai_decision_about_json_state() {
    let (client, transport) = cassette_client(
        "openai-decision/decides-choice-score-and-predicate-questions-about-json-state",
        ReplayOptions::default(),
    );
    let model = openai::OpenAi::from_env()
        .api_key("fixture")
        .decision_with("gpt-6-luna", ModelDefinition::api("openai-decisions"))
        .unwrap();
    let response = assert_recorded_decision(
        &client,
        model,
        vec![DecisionPart::json(
            json!({ "ticket": TICKET, "plan": "pro" }),
        )],
    )
    .await;
    assert_eq!(
        response.usage.as_ref().and_then(|u| u.output_tokens),
        Some(0)
    );
    let meta = &response.native.as_ref().unwrap()["openai"];
    assert_eq!(meta["model"], "gpt-6-luna");
    assert_eq!(meta["usage"]["input_tokens"], 430);
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_google_decision() {
    let (client, transport) = cassette_client(
        "google-decision/decides-choice-score-and-predicate-questions",
        ReplayOptions::default(),
    );
    let model = google::Google::from_env()
        .api_key("fixture")
        .decision_with(
            "gemini-decision-1",
            ModelDefinition::api("google-decisions"),
        )
        .unwrap();
    let response = assert_recorded_decision(&client, model, vec![DecisionPart::text(TICKET)]).await;
    assert_eq!(
        response.usage.as_ref().and_then(|u| u.output_tokens),
        Some(0)
    );
    assert!(
        response.native.as_ref().unwrap()["google"]["usage"]["input_tokens_by_modality"].is_array()
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_cloudflare_workers_ai_decision() {
    let (client, transport) = cassette_client(
        "cloudflare-workers-ai-decision/decides-choice-score-and-predicate-questions",
        cloudflare_replay_options(),
    );
    let model = cloudflare_workers_ai::CloudflareWorkersAi::from_config(
        CloudflareWorkersAiConfig::account("fixture-account"),
    )
    .api_key("fixture")
    .decision_with(
        "@cf/cloudflare/clef",
        ModelDefinition::api("cloudflare-run-decisions"),
    )
    .unwrap();
    assert_recorded_decision(&client, model, vec![DecisionPart::text(TICKET)]).await;
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_cloudflare_ai_gateway_decision() {
    let (client, transport) = cassette_client(
        "cloudflare-ai-gateway-decision/decides-choice-score-and-predicate-questions",
        cloudflare_replay_options(),
    );
    let model = cloudflare_ai_gateway::CloudflareAiGateway::from_config(
        CloudflareAiGatewayConfig::account("fixture-account").gateway_api_key("fixture"),
    )
    .decision_with(
        "typesafe/jev",
        ModelDefinition::api("cloudflare-run-decisions"),
    )
    .unwrap();
    assert_recorded_decision(&client, model, vec![DecisionPart::text(TICKET)]).await;
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_baseten_decision() {
    let (client, transport) = cassette_client(
        "baseten-decision/decides-choice-score-and-predicate-questions",
        ReplayOptions::default(),
    );
    let model = baseten::Baseten::from_env()
        .api_key("fixture")
        .decision_with(
            "decision-models/baseten-elephant-9b-latest",
            ModelDefinition::api("baseten-system-one"),
        )
        .unwrap();
    assert_recorded_decision(&client, model, vec![DecisionPart::text(TICKET)]).await;
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_digitalocean_decision() {
    let (client, transport) = cassette_client(
        "digitalocean-decision/decides-choice-score-and-predicate-questions",
        ReplayOptions::default(),
    );
    let model = digitalocean::DigitalOcean::from_env()
        .api_key("fixture")
        .decision_with("typesafe-jev-1.13.0", ModelDefinition::api("system-one"))
        .unwrap();
    assert_recorded_decision(&client, model, vec![DecisionPart::text(TICKET)]).await;
    transport.assert_exhausted();
}

// ---------------------------------------------------------------------------
// Ported unit tests from packages/ai/test/decision.test.ts
// ---------------------------------------------------------------------------

#[tokio::test]
async fn decides_through_system_one_with_typesafe_image_assets() {
    let client = mock_client(|req| {
        assert_eq!(req.url, "https://typesafe.test/v1/systemone?trace=1");
        assert_eq!(
            req.headers.get("authorization").map(String::as_str),
            Some("Bearer test")
        );
        assert_eq!(
            req.headers.get("x-default").map(String::as_str),
            Some("yes")
        );
        assert_eq!(
            req.headers.get("x-request").map(String::as_str),
            Some("yes")
        );
        assert_eq!(
            req.headers
                .get("typesafe-danger-zone-images")
                .map(String::as_str),
            Some("true")
        );
        assert_eq!(
            parse_req_body(&req),
            json!({
                "deployment": "test",
                "request_metadata": "value",
                "trace": { "enabled": true },
                "model": "jev-latest",
                "state": ["Ticket:", { "ticket": "Please refund the duplicate charge." }, "<image-1>"],
                "assets": { "<image-1>": { "type": "image", "format": "png", "data_base64": "AQID" } },
                "questions": {
                    "department": {
                        "type": "choice",
                        "instructions": "Which team should handle this?",
                        "criteria": { "billing": "Payments and refunds", "technical": "" },
                    },
                    "urgency": {
                        "type": "score",
                        "instructions": "How urgent is this?",
                        "criteria": ["Can wait", "Needs attention: Same day", "Blocking"],
                    },
                    "refund": { "type": "noul", "instructions": "Is the customer asking for a refund?" },
                },
            })
        );
        json_response(
            200,
            json!({
                "model": "jev-1.14.0",
                "answers": system_one_wire_answers(),
                "usage": { "input_tokens": 30, "output_tokens": 6 },
            }),
        )
    });

    let mut provider_body = Map::new();
    provider_body.insert("deployment".into(), json!("test"));
    let mut req_body = Map::new();
    req_body.insert("request_metadata".into(), json!("value"));

    let model = typesafe_ai::TypesafeAi::from_env()
        .api_key("test")
        .base_url("https://typesafe.test/v1/")
        .header("x-default", "yes")
        .decision_with(
            "jev-latest",
            ModelDefinition::default().http(HttpOptions::default().body(provider_body)),
        )
        .unwrap();

    let response = client
        .decide(
            DecisionRequest::new(
                model,
                [
                    DecisionPart::text("Ticket:"),
                    DecisionPart::json(json!({ "ticket": "Please refund the duplicate charge." })),
                    DecisionPart::media(png()),
                ],
                unit_questions(),
            )
            .http(HttpOptions::default().body(json!({ "trace": { "enabled": true } })))
            .http(
                HttpOptions::default()
                    .header("x-request", "yes")
                    .query_param("trace", "1")
                    .body(req_body),
            ),
        )
        .await
        .unwrap();

    assert_eq!(response.answers, expected_unit_answers());
    assert_eq!(
        response.usage.as_ref().and_then(|u| u.total_tokens),
        Some(36)
    );
    assert_eq!(
        response.native.as_ref().unwrap()["typesafe"],
        serde_json::from_value::<Map<String, Value>>(json!({
            "model": "jev-1.14.0",
            "usage": { "input_tokens": 30, "output_tokens": 6 },
        }))
        .unwrap()
    );
}

#[tokio::test]
async fn sends_lone_input_object_as_system_one_state_and_maps_boolean_choices_back() {
    let client = mock_client(|req| {
        assert_eq!(req.url, "https://opencode.test/v1/systemone");
        assert_eq!(
            req.headers.get("authorization").map(String::as_str),
            Some("Bearer opencode-key")
        );
        assert_eq!(
            req.headers
                .get("typesafe-danger-zone-images")
                .map(String::as_str),
            Some("true")
        );
        assert_eq!(
            parse_req_body(&req),
            json!({
                "model": "jev-1.13",
                "state": { "ticket": "hello" },
                "questions": {
                    "greeting": {
                        "type": "choice",
                        "instructions": "Is this a greeting?",
                        "criteria": { "true": "", "false": "" },
                    },
                },
            })
        );
        json_response(
            200,
            json!({
                "model": "jev-1.13.0",
                "answers": {
                    "greeting": {
                        "type": "choice",
                        "choice": "true",
                        "probabilities": { "false": 0.01, "true": 0.99 },
                        "confidence": 1,
                    },
                },
                "usage": { "input_tokens": 10, "output_tokens": 2, "cost": 0.0004 },
            }),
        )
    });

    let model = opencode::OpenCode::from_env()
        .api_key("opencode-key")
        .base_url("https://opencode.test/v1")
        .decision("jev-1.13");

    let response = client
        .decide(DecisionRequest::json(
            model,
            json!({ "ticket": "hello" }),
            [DecisionQuestion::choice(
                "greeting",
                "Is this a greeting?",
                [ChoiceOption::new(true), ChoiceOption::new(false)],
            )],
        ))
        .await
        .unwrap();

    match &response.answers[0] {
        DecisionAnswer::Choice {
            choice,
            probabilities,
            ..
        } => {
            assert_eq!(choice, &ChoiceValue::Bool(true));
            assert_eq!(
                probabilities,
                &vec![
                    ChoiceProbability {
                        value: ChoiceValue::Bool(true),
                        probability: 0.99,
                    },
                    ChoiceProbability {
                        value: ChoiceValue::Bool(false),
                        probability: 0.01,
                    },
                ]
            );
        }
        other => panic!("expected choice answer, got {other:?}"),
    }
    assert_eq!(
        response.usage,
        Some(Usage {
            input_tokens: Some(10),
            output_tokens: Some(2),
            total_tokens: Some(12),
            cost: Some(UsageCost {
                usd: 0.0004,
                source: UsageCostSource::Provider,
            }),
            ..Default::default()
        })
    );
    assert_eq!(
        response.native.as_ref().unwrap()["opencode"],
        serde_json::from_value::<Map<String, Value>>(json!({
            "model": "jev-1.13.0",
            "usage": { "input_tokens": 10, "output_tokens": 2, "cost": 0.0004 },
        }))
        .unwrap()
    );
}

#[tokio::test]
async fn rejects_choice_with_both_boolean_and_string_of_same_text_for_system_one() {
    let model = typesafe_ai::TypesafeAi::from_env()
        .api_key("test")
        .decision("jev-latest");
    let err = offline_client()
        .decide(DecisionRequest::json(
            model,
            json!({ "ticket": "hello" }),
            [DecisionQuestion::choice(
                "ok",
                "OK?",
                [ChoiceOption::new(true), ChoiceOption::new("true")],
            )],
        ))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
    assert!(err.message().contains("ok"));
}

#[tokio::test]
async fn places_media_in_openrouter_state_and_downloads_url_media_first() {
    let client = mock_client(|req| {
        if req.method == "GET" {
            assert_eq!(req.url, "https://assets.test/before.png");
            return raw_response(200, "image/png", vec![1, 2, 3]);
        }
        assert_eq!(req.url, "https://openrouter.test/api/v1/systemone");
        assert_eq!(
            parse_req_body(&req),
            json!({
                "model": "cloudflare/clef-omni",
                "user": "user-1",
                "session_id": "session-1",
                "state": [
                    "Before:",
                    { "type": "image_url", "image_url": { "url": "data:image/png;base64,AQID" } },
                    { "type": "input_audio", "input_audio": { "data": "AAAA", "format": "wav" } },
                ],
                "questions": { "red": { "type": "noul", "instructions": "Is the image mostly red?" } },
            })
        );
        json_response(
            200,
            json!({
                "id": "gen-1",
                "model": "cloudflare/clef-omni-20261001",
                "provider": "Cloudflare",
                "answers": { "red": { "type": "noul", "noul": 0.98 } },
            }),
        )
    });

    let model = openrouter::OpenRouter::from_env()
        .api_key("openrouter-key")
        .base_url("https://openrouter.test/api/v1")
        .decision("cloudflare/clef-omni");

    let response = client
        .decide(
            DecisionRequest::new(
                model,
                [
                    DecisionPart::text("Before:"),
                    DecisionPart::media(
                        MediaAsset::from_url("https://assets.test/before.png")
                            .media_type("image/png"),
                    ),
                    DecisionPart::media(MediaAsset::from_base64("AAAA", "audio/wav")),
                ],
                [DecisionQuestion::predicate(
                    "red",
                    "Is the image mostly red?",
                )],
            )
            .http(HttpOptions::default().body(json!({
                "user": "user-1",
                "session_id": "session-1"
            }))),
        )
        .await
        .unwrap();

    assert_eq!(
        response.answers,
        vec![DecisionAnswer::Predicate {
            name: "red".into(),
            probability: 0.98,
        }]
    );
    assert_eq!(
        response.native.as_ref().unwrap()["openrouter"],
        serde_json::from_value::<Map<String, Value>>(json!({
            "model": "cloudflare/clef-omni-20261001",
            "responseId": "gen-1",
            "provider": "Cloudflare",
        }))
        .unwrap()
    );
}

#[tokio::test]
async fn sends_pdfs_as_file_parts_and_audio_by_openrouter_format_name() {
    let client = mock_client(|req| {
        assert_eq!(
            parse_req_body(&req)["state"],
            json!([
                { "type": "file", "file": { "file_data": "data:application/pdf;base64,JVBE", "filename": "invoice.pdf" } },
                { "type": "input_audio", "input_audio": { "data": "AAAA", "format": "wav" } },
            ])
        );
        json_response(
            200,
            json!({ "model": "google/gemini-decision-1", "answers": { "refund": { "type": "noul", "noul": 0.9 } } }),
        )
    });

    let model = openrouter::OpenRouter::from_env()
        .api_key("openrouter-key")
        .base_url("https://openrouter.test/api/v1")
        .decision("google/gemini-decision-1");

    client
        .decide(DecisionRequest::new(
            model,
            [
                DecisionPart::media_with_filename(
                    MediaAsset::from_base64("JVBE", "application/pdf"),
                    "invoice.pdf",
                ),
                DecisionPart::media(MediaAsset::from_base64("AAAA", "audio/x-wav")),
            ],
            [DecisionQuestion::predicate(
                "refund",
                "Is this a refund request?",
            )],
        ))
        .await
        .unwrap();
}

#[tokio::test]
async fn returns_system_one_refusals_as_per_question_errors() {
    let client = mock_client(|_| {
        json_response(
            200,
            json!({
                "model": "openai/gpt-6-luna-decisions",
                "answers": { "greeting": { "type": "noul", "noul": 0.99 }, "unsafe": { "type": "refusal" } },
            }),
        )
    });

    let model = openrouter::OpenRouter::from_env()
        .api_key("openrouter-key")
        .base_url("https://openrouter.test/api/v1")
        .decision("openai/gpt-6-luna-decisions");

    let response = client
        .decide(DecisionRequest::text(
            model,
            "hello",
            [
                DecisionQuestion::predicate("greeting", "Is this a greeting?"),
                DecisionQuestion::predicate("unsafe", "Something the model declines"),
            ],
        ))
        .await
        .unwrap();

    assert_eq!(
        response.answers,
        vec![
            DecisionAnswer::Predicate {
                name: "greeting".into(),
                probability: 0.99,
            },
            DecisionAnswer::Error {
                name: "unsafe".into(),
                reason: DecisionErrorReason::Refusal,
                raw: None,
                message: None,
            },
        ]
    );
}

#[tokio::test]
async fn puts_media_in_user_message_inside_baseten_state() {
    let client = mock_client(|req| {
        assert_eq!(req.url, "https://inference.baseten.co/v1/systemone");
        assert_eq!(
            parse_req_body(&req),
            json!({
                "model": "decision-models/baseten-mammoth-27b-latest",
                "state": {
                    "messages": [{
                        "role": "user",
                        "content": [
                            { "type": "text", "text": "Photo:" },
                            { "type": "image_url", "image_url": { "url": "data:image/png;base64,AQID" } },
                            { "type": "text", "text": "{\"source\":\"upload\"}" },
                        ],
                    }],
                },
                "questions": { "red": { "type": "noul", "instructions": "Is the photo mostly red?" } },
            })
        );
        json_response(
            200,
            json!({ "model": "mammoth", "answers": { "red": { "type": "noul", "noul": 0.99 } } }),
        )
    });

    let model = baseten::Baseten::from_env()
        .api_key("baseten-key")
        .decision("decision-models/baseten-mammoth-27b-latest");

    let response = client
        .decide(DecisionRequest::new(
            model,
            [
                DecisionPart::text("Photo:"),
                DecisionPart::media(png()),
                DecisionPart::json(json!({ "source": "upload" })),
            ],
            [DecisionQuestion::predicate(
                "red",
                "Is the photo mostly red?",
            )],
        ))
        .await
        .unwrap();

    assert_eq!(
        response.answers,
        vec![DecisionAnswer::Predicate {
            name: "red".into(),
            probability: 0.99,
        }]
    );
}

#[test]
fn decision_models_use_their_cloud_provider_routes() {
    let azure = azure::Azure::resource("fixture")
        .build()
        .unwrap()
        .decision("gpt-6-luna");
    assert_eq!(azure.api().name(), "openai-decisions");
    assert_eq!(
        azure.base_url(),
        Some("https://fixture.openai.azure.com/openai/v1")
    );
    assert_eq!(
        azure.query().get("api-version").map(String::as_str),
        Some("v1")
    );

    let vertex = google_vertex::GoogleVertex::builder()
        .project("fixture")
        .location("global")
        .build()
        .decision("gemini-decision-2")
        .unwrap();
    assert_eq!(vertex.api().name(), "google-decisions");
    assert_eq!(
        vertex.base_url(),
        Some("https://aiplatform.googleapis.com/v1beta1/projects/fixture/locations/global")
    );
}

#[tokio::test]
async fn decides_through_openai_decisions() {
    let client = mock_client(|req| {
        assert_eq!(req.url, "https://openai.test/v1/decisions?api=v1");
        assert_eq!(
            req.headers.get("authorization").map(String::as_str),
            Some("Bearer openai-key")
        );
        assert_eq!(
            parse_req_body(&req),
            json!({
                "safety_identifier": "user-1",
                "prompt_cache_key": "support-v1",
                "model": "gpt-6-luna",
                "input": [{
                    "role": "user",
                    "content": [
                        { "type": "input_text", "text": "Ticket:" },
                        { "type": "input_json", "data": { "ticket": "Please refund the duplicate charge." } },
                        { "type": "input_text", "text": "42" },
                        { "type": "input_image", "image_url": "data:image/png;base64,AQID" },
                        { "type": "input_image", "image_url": "https://assets.test/receipt.jpg" },
                    ],
                }],
                "questions": [
                    {
                        "name": "department",
                        "type": "choice",
                        "instructions": "Which team should handle this?",
                        "choices": [
                            { "value": "billing", "description": "Payments and refunds" },
                            { "value": "technical", "description": "" },
                        ],
                    },
                    {
                        "name": "urgency",
                        "type": "score",
                        "instructions": "How urgent is this?",
                        "levels": [
                            { "label": "Can wait" },
                            { "label": "Needs attention", "description": "Same day" },
                            { "label": "Blocking" },
                        ],
                    },
                    { "name": "refund", "type": "predicate", "instructions": "Is the customer asking for a refund?" },
                ],
            })
        );
        // Answers returned out of order; protocol restores question order by name.
        json_response(
            200,
            json!({
                "model": "gpt-6-luna",
                "answers": [
                    { "type": "predicate", "name": "refund", "probability": 0.97 },
                    {
                        "type": "choice",
                        "name": "department",
                        "choice": "billing",
                        "probabilities": [
                            { "value": "billing", "probability": 0.9 },
                            { "value": "technical", "probability": 0.1 },
                        ],
                        "confidence": 0.8,
                    },
                    {
                        "type": "score",
                        "name": "urgency",
                        "score": 1.2,
                        "probabilities": [
                            { "value": 0, "label": "Can wait", "probability": 0 },
                            { "value": 1, "label": "Needs attention", "probability": 0.8 },
                            { "value": 2, "label": "Blocking", "probability": 0.2 },
                        ],
                        "confidence": 0.6,
                    },
                ],
                "usage": { "input_tokens": 40, "output_tokens": 0, "total_tokens": 40 },
            }),
        )
    });

    let model = openai::OpenAi::from_env()
        .api_key("openai-key")
        .base_url("https://openai.test/v1")
        .decision_with(
            "gpt-6-luna",
            ModelDefinition::default().http(HttpOptions::default().query_param("api", "v1")),
        )
        .unwrap();

    let response = client
        .decide(
            DecisionRequest::new(
                model,
                [
                    DecisionPart::text("Ticket:"),
                    DecisionPart::json(json!({ "ticket": "Please refund the duplicate charge." })),
                    DecisionPart::json(json!(42)),
                    DecisionPart::media(png()),
                    DecisionPart::media(
                        MediaAsset::from_url("https://assets.test/receipt.jpg")
                            .media_type("image/jpeg"),
                    ),
                ],
                unit_questions(),
            )
            .native(opencode_ai::providers::openai::OpenAiDecisionOptions {
                safety_identifier: Some("user-1".into()),
                prompt_cache_key: Some("support-v1".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();

    assert_eq!(response.answers, expected_unit_answers());
    assert_eq!(
        response.usage.as_ref().and_then(|u| u.input_tokens),
        Some(40)
    );
    assert_eq!(
        response.native.as_ref().unwrap()["openai"],
        serde_json::from_value::<Map<String, Value>>(json!({
            "model": "gpt-6-luna",
            "usage": { "input_tokens": 40, "output_tokens": 0, "total_tokens": 40 },
        }))
        .unwrap()
    );
}

#[tokio::test]
async fn returns_openai_refusals_as_per_question_errors() {
    let client = mock_client(|_| {
        json_response(
            200,
            json!({
                "model": "gpt-6-luna",
                "answers": [
                    { "type": "predicate", "name": "greeting", "probability": 0.99 },
                    { "type": "refusal", "name": "unsafe" },
                    { "type": "refusal", "name": "explained", "message": "I can't help with that." },
                ],
            }),
        )
    });

    let model = openai::OpenAi::from_env()
        .api_key("openai-key")
        .decision("gpt-6-luna");
    let response = client
        .decide(DecisionRequest::text(
            model,
            "hello",
            [
                DecisionQuestion::predicate("greeting", "Is this a greeting?"),
                DecisionQuestion::predicate("unsafe", "Something the model declines"),
                DecisionQuestion::predicate(
                    "explained",
                    "Something the model declines with a reason",
                ),
            ],
        ))
        .await
        .unwrap();

    assert_eq!(
        response.answers,
        vec![
            DecisionAnswer::Predicate {
                name: "greeting".into(),
                probability: 0.99,
            },
            DecisionAnswer::Error {
                name: "unsafe".into(),
                reason: DecisionErrorReason::Refusal,
                raw: None,
                message: None,
            },
            DecisionAnswer::Error {
                name: "explained".into(),
                reason: DecisionErrorReason::Refusal,
                raw: None,
                message: Some("I can't help with that.".into()),
            },
        ]
    );
}

#[tokio::test]
async fn rejects_audio_for_openai_decisions_before_network() {
    let model = openai::OpenAi::from_env()
        .api_key("openai-key")
        .decision("gpt-6-luna");
    let err = offline_client()
        .decide(DecisionRequest::new(
            model,
            [DecisionPart::media(MediaAsset::from_base64(
                "AAAA",
                "audio/wav",
            ))],
            [DecisionQuestion::predicate(
                "speech",
                "Is someone speaking?",
            )],
        ))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::Unsupported { .. }));
    assert!(err.message().contains("audio"));
}

#[tokio::test]
async fn decides_through_google_decisions_with_every_media_kind() {
    let client = mock_client(|req| {
        assert_eq!(req.url, "https://google.test/v1beta/decisions");
        assert_eq!(
            req.headers.get("x-goog-api-key").map(String::as_str),
            Some("google-key")
        );
        assert_eq!(
            parse_req_body(&req),
            json!({
                "labels": { "team": "support" },
                "model": "gemini-decision-1",
                "input": [
                    { "type": "text", "text": "Ticket:" },
                    { "type": "text", "text": "\n{\"ticket\":\"Please refund the duplicate charge.\"}" },
                    { "type": "image", "mime_type": "image/png", "resolution": "low", "data": "AQID" },
                    { "type": "audio", "mime_type": "audio/wav", "data": "AAAA" },
                    { "type": "video", "mime_type": "video/mp4", "resolution": "low", "uri": "https://assets.test/clip.mp4" },
                    { "type": "document", "mime_type": "application/pdf", "data": "JVBERi0=" },
                    { "type": "image", "mime_type": "image/png", "resolution": "low", "uri": "https://google.test/v1beta/files/abc" },
                ],
                "questions": {
                    "department": {
                        "type": "choice",
                        "instructions": "Which team should handle this?",
                        "criteria": { "billing": "Payments and refunds", "technical": "" },
                    },
                    "urgency": {
                        "type": "score",
                        "instructions": "How urgent is this?",
                        "criteria": ["Can wait", "Needs attention: Same day", "Blocking"],
                    },
                    "refund": {
                        "type": "noul",
                        "instructions": "Is the customer asking for a refund?",
                        "criteria": { "true_description": "They want money back.", "false_description": "Anything else." },
                    },
                },
            })
        );
        let mut answers = system_one_wire_answers();
        answers["refund"] = json!({ "type": "noul", "noul": 0.97, "confidence": 0.97 });
        json_response(
            200,
            json!({
                "answers": answers,
                "usage": {
                    "total_input_tokens": 147,
                    "input_tokens_by_modality": [{ "modality": "text", "tokens": 147 }],
                    "total_output_tokens": 0,
                    "total_tokens": 147,
                },
            }),
        )
    });

    let mut qs = unit_questions();
    qs[2] = DecisionQuestion::predicate_with_criteria(
        "refund",
        "Is the customer asking for a refund?",
        PredicateCriteria::new(Some("They want money back."), Some("Anything else.")),
    );

    let model = google::Google::from_env()
        .api_key("google-key")
        .base_url("https://google.test/v1beta")
        .decision("gemini-decision-1");

    let response = client
        .decide(
            DecisionRequest::new(
                model,
                [
                    DecisionPart::text("Ticket:"),
                    DecisionPart::json(json!({ "ticket": "Please refund the duplicate charge." })),
                    DecisionPart::media(png()),
                    DecisionPart::media(MediaAsset::from_base64("AAAA", "audio/wav")),
                    DecisionPart::media(
                        MediaAsset::from_url("https://assets.test/clip.mp4")
                            .media_type("video/mp4"),
                    ),
                    DecisionPart::media(MediaAsset::from_base64("JVBERi0=", "application/pdf")),
                    DecisionPart::media(
                        MediaAsset::from_provider_ref(
                            "google",
                            "https://google.test/v1beta/files/abc",
                        )
                        .media_type("image/png"),
                    ),
                ],
                qs,
            )
            .native(opencode_ai::providers::google::GoogleDecisionOptions {
                media_resolution: Some("low".into()),
            })
            .http(HttpOptions::default().body(json!({ "labels": { "team": "support" } }))),
        )
        .await
        .unwrap();

    assert_eq!(response.answers, expected_unit_answers());
    assert_eq!(
        response.usage,
        Some(Usage {
            input_tokens: Some(147),
            output_tokens: Some(0),
            total_tokens: Some(147),
            ..Default::default()
        })
    );
    assert_eq!(
        response.native.as_ref().unwrap()["google"]["usage"],
        json!({
            "total_input_tokens": 147,
            "input_tokens_by_modality": [{ "modality": "text", "tokens": 147 }],
            "total_output_tokens": 0,
            "total_tokens": 147,
        })
    );
}

#[tokio::test]
async fn sends_ultra_high_resolution_to_google_decisions_images_but_not_video() {
    let client = mock_client(|req| {
        assert_eq!(
            parse_req_body(&req)["input"],
            json!([
                { "type": "image", "mime_type": "image/png", "resolution": "ultra_high", "data": "AQID" },
                { "type": "video", "mime_type": "video/mp4", "uri": "https://assets.test/clip.mp4" },
            ])
        );
        json_response(
            200,
            json!({ "answers": { "match": { "type": "noul", "noul": 0.5, "confidence": 0.5 } } }),
        )
    });

    let model = google::Google::from_env()
        .api_key("google-key")
        .decision("gemini-decision-1");

    client
        .decide(
            DecisionRequest::new(
                model,
                [
                    DecisionPart::media(png()),
                    DecisionPart::media(
                        MediaAsset::from_url("https://assets.test/clip.mp4")
                            .media_type("video/mp4"),
                    ),
                ],
                [DecisionQuestion::predicate(
                    "match",
                    "Does the clip match the image?",
                )],
            )
            .native(opencode_ai::providers::google::GoogleDecisionOptions {
                media_resolution: Some("ultra_high".into()),
            }),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn reports_google_decisions_safety_blocks_as_content_policy_errors() {
    let client = mock_client(|_| {
        json_response(
            400,
            json!({
                "error": {
                    "code": "safety",
                    "message": "Request blocked due to safety violations (harmful content). Please modify your input and retry.",
                }
            }),
        )
    });

    let model = google::Google::from_env()
        .api_key("google-key")
        .decision("gemini-decision-1");
    let err = client
        .decide(DecisionRequest::text(
            model,
            "blocked",
            [DecisionQuestion::predicate("safe", "Is this safe?")],
        ))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::ContentFilter));
}

#[tokio::test]
async fn rejects_media_google_decisions_cannot_read_before_network() {
    let model = google::Google::from_env()
        .api_key("google-key")
        .decision("gemini-decision-1");
    let q = [DecisionQuestion::predicate("readable", "Is it readable?")];

    let csv = offline_client()
        .decide(DecisionRequest::new(
            model.clone(),
            [DecisionPart::media(MediaAsset::from_base64(
                "YSxi", "text/csv",
            ))],
            q.clone(),
        ))
        .await
        .unwrap_err();
    assert!(matches!(csv.reason(), AiErrorReason::Unsupported { .. }));

    let foreign_ref = offline_client()
        .decide(DecisionRequest::new(
            model.clone(),
            [DecisionPart::media(
                MediaAsset::from_provider_ref("openai", "file-abc").media_type("image/png"),
            )],
            q.clone(),
        ))
        .await
        .unwrap_err();
    assert!(matches!(
        foreign_ref.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));

    let http_url = offline_client()
        .decide(DecisionRequest::new(
            model,
            [DecisionPart::media(
                MediaAsset::from_url("http://assets.test/a.png").media_type("image/png"),
            )],
            q,
        ))
        .await
        .unwrap_err();
    assert!(matches!(
        http_url.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));
}

#[tokio::test]
async fn decides_through_vercel_ai_gateway_openai_decisions_endpoint() {
    let client = mock_client(|req| {
        assert_eq!(req.url, "https://gateway.test/v1/decisions");
        assert_eq!(
            req.headers.get("authorization").map(String::as_str),
            Some("Bearer gateway-key")
        );
        assert_eq!(
            parse_req_body(&req),
            json!({
                "model": "typesafe-ai/jev",
                "input": [{ "role": "user", "content": [{ "type": "input_text", "text": "refund" }] }],
                "questions": [{ "name": "refund", "type": "predicate", "instructions": "Is a refund requested?" }],
            })
        );
        json_response(
            200,
            json!({
                "model": "typesafe-ai/jev",
                "answers": [{ "type": "predicate", "name": "refund", "probability": 0.98 }],
                "usage": { "input_tokens": 10, "output_tokens": 0 },
            }),
        )
    });

    let model = vercel_ai_gateway::VercelAiGateway::from_env()
        .api_key("gateway-key")
        .base_url("https://gateway.test/v1/")
        .decision("typesafe-ai/jev");

    let response = client
        .decide(DecisionRequest::text(
            model,
            "refund",
            [DecisionQuestion::predicate(
                "refund",
                "Is a refund requested?",
            )],
        ))
        .await
        .unwrap();

    assert_eq!(
        response.answers,
        vec![DecisionAnswer::Predicate {
            name: "refund".into(),
            probability: 0.98,
        }]
    );
    assert_eq!(
        response.native.as_ref().unwrap()["vercel-ai-gateway"],
        serde_json::from_value::<Map<String, Value>>(json!({
            "model": "typesafe-ai/jev",
            "usage": { "input_tokens": 10, "output_tokens": 0 },
        }))
        .unwrap()
    );
}

#[tokio::test]
async fn sends_predicate_criteria_as_system_one_criteria() {
    let client = mock_client(|req| {
        assert_eq!(
            parse_req_body(&req)["questions"],
            json!({
                "defect": {
                    "type": "noul",
                    "instructions": "Is the customer reporting a product defect?",
                    "criteria": {
                        "true": "The product itself is broken or faulty.",
                        "false": "Preference, sizing, shipping, or pricing complaint.",
                    },
                },
            })
        );
        json_response(
            200,
            json!({ "model": "jev-latest", "answers": { "defect": { "type": "noul", "noul": 0.03 } } }),
        )
    });

    let model = typesafe_ai::TypesafeAi::from_env()
        .api_key("test")
        .decision("jev-latest");
    let response = client
        .decide(DecisionRequest::text(
            model,
            "I returned the sweater because I prefer green.",
            [defect_question()],
        ))
        .await
        .unwrap();
    assert_eq!(
        response.answers,
        vec![DecisionAnswer::Predicate {
            name: "defect".into(),
            probability: 0.03,
        }]
    );
}

#[tokio::test]
async fn appends_predicate_criteria_to_openai_decisions_instructions() {
    let client = mock_client(|req| {
        assert_eq!(
            parse_req_body(&req)["questions"],
            json!([
                {
                    "name": "defect",
                    "type": "predicate",
                    "instructions": "Is the customer reporting a product defect?\n\nTrue means: The product itself is broken or faulty.\nFalse means: Preference, sizing, shipping, or pricing complaint.",
                },
                {
                    "name": "only_true",
                    "type": "predicate",
                    "instructions": "Is the customer reporting a product defect?\n\nTrue means: The product is broken.",
                },
            ])
        );
        json_response(
            200,
            json!({
                "model": "gpt-6-luna",
                "answers": [
                    { "type": "predicate", "name": "defect", "probability": 0.03 },
                    { "type": "predicate", "name": "only_true", "probability": 0.04 },
                ],
            }),
        )
    });

    let model = openai::OpenAi::from_env()
        .api_key("openai-key")
        .decision("gpt-6-luna");
    client
        .decide(DecisionRequest::text(
            model,
            "I returned the sweater because I prefer green.",
            [
                defect_question(),
                DecisionQuestion::predicate_with_criteria(
                    "only_true",
                    "Is the customer reporting a product defect?",
                    PredicateCriteria::new(Some("The product is broken."), None::<&str>),
                ),
            ],
        ))
        .await
        .unwrap();
}

#[tokio::test]
async fn puts_media_in_clefs_top_level_lists_on_cloudflare_run() {
    let client = mock_client(|req| {
        assert_eq!(
            req.url,
            "https://api.cloudflare.com/client/v4/accounts/test-account/ai/run"
        );
        assert_eq!(
            parse_req_body(&req),
            json!({
                "model": "@cf/cloudflare/clef-omni",
                "input": {
                    "state": "Compare:",
                    "images": ["data:image/png;base64,AQID"],
                    "audio": ["data:audio/wav;base64,AAAA"],
                    "questions": { "red": { "type": "noul", "instructions": "Is the image mostly red?" } },
                },
            })
        );
        json_response(
            200,
            json!({ "result": { "model": "clef-omni", "answers": { "red": { "type": "noul", "noul": 0.9 } } } }),
        )
    });

    let model = cloudflare_workers_ai::CloudflareWorkersAi::from_config(
        CloudflareWorkersAiConfig::account("test-account"),
    )
    .api_key("cloudflare-key")
    .decision("@cf/cloudflare/clef-omni")
    .unwrap();

    let response = client
        .decide(DecisionRequest::new(
            model,
            [
                DecisionPart::text("Compare:"),
                DecisionPart::media(png()),
                DecisionPart::media(MediaAsset::from_base64("AAAA", "audio/wav")),
            ],
            [DecisionQuestion::predicate(
                "red",
                "Is the image mostly red?",
            )],
        ))
        .await
        .unwrap();

    assert_eq!(
        response.answers,
        vec![DecisionAnswer::Predicate {
            name: "red".into(),
            probability: 0.9,
        }]
    );
    assert_eq!(
        response.native.as_ref().unwrap()["cloudflare-workers-ai"]["model"],
        "clef-omni"
    );
}

#[tokio::test]
async fn surfaces_cloudflare_run_errors() {
    let client = mock_client(|_| {
        json_response(
            400,
            json!({
                "errors": [{
                    "message": "Model execution failed (User Input Error): Validation error at questions: At least one question is required",
                    "code": 7003,
                }],
                "success": false,
                "result": {},
                "messages": [],
            }),
        )
    });

    let model = cloudflare_workers_ai::CloudflareWorkersAi::from_config(
        CloudflareWorkersAiConfig::account("test-account"),
    )
    .api_key("cloudflare-key")
    .decision("@cf/cloudflare/clef")
    .unwrap();

    let err = client
        .decide(DecisionRequest::text(
            model,
            "refund",
            [DecisionQuestion::predicate(
                "refund",
                "Is a refund requested?",
            )],
        ))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
    assert!(err.message().contains("At least one question is required"));
}

#[tokio::test]
async fn fails_when_answer_picks_unoffered_choice() {
    let client = mock_client(|_| {
        json_response(
            200,
            json!({
                "model": "gpt-6-luna",
                "answers": [{
                    "type": "choice",
                    "name": "tone",
                    "choice": "angry",
                    "probabilities": [{ "value": "angry", "probability": 1 }],
                    "confidence": 1,
                }],
            }),
        )
    });

    let model = openai::OpenAi::from_env()
        .api_key("openai-key")
        .decision("gpt-6-luna");
    let err = client
        .decide(DecisionRequest::text(
            model,
            "refund",
            [DecisionQuestion::choice(
                "tone",
                "Tone?",
                [ChoiceOption::new("calm")],
            )],
        ))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
}

#[tokio::test]
async fn fails_when_system_one_leaves_question_unanswered() {
    let client = mock_client(|_| {
        json_response(
            200,
            json!({ "model": "jev-1.14.0", "answers": { "refund": { "type": "noul", "noul": 0.9 } } }),
        )
    });

    let model = typesafe_ai::TypesafeAi::from_env()
        .api_key("test")
        .decision("jev-latest");
    let err = client
        .decide(DecisionRequest::text(
            model,
            "refund",
            [
                DecisionQuestion::predicate("refund", "Refund?"),
                DecisionQuestion::predicate("angry", "Angry?"),
            ],
        ))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
}

#[tokio::test]
async fn rejects_duplicate_question_names_and_empty_questions_before_network() {
    let model = typesafe_ai::TypesafeAi::from_env()
        .api_key("test")
        .decision("jev-latest");
    let dup = offline_client()
        .decide(DecisionRequest::text(
            model.clone(),
            "hello",
            [
                DecisionQuestion::predicate("same", "One?"),
                DecisionQuestion::predicate("same", "Two?"),
            ],
        ))
        .await
        .unwrap_err();
    assert!(matches!(dup.reason(), AiErrorReason::InvalidRequest { .. }));

    let empty = offline_client()
        .decide(DecisionRequest::text(
            model,
            "hello",
            Vec::<DecisionQuestion>::new(),
        ))
        .await
        .unwrap_err();
    assert!(matches!(
        empty.reason(),
        AiErrorReason::InvalidRequest { .. }
    ));
}

// ---------------------------------------------------------------------------
// Additional edge cases: provider modules, gateway headers, score bounds, fake-clock timeout
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sends_cloudflare_ai_gateway_headers() {
    let client = mock_client(|req| {
        assert_eq!(
            req.headers.get("cf-aig-gateway-id").map(String::as_str),
            Some("prod-gw")
        );
        assert_eq!(
            req.headers.get("cf-aig-cache-ttl").map(String::as_str),
            Some("60")
        );
        assert_eq!(
            req.headers.get("cf-aig-skip-cache").map(String::as_str),
            Some("true")
        );
        assert_eq!(
            req.headers.get("cf-aig-collect-log").map(String::as_str),
            Some("false")
        );
        assert_eq!(
            req.headers.get("cf-aig-cache-key").map(String::as_str),
            Some("k1")
        );
        assert_eq!(
            req.headers.get("cf-aig-metadata").map(String::as_str),
            Some("{\"env\":\"test\"}")
        );
        json_response(
            200,
            json!({ "result": { "model": "jev", "answers": { "ok": { "type": "noul", "noul": 0.5 } } } }),
        )
    });

    let gw_model = cloudflare_ai_gateway::CloudflareAiGateway::from_config(
        CloudflareAiGatewayConfig::account("acct")
            .gateway_id("prod-gw")
            .gateway_api_key("tok")
            .cache_ttl(60)
            .cache_key("k1")
            .skip_cache(true)
            .collect_log(false)
            .metadata(json!({ "env": "test" })),
    )
    .decision("typesafe/jev")
    .unwrap();

    client
        .decide(DecisionRequest::text(
            gw_model,
            "hi",
            [DecisionQuestion::predicate("ok", "OK?")],
        ))
        .await
        .unwrap();
}

#[test]
fn rejects_non_ai_v1_cloudflare_base_url() {
    assert!(matches!(
        cloudflare_workers_ai::CloudflareWorkersAi::from_config(
            CloudflareWorkersAiConfig::base_url("https://example.com/custom")
        )
        .decision_with("@cf/cloudflare/clef", ModelDefinition::default())
        .unwrap_err()
        .reason(),
        AiErrorReason::ProviderConfiguration { .. }
    ));
}

#[tokio::test]
async fn rejects_out_of_bounds_score_answer() {
    let client = mock_client(|_| {
        json_response(
            200,
            json!({
                "model": "gpt-6-luna",
                "answers": [{
                    "type": "score",
                    "name": "s",
                    "score": 5.0,
                    "probabilities": [
                        { "value": 0, "label": "Low", "probability": 0.5 },
                        { "value": 1, "label": "High", "probability": 0.5 },
                    ],
                    "confidence": 0.5,
                }],
            }),
        )
    });
    let err = client
        .decide(DecisionRequest::text(
            openai::OpenAi::from_env()
                .api_key("k")
                .decision("gpt-6-luna"),
            "hi",
            [DecisionQuestion::score(
                "s",
                "Score?",
                [ScoreLevel::new("Low"), ScoreLevel::new("High")],
            )],
        ))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
}

#[tokio::test]
async fn does_not_pass_call_middleware_to_third_party_media_downloads() {
    let client = mock_client(|req| {
        if req.method == "GET" {
            assert_eq!(req.url, "https://assets.test/image.png");
            assert!(
                !req.headers.contains_key("x-provider-secret"),
                "call middleware must not attach provider headers to third-party media GETs"
            );
            return raw_response(200, "image/png", vec![1, 2, 3]);
        }
        assert_eq!(
            req.headers.get("x-provider-secret").map(String::as_str),
            Some("secret-token")
        );
        json_response(
            200,
            json!({ "model": "jev", "answers": { "red": { "type": "noul", "noul": 0.9 } } }),
        )
    });

    let model = openrouter::OpenRouter::from_env()
        .api_key("or-key")
        .base_url("https://openrouter.test/api/v1")
        .decision("cloudflare/clef-omni");

    let opts = opencode_ai::RunOptions::new().middleware(opencode_ai::middleware_fn(
        |mut req, next| async move {
            req.set_header("x-provider-secret", "secret-token");
            next.run(req).await
        },
    ));

    client
        .decide(DecisionRequest::new(
            model,
            [DecisionPart::media(
                MediaAsset::from_url("https://assets.test/image.png").media_type("image/png"),
            )],
            [DecisionQuestion::predicate("red", "Is it red?")],
        ))
        .run_options(opts)
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn enforces_fake_clock_headers_timeout_on_decide() {
    struct HangingTransport;
    impl Transport for HangingTransport {
        fn send(&self, _req: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
            Box::pin(async {
                futures_util::future::pending::<()>().await;
                unreachable!()
            })
        }
    }
    let hanging = Client::builder()
        .transport(Arc::new(HangingTransport))
        .build()
        .unwrap();
    let err = hanging
        .decide(
            DecisionRequest::text(
                openai::OpenAi::from_env()
                    .api_key("k")
                    .decision("gpt-6-luna"),
                "hi",
                [DecisionQuestion::predicate("ok", "OK?")],
            )
            .http(HttpOptions::default().timeout(TimeoutOptions {
                headers: Some(Timeout::Duration(Duration::from_millis(25))),
                ..Default::default()
            })),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err.reason(),
        AiErrorReason::Timeout {
            scope: Some(TimeoutScope::Headers),
            ..
        }
    ));
}
