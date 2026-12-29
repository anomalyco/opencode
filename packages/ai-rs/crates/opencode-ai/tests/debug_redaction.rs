//! Regression tests for secret redaction in `Debug` output.

use std::collections::BTreeMap;

use opencode_ai::error::HttpContext;
use opencode_ai::schema::media::MediaAsset;
use opencode_ai::schema::options::HttpOptions;
use opencode_ai::transport::{HttpRequest, HttpResponse, WebSocketHandshake};

#[cfg(feature = "openai")]
#[test]
fn compiled_request_debug_does_not_print_the_api_key() {
    use opencode_ai::providers::OpenAi;
    use opencode_ai::{Client, TextRequest};

    let model = OpenAi::builder()
        .api_key("sk-live-SECRET123")
        .build()
        .model("gpt-5.4");
    let compiled = Client::default()
        .compile_request(&TextRequest::prompt(model, "hi"))
        .expect("compiles");
    let debug = format!("{compiled:?}");
    assert!(
        !debug.contains("SECRET123"),
        "Debug leaked the key: {debug}"
    );
    assert!(
        debug.contains("<redacted>"),
        "Debug should show <redacted>: {debug}"
    );
}

#[test]
fn http_request_debug_redacts_sensitive_headers_and_query_keys() {
    let mut req = HttpRequest::new(
        "POST",
        "https://user:PASS456@generativelanguage.googleapis.com/v1beta/models?key=AIzaSECRET789&alt=sse",
    );
    req.set_header("authorization", "Bearer sk-auth-SECRET");
    req.set_header("x-api-key", "ant-SECRET");
    req.set_header("x-goog-api-key", "goog-SECRET");
    req.set_header("api-key", "az-SECRET");
    req.set_header("xi-api-key", "xi-SECRET");
    req.set_header("cf-aig-authorization", "Bearer cf-SECRET");
    req.set_header("proxy-authorization", "Basic proxy-SECRET");
    req.set_header("cookie", "session=cookie-SECRET");
    req.set_header("x-amz-security-token", "aws-SECRET");
    req.set_header("content-type", "application/json");
    req.set_header("x-ratelimit-remaining-tokens", "42000");

    let debug = format!("{req:?}");
    for needle in [
        "PASS456",
        "AIzaSECRET789",
        "sk-auth-SECRET",
        "ant-SECRET",
        "goog-SECRET",
        "az-SECRET",
        "xi-SECRET",
        "cf-SECRET",
        "proxy-SECRET",
        "cookie-SECRET",
        "aws-SECRET",
    ] {
        assert!(
            !debug.contains(needle),
            "HttpRequest Debug leaked {needle}: {debug}"
        );
    }
    assert!(
        debug.contains("alt=sse"),
        "non-sensitive query param lost: {debug}"
    );
    assert!(
        debug.contains("application/json"),
        "non-sensitive header lost: {debug}"
    );
    assert!(
        debug.contains("42000"),
        "non-sensitive token rate-limit header redacted: {debug}"
    );
}

#[test]
fn websocket_handshake_debug_redacts_headers_and_query_keys() {
    let mut hs = WebSocketHandshake::new("wss://api.example.com/v1/responses?api_key=ws-SECRET1");
    hs.set_header("authorization", "Bearer ws-SECRET2");
    hs.set_header("x-api-key", "ws-SECRET3");
    hs.set_header("openai-beta", "responses=v1");

    let debug = format!("{hs:?}");
    for needle in ["ws-SECRET1", "ws-SECRET2", "ws-SECRET3"] {
        assert!(
            !debug.contains(needle),
            "WebSocketHandshake Debug leaked {needle}: {debug}"
        );
    }
    assert!(
        debug.contains("responses=v1"),
        "non-sensitive header lost: {debug}"
    );
}

#[test]
fn http_context_response_and_media_url_debug_redact_secrets() {
    let mut headers = BTreeMap::new();
    headers.insert("set-cookie".into(), "sid=cookie-SECRET".into());
    headers.insert("x-request-id".into(), "req-999".into());

    let ctx = HttpContext {
        url: "https://api.example.com/v1?key=ctx-SECRET&alt=sse".into(),
        status: 401,
        headers: headers.clone(),
    };
    let ctx_debug = format!("{ctx:?}");
    assert!(!ctx_debug.contains("ctx-SECRET"), "{ctx_debug}");
    assert!(!ctx_debug.contains("cookie-SECRET"), "{ctx_debug}");
    assert!(ctx_debug.contains("req-999"), "{ctx_debug}");

    let resp = HttpResponse {
        status: 200,
        headers,
        body: Box::pin(futures_util::stream::empty()),
    };
    let resp_debug = format!("{resp:?}");
    assert!(!resp_debug.contains("cookie-SECRET"), "{resp_debug}");
    assert!(resp_debug.contains("req-999"), "{resp_debug}");

    let asset = MediaAsset::from_url(
        "https://storage.example.com/file.png?X-Amz-Signature=sig-SECRET&format=png",
    );
    let asset_debug = format!("{asset:?}");
    assert!(!asset_debug.contains("sig-SECRET"), "{asset_debug}");
    assert!(asset_debug.contains("format=png"), "{asset_debug}");
}

#[cfg(feature = "openai")]
#[test]
fn http_options_and_provider_debug_redact_headers_and_query_keys() {
    use opencode_ai::providers::OpenAi;

    let opts = HttpOptions::default()
        .header("Authorization", "Bearer opts-SECRET1")
        .header("x-custom-api-key", "opts-SECRET2")
        .header("x-trace-id", "trace-123")
        .query_param("key", "opts-SECRET3")
        .query_param("alt", "sse");
    let opts_debug = format!("{opts:?}");
    for needle in ["opts-SECRET1", "opts-SECRET2", "opts-SECRET3"] {
        assert!(
            !opts_debug.contains(needle),
            "HttpOptions Debug leaked {needle}: {opts_debug}"
        );
    }
    assert!(opts_debug.contains("trace-123"));
    assert!(opts_debug.contains("sse"));

    let provider = OpenAi::builder()
        .api_key("builder-SECRET1")
        .header("authorization", "Bearer builder-SECRET2")
        .query_param("api_key", "builder-SECRET3");
    let builder_debug = format!("{provider:?}");
    for needle in ["builder-SECRET1", "builder-SECRET2", "builder-SECRET3"] {
        assert!(
            !builder_debug.contains(needle),
            "OpenAiBuilder Debug leaked {needle}: {builder_debug}"
        );
    }

    let model = provider.build().model("gpt-5.4");
    let model_debug = format!("{model:?}");
    for needle in ["builder-SECRET1", "builder-SECRET2", "builder-SECRET3"] {
        assert!(
            !model_debug.contains(needle),
            "Model Debug leaked {needle}: {model_debug}"
        );
    }
}
