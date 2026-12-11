use std::collections::BTreeMap;

use opencode_ai::transport::ws_trait::{WebSocketConnector, WebSocketFrame, WebSocketHandshake};
use opencode_ai_replay::{
    CassetteWebSocketConnector, REDACTED, RedactOptions, Redactor, RequestSnapshot, WsDirection,
    default_matcher, fixtures_dir, load_cassette, request_diff,
};
use serde_json::json;

#[test]
fn redacts_url_headers_and_json_body_matching_http_recorder() {
    let redactor = Redactor::new(RedactOptions {
        allow_request_headers: vec!["anthropic-version".into()],
        ..RedactOptions::default()
    });

    let mut headers = BTreeMap::new();
    headers.insert(
        "Authorization".into(),
        "Bearer sk-live-1234567890123456789012345".into(),
    );
    headers.insert("Content-Type".into(), "application/json".into());
    headers.insert("Anthropic-Version".into(), "2023-06-01".into());
    headers.insert("X-Random-Ignored".into(), "drop-me".into());

    let snap = RequestSnapshot {
        method: "POST".into(),
        url: "https://user:pass@api.example.com/v1/test?key=AIzaSySecret&alt=sse".into(),
        headers,
        body: json!({ "model": "gpt-5", "nested": { "api_key": "secret-val", "keep": 1 } })
            .to_string(),
    };

    let out = redactor.redact_request(&snap);
    assert!(out.url.contains("alt=sse"));
    assert!(!out.url.contains("AIzaSySecret"));
    assert!(!out.url.contains("user:pass"));
    assert_eq!(out.headers.len(), 2);
    assert_eq!(
        out.headers.get("content-type").map(String::as_str),
        Some("application/json")
    );
    assert_eq!(
        out.headers.get("anthropic-version").map(String::as_str),
        Some("2023-06-01")
    );

    let body: serde_json::Value = serde_json::from_str(&out.body).unwrap();
    assert_eq!(body["nested"]["api_key"], REDACTED);
    assert_eq!(body["nested"]["keep"], 1);
}

#[test]
fn canonical_matcher_ignores_key_order_and_js_float_int_differences() {
    let mut headers = BTreeMap::new();
    headers.insert("content-type".into(), "application/json".into());

    let recorded = RequestSnapshot {
        method: "POST".into(),
        url: "https://api.example.com/v1/chat/completions".into(),
        headers: headers.clone(),
        body: r#"{"model":"m","temperature":0,"stream":true,"nested":{"a":1,"b":2}}"#.into(),
    };
    let incoming = RequestSnapshot {
        method: "POST".into(),
        url: "https://api.example.com/v1/chat/completions".into(),
        headers,
        body: r#"{"nested":{"b":2.0,"a":1},"stream":true,"temperature":0.0,"model":"m"}"#.into(),
    };
    assert!(default_matcher(&incoming, &recorded));
}

#[test]
fn diff_redacts_secret_values_and_reports_json_paths() {
    let expected = RequestSnapshot {
        method: "POST".into(),
        url: "https://api.example.com/v1".into(),
        headers: BTreeMap::new(),
        body: r#"{"model":"gpt-5","max_tokens":10}"#.into(),
    };
    let received = RequestSnapshot {
        method: "POST".into(),
        url: "https://api.example.com/v1".into(),
        headers: BTreeMap::new(),
        body: r#"{"model":"sk-proj-abcdefghijklmnopqrstuvwxyz1234","max_tokens":20}"#.into(),
    };
    let diff = request_diff(&expected, &received).join("\n");
    assert!(diff.contains("$.max_tokens"));
    assert!(diff.contains("$.model"));
    assert!(!diff.contains("sk-proj-abcdefghijklmnopqrstuvwxyz1234"));
    assert!(diff.contains(REDACTED));
}

#[tokio::test]
async fn replays_real_openai_responses_websocket_cassettes_in_place() {
    let cassettes = [
        "openai-responses-websocket/continues-a-tool-call-over-one-socket",
        "openai-responses-websocket/reconstructs-full-context-after-reconnect",
        "openai-responses-websocket/recovers-from-explicit-continuation-rejection",
    ];
    let dir = fixtures_dir();

    for name in cassettes {
        let raw = load_cassette(&dir, name).unwrap();
        let connector =
            CassetteWebSocketConnector::load(name, None, RedactOptions::default()).unwrap();
        assert!(
            connector.connection_count() >= 1,
            "{name} should have WS connections"
        );

        // Replay each recorded WS interaction in sequence order and verify client/server framing + close exhaustion.
        let mut ws_interactions: Vec<_> = raw
            .interactions
            .into_iter()
            .filter_map(|ix| match ix {
                opencode_ai_replay::Interaction::Websocket(ws) if ws.connection.is_some() => {
                    Some(ws)
                }
                _ => None,
            })
            .collect();
        ws_interactions.sort_by_key(|ws| ws.connection.as_ref().unwrap().sequence);

        for ix in ws_interactions {
            let conn = ix.connection.unwrap();
            let mut hs = WebSocketHandshake::new(&conn.url);
            hs.protocols = conn.protocols.clone();
            let mut ch = connector.connect("test-session", hs).await.unwrap();

            for event in &ix.events {
                match event.direction() {
                    WsDirection::Client => {
                        if let opencode_ai_replay::WebSocketEvent::Text { body, .. } = event {
                            // Re-parse & re-serialize to verify canonical JSON matching on client frames.
                            let val: serde_json::Value = serde_json::from_str(body).unwrap();
                            ch.send(WebSocketFrame::Text(val.to_string()))
                                .await
                                .unwrap();
                        }
                    }
                    WsDirection::Server => {
                        let frame = ch.recv().await.unwrap().expect("expected server frame");
                        assert!(matches!(frame, WebSocketFrame::Text(_)));
                    }
                }
            }
            assert!(ch.recv().await.unwrap().is_none());
            ch.close().await.unwrap();
        }
        connector.assert_exhausted();
    }
}
