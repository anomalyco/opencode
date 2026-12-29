//! CI guards enforcing exact in-place cassette reuse, read-only immutability,
//! and automatic cross-language cassette coverage reporting for `packages/ai-rs`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use opencode_ai::providers::openai_compatible;
use opencode_ai::transport::{WebSocketConnector, WebSocketFrame, WebSocketHandshake};
use opencode_ai::{Client, TextRequest};
use opencode_ai_replay::{
    CassetteTransport, CassetteWebSocketConnector, Interaction, RedactOptions, ReplayOptions,
    WebSocketEvent, WsDirection, fixtures_dir, load_cassette, sha256_file,
};
use regex::Regex;
use serde_json::{Value, json};

fn ai_rs_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("packages/ai-rs root exists")
}

fn walk_files(dir: &Path, skip_dirs: &[&str], out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if skip_dirs.contains(&name) {
                continue;
            }
            walk_files(&path, skip_dirs, out);
        } else if path.is_file() {
            out.push(path);
        }
    }
}

/// Returns `true` if a JSON document has the shape of an `@opencode/http-recorder` cassette
/// or interaction. Used to forbid duplicate/local cassettes anywhere under `packages/ai-rs`.
fn is_cassette_like_json(value: &Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    if let Some(interactions) = obj.get("interactions").and_then(Value::as_array) {
        if obj.get("version").and_then(Value::as_u64) == Some(1) {
            return true;
        }
        if interactions.iter().any(|ix| {
            ix.as_object().is_some_and(|m| {
                matches!(
                    m.get("transport").and_then(Value::as_str),
                    Some("http" | "websocket")
                ) || (m.contains_key("request") && m.contains_key("response"))
            })
        }) {
            return true;
        }
    }
    if matches!(
        obj.get("transport").and_then(Value::as_str),
        Some("http" | "websocket")
    ) && ((obj.contains_key("request") && obj.contains_key("response"))
        || obj.get("events").is_some_and(Value::is_array))
    {
        return true;
    }
    false
}

#[test]
fn no_local_cassettes_under_ai_rs() {
    assert!(is_cassette_like_json(&json!({
        "version": 1,
        "interactions": []
    })));
    assert!(is_cassette_like_json(&json!({
        "transport": "http",
        "request": { "method": "POST", "url": "https://example.test", "headers": {}, "body": "" },
        "response": { "status": 200, "headers": {}, "body": "" }
    })));
    assert!(!is_cassette_like_json(&json!({
        "responses": { "gpt-5": { "limits": { "context": 400000 } } }
    })));

    let root = ai_rs_root();
    let mut files = Vec::new();
    walk_files(&root, &["target", ".git"], &mut files);

    let mut violations = Vec::new();
    for path in files {
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let raw = fs::read_to_string(&path).expect("readable json under packages/ai-rs");
        if let Ok(value) = serde_json::from_str::<Value>(&raw)
            && is_cassette_like_json(&value)
        {
            violations.push(
                path.strip_prefix(&root)
                    .unwrap_or(&path)
                    .display()
                    .to_string(),
            );
        }
    }
    assert!(
        violations.is_empty(),
        "Cassette-like JSON recordings are forbidden under packages/ai-rs (replay packages/ai/test/fixtures/recordings in place instead): {violations:?}"
    );
}

#[test]
fn replayer_cannot_read_outside_ts_recordings() {
    let dir = fixtures_dir()
        .canonicalize()
        .expect("TS recordings directory exists");
    let suffix = Path::new("packages/ai/test/fixtures/recordings");
    assert!(
        dir.ends_with(suffix),
        "fixtures_dir() must resolve to packages/ai/test/fixtures/recordings, got {}",
        dir.display()
    );

    // Every escape or non-canonical path must be rejected by load_cassette.
    for bad in [
        "",
        "/etc/passwd",
        "../package",
        "../../ai/package",
        "openai-compatible-chat/../../package",
        "foo\\bar",
        "\\absolute",
        "openai-compatible-chat/togetherai-streams-text.json",
    ] {
        assert!(
            load_cassette(bad).is_err(),
            "load_cassette must reject non-canonical/escaping name {bad:?}"
        );
    }
}

fn hash_all_recordings(root: &Path) -> BTreeMap<PathBuf, [u8; 32]> {
    let mut files = Vec::new();
    walk_files(root, &[], &mut files);
    let mut map = BTreeMap::new();
    for path in files {
        if path.extension().and_then(|e| e.to_str()) == Some("json") {
            let digest = sha256_file(&path).expect("hash recording read-only");
            map.insert(path, digest);
        }
    }
    map
}

#[tokio::test]
async fn replayer_never_mutates_cassettes() {
    let root = fixtures_dir()
        .canonicalize()
        .expect("TS recordings directory exists");
    let before = hash_all_recordings(&root);
    assert!(
        !before.is_empty(),
        "expected TS recordings under {}",
        root.display()
    );

    // Replay one real HTTP cassette end-to-end.
    let http_name = "openai-compatible-chat/togetherai-streams-text";
    let transport = CassetteTransport::load(http_name, ReplayOptions::default()).unwrap();
    let client = Client::builder()
        .transport(Arc::new(transport.clone()))
        .build()
        .unwrap();
    let model =
        openai_compatible::OpenAiCompatible::with_id("togetherai", "https://api.together.xyz/v1")
            .api_key("fixture")
            .model("meta-llama/Llama-3.3-70B-Instruct-Turbo");
    let _ = client
        .generate(
            TextRequest::prompt(model, "Reply with exactly: Hello!")
                .system("You are concise.")
                .max_tokens(20)
                .temperature(0.0),
        )
        .await
        .unwrap();
    transport.assert_exhausted();

    // Replay one real WebSocket cassette end-to-end.
    let ws_name = "openai-responses-websocket/continues-a-tool-call-over-one-socket";
    let loaded_ws = load_cassette(ws_name).unwrap();
    let connector = CassetteWebSocketConnector::load(ws_name, RedactOptions::default()).unwrap();
    let mut ws_ixs: Vec<_> = loaded_ws
        .cassette
        .interactions
        .into_iter()
        .filter_map(|ix| match ix {
            Interaction::Websocket(ws) if ws.connection.is_some() => Some(ws),
            _ => None,
        })
        .collect();
    ws_ixs.sort_by_key(|ws| ws.connection.as_ref().unwrap().sequence);
    for ix in ws_ixs {
        let conn = ix.connection.unwrap();
        let mut hs = WebSocketHandshake::new(&conn.url);
        hs.protocols = conn.protocols;
        let mut ch = connector.connect("guard-session", hs).await.unwrap();
        for ev in &ix.events {
            match ev.direction() {
                WsDirection::Client => {
                    if let WebSocketEvent::Text { body, .. } = ev {
                        ch.send(WebSocketFrame::Text(body.clone())).await.unwrap();
                    }
                }
                WsDirection::Server => {
                    let _ = ch.recv().await.unwrap().expect("server frame");
                }
            }
        }
        assert!(ch.recv().await.unwrap().is_none());
        ch.close().await.unwrap();
    }
    connector.assert_exhausted();

    let after = hash_all_recordings(&root);
    assert_eq!(
        before.len(),
        after.len(),
        "recording file count changed during replay"
    );
    for (path, digest) in &before {
        assert_eq!(
            after.get(path),
            Some(digest),
            "recording {} was mutated during replay",
            path.display()
        );
    }
}

#[derive(Debug, Default)]
struct SourceScan {
    /// Explicit loader calls (checked for existence; missing names fail CI).
    loader_calls: Vec<(usize, String)>,
    /// String literals matching an existing TS recording (coverage counts only; never fail).
    covered_literals: BTreeSet<String>,
}

fn is_test_or_example_rs(root: &Path, path: &Path) -> bool {
    if path.extension().and_then(|e| e.to_str()) != Some("rs") {
        return false;
    }
    if path.file_name().and_then(|n| n.to_str()) == Some("cassette_guards.rs") {
        return false;
    }
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components().any(|c| {
        let s = c.as_os_str().to_str().unwrap_or("");
        s == "tests" || s == "examples"
    })
}

fn line_number_at(source: &str, byte_offset: usize) -> usize {
    source[..byte_offset]
        .bytes()
        .filter(|&b| b == b'\n')
        .count()
        + 1
}

fn is_ignored_line(source: &str, byte_offset: usize) -> bool {
    let start = source[..byte_offset].rfind('\n').map_or(0, |i| i + 1);
    let end = source[byte_offset..]
        .find('\n')
        .map_or(source.len(), |i| byte_offset + i);
    let line = &source[start..end];
    line.trim_start().starts_with("//") || line.contains("guard:ignore")
}

fn scan_source(source: &str, all_recordings: &BTreeSet<String>) -> SourceScan {
    let call_re = Regex::new(
        r#"(?:CassetteTransport::load|CassetteWebSocketConnector::load|load_cassette|client_for|replay_client|replay_http|replay_ws)\s*\(\s*"([^"]+)""#,
    )
    .expect("valid call regex");
    let literal_re =
        Regex::new(r#""([A-Za-z0-9._-]+(?:/[A-Za-z0-9._-]+)*)""#).expect("valid literal regex");

    let mut scan = SourceScan::default();

    for cap in call_re.captures_iter(source) {
        let m = cap.get(1).unwrap();
        if is_ignored_line(source, m.start()) {
            continue;
        }
        scan.loader_calls
            .push((line_number_at(source, m.start()), m.as_str().to_owned()));
    }

    for cap in literal_re.captures_iter(source) {
        let m = cap.get(1).unwrap();
        if is_ignored_line(source, m.start()) {
            continue;
        }
        let candidate = m.as_str();
        if all_recordings.contains(candidate) {
            scan.covered_literals.insert(candidate.to_owned());
        }
    }

    scan
}

#[test]
fn model_id_literals_do_not_trip_missing_cassette_check() {
    let mut recordings = BTreeSet::new();
    recordings.insert("opencode/answers-over-chat-completions".to_owned());
    recordings
        .insert("openai-responses-websocket/continues-a-tool-call-over-one-socket".to_owned());

    // Model IDs sharing a recording prefix (`opencode/gpt-5`, `cohere/command-a`, `gemini/gemini-2.5-flash`)
    // must NOT be treated as missing cassettes, while array-listed real cassettes still count toward coverage.
    let ok_source = r#"
        const _M1: &str = "opencode/gpt-5";
        const _M2: &str = "cohere/command-a";
        const _M3: &str = "gemini/gemini-2.5-flash";
        const _M4: &str = "azure/gpt-5.4";
        const CASSETTES: &[&str] = &[
            "openai-responses-websocket/continues-a-tool-call-over-one-socket",
        ];
        let _ = client_for("opencode/answers-over-chat-completions", ReplayOptions::default());
    "#;
    let ok_scan = scan_source(ok_source, &recordings);
    let ok_missing: Vec<_> = ok_scan
        .loader_calls
        .iter()
        .filter(|(_, name)| !recordings.contains(name))
        .collect();
    assert!(
        ok_missing.is_empty(),
        "model ID literals must not fail missing check: {ok_missing:?}"
    );
    assert!(
        ok_scan
            .covered_literals
            .contains("opencode/answers-over-chat-completions")
    );
    assert!(
        ok_scan
            .covered_literals
            .contains("openai-responses-websocket/continues-a-tool-call-over-one-socket")
    );

    // An explicit loader call referencing a renamed/deleted cassette MUST be flagged.
    let bad_source = r#"
        let _ = CassetteTransport::load("opencode/renamed-cassette", ReplayOptions::default());
    "#;
    let bad_scan = scan_source(bad_source, &recordings);
    let bad_missing: Vec<_> = bad_scan
        .loader_calls
        .iter()
        .filter(|(_, name)| !recordings.contains(name))
        .map(|(_, name)| name.as_str())
        .collect();
    assert_eq!(bad_missing, vec!["opencode/renamed-cassette"]);
}

#[test]
fn cassette_coverage_report_and_existence_check() {
    let root = fixtures_dir()
        .canonicalize()
        .expect("TS recordings directory exists");
    let mut recording_files = Vec::new();
    walk_files(&root, &[], &mut recording_files);

    let mut all_recordings = BTreeSet::new();
    let mut by_prefix: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for path in recording_files {
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let rel = path
            .strip_prefix(&root)
            .expect("under recordings root")
            .to_string_lossy()
            .replace('\\', "/");
        let name = rel.strip_suffix(".json").expect(".json suffix").to_owned();
        let prefix = match name.split_once('/') {
            Some((p, _)) => p.to_owned(),
            None => "(root)".to_owned(),
        };
        by_prefix.entry(prefix).or_default().insert(name.clone());
        all_recordings.insert(name);
    }

    let ai_rs = ai_rs_root();
    let mut files = Vec::new();
    walk_files(&ai_rs, &["target", ".git"], &mut files);

    let mut missing = Vec::new();
    let mut covered = BTreeSet::new();

    for path in files {
        if !is_test_or_example_rs(&ai_rs, &path) {
            continue;
        }
        let source = fs::read_to_string(&path).expect("readable test/example rs file");
        let rel = path.strip_prefix(&ai_rs).unwrap_or(&path);
        let scan = scan_source(&source, &all_recordings);

        for (line, name) in scan.loader_calls {
            if all_recordings.contains(&name) {
                covered.insert(name);
            } else {
                missing.push(format!("{}:{} -> \"{name}\"", rel.display(), line));
            }
        }
        covered.extend(scan.covered_literals);
    }

    assert!(
        missing.is_empty(),
        "Rust tests/examples reference non-existent TS cassettes (renamed or deleted in packages/ai/test/fixtures/recordings?):\n  {}",
        missing.join("\n  ")
    );

    println!("\n=== packages/ai-rs cassette coverage ===");
    println!(
        "{:<38} {:>8} / {:<5} {:>7}",
        "prefix", "replayed", "total", "pct"
    );
    println!("{}", "-".repeat(64));
    for (prefix, names) in &by_prefix {
        let total = names.len();
        let hit = names.iter().filter(|n| covered.contains(*n)).count();
        let pct = if total == 0 {
            0.0
        } else {
            (hit as f64 / total as f64) * 100.0
        };
        println!("{prefix:<38} {hit:>8} / {total:<5} {pct:>6.1}%");
    }
    let total_all = all_recordings.len();
    let covered_all = covered.len();
    let pct_all = if total_all == 0 {
        0.0
    } else {
        (covered_all as f64 / total_all as f64) * 100.0
    };
    println!("{}", "-".repeat(64));
    println!(
        "{:<38} {:>8} / {:<5} {:>6.1}%\n",
        "TOTAL", covered_all, total_all, pct_all
    );

    assert!(
        covered_all > 0,
        "expected cassette coverage scanner to detect at least one replayed recording"
    );

    let allowlist_path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/uncovered_cassettes.txt");
    let allowlist_raw = fs::read_to_string(&allowlist_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", allowlist_path.display()));
    let allowlist_lines: Vec<String> = allowlist_raw
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_owned)
        .collect();
    let allowlist: BTreeSet<String> = allowlist_lines.iter().cloned().collect();
    let sorted_allowlist: Vec<String> = allowlist.iter().cloned().collect();
    assert_eq!(
        allowlist_lines, sorted_allowlist,
        "tests/uncovered_cassettes.txt must be sorted and contain no duplicates"
    );

    let uncovered: BTreeSet<String> = all_recordings.difference(&covered).cloned().collect();
    let newly_uncovered: Vec<String> = uncovered.difference(&allowlist).cloned().collect();
    let stale: Vec<String> = allowlist.difference(&uncovered).cloned().collect();

    assert!(
        newly_uncovered.is_empty(),
        "New TS cassettes are not replayed in packages/ai-rs. Add a Rust replay test, or if intentionally deferred, add them (sorted) to packages/ai-rs/crates/opencode-ai-replay/tests/uncovered_cassettes.txt:\n  {}",
        newly_uncovered.join("\n  ")
    );
    assert!(
        stale.is_empty(),
        "Stale entries in packages/ai-rs/crates/opencode-ai-replay/tests/uncovered_cassettes.txt (now covered or deleted — remove them so the ratchet only shrinks):\n  {}",
        stale.join("\n  ")
    );
}
