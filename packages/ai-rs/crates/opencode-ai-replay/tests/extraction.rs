//! Cross-language conformance and unit tests for experimental extraction.
//!
//! Replays the TS extraction cassette IN PLACE from `packages/ai/test/fixtures/recordings/`
//! and ports every test case from `packages/ai/test/extraction.test.ts` and
//! `packages/ai/test/provider/extraction.recorded.test.ts`.

#![cfg(feature = "experimental")]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use opencode_ai::error::TimeoutScope;
use opencode_ai::experimental::{
    CloudflareExtractionSettings, ExtractionAnswer, ExtractionField, ExtractionListItem,
    ExtractionRequest, NumberOrDate, cloudflare_workers_ai_extraction_model,
};
use opencode_ai::transport::{BoxFuture, HttpRequest, HttpResponse, Transport, TransportError};
use opencode_ai::{AiErrorReason, Client, HttpOptions, Timeout, TimeoutOptions};
use opencode_ai_replay::{CassetteTransport, RedactOptions, ReplayOptions};
use regex::Regex;
use serde_json::{Map, Value, json};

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
            "an invalid extraction request reached the network: {}",
            req.url
        )
    })
}

fn json_response(status: u16, body: Value) -> Result<HttpResponse, TransportError> {
    let bytes = Bytes::from(serde_json::to_vec(&body).unwrap());
    let mut headers = BTreeMap::new();
    headers.insert("content-type".into(), "application/json".into());
    Ok(HttpResponse::new(
        status,
        headers,
        Box::pin(futures_util::stream::iter(vec![Ok(bytes)])),
    ))
}

fn parse_req_body(req: &HttpRequest) -> Value {
    let bytes = req.body.as_ref().expect("request body present");
    serde_json::from_slice(bytes).expect("valid JSON request body")
}

// ---------------------------------------------------------------------------
// Recorded cassette conformance test (1 / 1)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn replays_cloudflare_workers_ai_extraction_invoice_fields() {
    let transport = CassetteTransport::load(
        "cloudflare-workers-ai-extraction/extracts-invoice-fields",
        cloudflare_replay_options(),
    )
    .expect("cassette loads");
    let client = Client::builder()
        .transport(Arc::new(transport.clone()))
        .build()
        .unwrap();

    let model = cloudflare_workers_ai_extraction_model(
        "@cf/cloudflare/clairic",
        CloudflareExtractionSettings::account("fixture-account").api_key("fixture"),
    )
    .unwrap();

    let response = client.extract(ExtractionRequest::new(
            model,
            "Invoice INV-2291 from Northwind Supply, issued 2026-09-02, net 30. 4 pallets at $250.00 each, shipping $80.00. Contact: Dana Ruiz, Priya Shah.",
            [
                ("invoiceNumber", ExtractionField::text()),
                (
                    "dueDate",
                    ExtractionField::date().instructions("Issue date plus the net payment days"),
                ),
                (
                    "total",
                    ExtractionField::number()
                        .extra("decimals", 2)
                        .extra("unit", "USD")
                        .instructions("Amount due including shipping"),
                ),
                ("contacts", ExtractionField::list("text")),
                (
                    "poNumber",
                    ExtractionField::text().instructions("Purchase order number"),
                ),
            ],
        ))
        .await
        .unwrap();

    let inv = response.answers["invoiceNumber"].as_text().unwrap();
    assert_eq!(inv.value.as_deref(), Some("INV-2291"));
    assert_eq!(inv.span, Some([8, 16]));

    let due = response.answers["dueDate"].as_text().unwrap();
    assert_eq!(due.value.as_deref(), Some("2026-10-02"));

    let total = response.answers["total"].as_number().unwrap();
    assert_eq!(total.value, Some(1080.0));

    let contacts = response.answers["contacts"].as_list().unwrap();
    assert_eq!(
        contacts.value,
        Some(vec![
            ExtractionListItem::String("Dana Ruiz".into()),
            ExtractionListItem::String("Priya Shah".into()),
        ])
    );

    let po = response.answers["poNumber"].as_text().unwrap();
    assert!(po.value.is_none());
    assert!(po.null_probability.unwrap_or(0.0) > 0.5);

    assert!(
        response
            .usage
            .as_ref()
            .and_then(|u| u.input_tokens)
            .unwrap_or(0)
            > 0
    );
    transport.assert_exhausted();
}

// ---------------------------------------------------------------------------
// Ported unit tests from packages/ai/test/extraction.test.ts
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sends_clairic_fields_and_decodes_typed_answers() {
    let client = mock_client(|req| {
        assert_eq!(
            req.url,
            "https://api.cloudflare.com/client/v4/accounts/test-account/ai/run/@cf/cloudflare/clairic"
        );
        assert_eq!(
            req.headers.get("authorization").map(String::as_str),
            Some("Bearer cloudflare-key")
        );
        assert_eq!(
            parse_req_body(&req),
            json!({
                "options": { "include_quantiles": true },
                "model": "@cf/cloudflare/clairic",
                "state": "Invoice INV-7 issued March 2, net 30, total $1,080.00. Contacts: Dana, Priya.",
                "fields": {
                    "invoice": { "type": "text", "null_threshold": 0.8 },
                    "total": { "type": "number", "decimals": 2, "unit": "USD" },
                    "due": { "type": "date", "instructions": "Issue date plus net days" },
                    "contacts": { "type": "list", "items": "text" },
                    "payDays": { "type": "estimate", "min": 0, "max": 120, "step": 1 },
                    "sales": { "type": "forecast", "min": 0, "max": 500, "horizon": 2, "interval": "month" },
                },
                "reference_date": "2026-01-01",
            })
        );
        json_response(
            200,
            json!({
                "result": {
                    "model": "clairic",
                    "answers": {
                        "invoice": {
                            "type": "text",
                            "p_null": 0.01,
                            "span": [8, 13],
                            "guess": "INV-7",
                            "confidence": 0.99,
                            "value": "INV-7",
                        },
                        "total": { "type": "number", "p_null": 0.6, "guess": 1080, "confidence": 0.9, "value": null },
                        "due": { "type": "date", "p_null": 0, "confidence": 1, "value": "2026-04-01" },
                        "contacts": {
                            "type": "list",
                            "value": ["Dana", "Priya"],
                            "spans": [[67, 71], [73, 78]],
                            "confidence": 0.98,
                        },
                        "payDays": {
                            "type": "estimate",
                            "value": 30,
                            "mean": 29.5,
                            "median": 30,
                            "p10": 21,
                            "p90": 38,
                            "p_below": 0.001,
                            "p_above": 0.002,
                            "quantiles": [20, 30, 40],
                        },
                        "sales": {
                            "type": "forecast",
                            "value": [140, 148],
                            "median": [141, 148],
                            "p10": [130, 131],
                            "p90": [151, 165],
                            "steps": [
                                { "value": 140, "mean": 140, "median": 141, "p10": 130, "p90": 151 },
                                { "value": 148, "mean": 148, "median": 148, "p10": 131, "p90": 165 },
                            ],
                        },
                    },
                    "truncated": false,
                    "usage": {
                        "state_tokens": 61,
                        "image_tokens": 0,
                        "schema_tokens": 472,
                        "input_tokens": 655,
                        "output_tokens": 0,
                        "passes": 3,
                    },
                },
                "success": true,
                "errors": [],
                "messages": [],
            }),
        )
    });

    let model = cloudflare_workers_ai_extraction_model(
        "@cf/cloudflare/clairic",
        CloudflareExtractionSettings::account("test-account").api_key("cloudflare-key"),
    )
    .unwrap();

    let response = client
        .extract(
            ExtractionRequest::new(
                model,
                "Invoice INV-7 issued March 2, net 30, total $1,080.00. Contacts: Dana, Priya.",
                [
                    ("invoice", ExtractionField::text().null_threshold(0.8)),
                    (
                        "total",
                        ExtractionField::number()
                            .extra("decimals", 2)
                            .extra("unit", "USD"),
                    ),
                    (
                        "due",
                        ExtractionField::date().instructions("Issue date plus net days"),
                    ),
                    ("contacts", ExtractionField::list("text")),
                    (
                        "payDays",
                        ExtractionField::estimate()
                            .extra("min", 0)
                            .extra("max", 120)
                            .extra("step", 1),
                    ),
                    (
                        "sales",
                        ExtractionField::forecast()
                            .extra("min", 0)
                            .extra("max", 500)
                            .extra("horizon", 2)
                            .extra("interval", "month"),
                    ),
                ],
            )
            .reference_date("2026-01-01")
            .http(HttpOptions::default().body(json!({ "options": { "include_quantiles": true } }))),
        )
        .await
        .unwrap();

    let ExtractionAnswer::Text(invoice) = &response.answers["invoice"] else {
        panic!("expected text answer for invoice");
    };
    assert_eq!(invoice.value.as_deref(), Some("INV-7"));
    assert_eq!(invoice.guess.as_deref(), Some("INV-7"));
    assert_eq!(invoice.null_probability, Some(0.01));
    assert_eq!(invoice.confidence, Some(0.99));
    assert_eq!(invoice.span, Some([8, 13]));

    let ExtractionAnswer::Number(total) = &response.answers["total"] else {
        panic!("expected number answer for total");
    };
    assert_eq!(total.value, None);
    assert_eq!(total.guess, Some(1080.0));
    assert_eq!(total.null_probability, Some(0.6));
    assert_eq!(total.confidence, Some(0.9));
    assert_eq!(total.span, None);

    let ExtractionAnswer::Text(due) = &response.answers["due"] else {
        panic!("expected text answer for due");
    };
    assert_eq!(due.value.as_deref(), Some("2026-04-01"));
    assert_eq!(due.guess, None);
    assert_eq!(due.null_probability, Some(0.0));
    assert_eq!(due.confidence, Some(1.0));
    assert_eq!(due.span, None);

    let ExtractionAnswer::List(contacts) = &response.answers["contacts"] else {
        panic!("expected list answer for contacts");
    };
    assert_eq!(
        contacts.value,
        Some(vec![
            ExtractionListItem::String("Dana".into()),
            ExtractionListItem::String("Priya".into()),
        ])
    );
    assert_eq!(contacts.spans, Some(vec![[67, 71], [73, 78]]));
    assert_eq!(contacts.confidence, Some(0.98));

    let ExtractionAnswer::Estimate(pay_days) = &response.answers["payDays"] else {
        panic!("expected estimate answer for payDays");
    };
    assert_eq!(pay_days.value, NumberOrDate::Number(30.0));
    assert_eq!(pay_days.mean, Some(NumberOrDate::Number(29.5)));
    assert_eq!(pay_days.median, NumberOrDate::Number(30.0));
    assert_eq!(pay_days.p10, NumberOrDate::Number(21.0));
    assert_eq!(pay_days.p90, NumberOrDate::Number(38.0));
    assert_eq!(pay_days.below_probability, Some(0.001));
    assert_eq!(pay_days.above_probability, Some(0.002));
    assert_eq!(
        pay_days.quantiles,
        Some(vec![
            NumberOrDate::Number(20.0),
            NumberOrDate::Number(30.0),
            NumberOrDate::Number(40.0),
        ])
    );

    let ExtractionAnswer::Forecast(sales) = &response.answers["sales"] else {
        panic!("expected forecast answer for sales");
    };
    assert_eq!(
        sales.value,
        vec![NumberOrDate::Number(140.0), NumberOrDate::Number(148.0)]
    );
    assert_eq!(sales.steps.len(), 2);
    assert_eq!(sales.steps[0].value, NumberOrDate::Number(140.0));
    assert_eq!(sales.steps[0].mean, Some(NumberOrDate::Number(140.0)));
    assert_eq!(sales.steps[0].median, NumberOrDate::Number(141.0));
    assert_eq!(sales.steps[0].p10, NumberOrDate::Number(130.0));
    assert_eq!(sales.steps[0].p90, NumberOrDate::Number(151.0));
    assert_eq!(sales.steps[0].below_probability, None);
    assert_eq!(sales.steps[0].above_probability, None);
    assert_eq!(sales.steps[0].quantiles, None);
    assert_eq!(sales.steps[1].value, NumberOrDate::Number(148.0));
    assert_eq!(sales.steps[1].mean, Some(NumberOrDate::Number(148.0)));
    assert_eq!(sales.steps[1].median, NumberOrDate::Number(148.0));
    assert_eq!(sales.steps[1].p10, NumberOrDate::Number(131.0));
    assert_eq!(sales.steps[1].p90, NumberOrDate::Number(165.0));
    assert_eq!(sales.steps[1].below_probability, None);
    assert_eq!(sales.steps[1].above_probability, None);
    assert_eq!(sales.steps[1].quantiles, None);

    let usage = response.usage.as_ref().unwrap();
    assert_eq!(usage.input_tokens, Some(655));
    assert_eq!(
        usage.native.as_ref().unwrap()["cloudflare-workers-ai"]["passes"],
        3
    );
    assert_eq!(
        response.native.as_ref().unwrap()["cloudflare-workers-ai"],
        serde_json::from_value::<Map<String, Value>>(json!({
            "model": "clairic",
            "truncated": false,
        }))
        .unwrap()
    );
}

#[tokio::test]
async fn passes_unknown_field_types_through_and_drops_extra_answers() {
    let client = mock_client(|req| {
        let body = parse_req_body(&req);
        assert_eq!(
            body["fields"]["money"],
            json!({ "type": "currency", "codes": ["EUR"] })
        );
        // NULs are sent as spaces, so answer spans still index the caller's input.
        assert_eq!(body["state"], "Ship by May 20 in EUR.");
        json_response(
            200,
            json!({
                "result": {
                    "model": "clairic",
                    "answers": {
                        "ship": { "type": "date", "value": "2026-05-20", "confidence": 0.97, "calendar": "gregorian" },
                        "money": { "type": "currency", "value": "EUR", "p_null": 0 },
                        "extra": { "type": "hologram", "value": { "x": 1 } },
                    },
                    "future_flag": true,
                },
            }),
        )
    });

    let model = cloudflare_workers_ai_extraction_model(
        "@cf/cloudflare/clairic",
        CloudflareExtractionSettings::account("test-account").api_key("cloudflare-key"),
    )
    .unwrap();

    let response = client
        .extract(ExtractionRequest::new(
            model,
            "Ship by May 20\0in EUR.",
            [
                ("ship", ExtractionField::date()),
                (
                    "money",
                    ExtractionField::new("currency").extra("codes", json!(["EUR"])),
                ),
            ],
        ))
        .await
        .unwrap();

    assert_eq!(response.answers.len(), 2);
    assert!(!response.answers.contains_key("extra"));
    let ExtractionAnswer::Text(ship) = &response.answers["ship"] else {
        panic!("expected text answer for ship");
    };
    assert_eq!(ship.value.as_deref(), Some("2026-05-20"));
    assert_eq!(ship.guess, None);
    assert_eq!(ship.null_probability, None);
    assert_eq!(ship.confidence, Some(0.97));
    assert_eq!(ship.span, None);
    assert_eq!(
        response.answers["money"],
        ExtractionAnswer::Custom(
            serde_json::from_value(json!({ "type": "currency", "value": "EUR", "p_null": 0 }))
                .unwrap()
        )
    );
}

#[tokio::test]
async fn fails_when_requested_field_has_no_answer() {
    let client = mock_client(|_| {
        json_response(
            200,
            json!({ "result": { "model": "clairic", "answers": {}, "usage": { "input_tokens": 1 } } }),
        )
    });
    let model = cloudflare_workers_ai_extraction_model(
        "@cf/cloudflare/clairic",
        CloudflareExtractionSettings::account("test-account").api_key("cloudflare-key"),
    )
    .unwrap();
    let err = client
        .extract(ExtractionRequest::new(
            model,
            "Nothing here.",
            [("total", ExtractionField::number())],
        ))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
}

#[tokio::test]
async fn fails_when_answer_value_does_not_match_field() {
    let client = mock_client(|_| {
        json_response(
            200,
            json!({ "result": { "model": "clairic", "answers": { "total": { "type": "number", "value": "lots" } } } }),
        )
    });
    let model = cloudflare_workers_ai_extraction_model(
        "@cf/cloudflare/clairic",
        CloudflareExtractionSettings::account("test-account").api_key("cloudflare-key"),
    )
    .unwrap();
    let err = client
        .extract(ExtractionRequest::new(
            model,
            "Total: lots.",
            [("total", ExtractionField::number())],
        ))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
}

#[tokio::test]
async fn rejects_empty_field_map_before_network() {
    let model = cloudflare_workers_ai_extraction_model(
        "@cf/cloudflare/clairic",
        CloudflareExtractionSettings::account("test-account").api_key("cloudflare-key"),
    )
    .unwrap();
    let err = offline_client()
        .extract(ExtractionRequest::new(
            model,
            "x",
            Vec::<(&str, ExtractionField)>::new(),
        ))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
}

#[test]
fn derives_cloudflare_extraction_run_url_from_ai_v1_base_url() {
    let derived = cloudflare_workers_ai_extraction_model(
        "@cf/cloudflare/clairic",
        CloudflareExtractionSettings::base_url("https://proxy.cf.test/client/v4/accounts/a1/ai/v1")
            .api_key("k"),
    )
    .unwrap();
    assert_eq!(
        derived.base_url(),
        Some("https://proxy.cf.test/client/v4/accounts/a1/ai/run")
    );
}

#[test]
fn rejects_non_ai_v1_extraction_base_url() {
    assert!(matches!(
        cloudflare_workers_ai_extraction_model(
            "@cf/cloudflare/clairic",
            CloudflareExtractionSettings::base_url("https://proxy.cf.test/other")
        )
        .unwrap_err()
        .reason(),
        AiErrorReason::ProviderConfiguration { .. }
    ));
}

#[tokio::test(start_paused = true)]
async fn enforces_fake_clock_headers_timeout_on_extract() {
    struct HangingTransport;
    impl Transport for HangingTransport {
        fn send(&self, _req: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
            Box::pin(async {
                futures_util::future::pending::<()>().await;
                unreachable!()
            })
        }
    }
    let model = cloudflare_workers_ai_extraction_model(
        "@cf/cloudflare/clairic",
        CloudflareExtractionSettings::account("test-account").api_key("k"),
    )
    .unwrap();
    let hanging = Client::builder()
        .transport(Arc::new(HangingTransport))
        .build()
        .unwrap();
    let err = hanging
        .extract(
            ExtractionRequest::new(model, "text", [("x", ExtractionField::text())]).http(
                HttpOptions::default().timeout(
                    TimeoutOptions::new().headers(Timeout::Duration(Duration::from_millis(25))),
                ),
            ),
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
