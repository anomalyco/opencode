//! Seed `packages/ai-rs/fuzz/corpus/<target>/` read-only from recorded cassettes in
//! `packages/ai/test/fixtures/recordings/`.

use std::fs;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::Value;

fn walk_json_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            walk_json_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("json") {
            out.push(path);
        }
    }
}

fn write_seed(corpus_root: &Path, target: &str, name: &str, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    let dir = corpus_root.join(target);
    let _ = fs::create_dir_all(&dir);
    let _ = fs::write(dir.join(name), bytes);
}

fn extract_data_urls(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(s) => {
            if s.len() >= 5 && s.as_bytes()[..5].eq_ignore_ascii_case(b"data:") {
                out.push(s.clone());
            }
        }
        Value::Array(items) => {
            for item in items {
                extract_data_urls(item, out);
            }
        }
        Value::Object(map) => {
            for v in map.values() {
                extract_data_urls(v, out);
            }
        }
        _ => {}
    }
}

fn protocol_targets_for_prefix(prefix: &str) -> &'static [&'static str] {
    match prefix {
        "bedrock-converse"
        | "bedrock-converse-cache"
        | "bedrock-converse-options"
        | "bedrock-converse-thinking-binding" => &["protocol_bedrock_converse"],
        "anthropic-messages"
        | "anthropic-messages-cache"
        | "anthropic-compatible-messages"
        | "alibaba-messages"
        | "bedrock-mantle-messages"
        | "meta-messages"
        | "minimax-messages"
        | "moonshot-messages" => &["protocol_anthropic_messages"],
        "openai-responses" | "openai-responses-async-tools" | "openai-responses-cache" => {
            &["protocol_openai_responses"]
        }
        "openrouter-responses"
        | "alibaba-responses"
        | "meta-responses"
        | "minimax-responses"
        | "moonshot-responses"
        | "digitalocean-responses"
        | "venice-responses" => &["protocol_open_responses"],
        "gemini" | "gemini-cache" | "google-vertex" => &["protocol_gemini"],
        "google-interactions" => &["protocol_google_interactions"],
        "cohere" => &["protocol_cohere_chat"],
        "mistral-chat" | "mistral-chat-glm" => &["protocol_mistral_chat"],
        "venice-chat" => &["protocol_venice_chat"],
        "alibaba-chat"
        | "cerebras-chat"
        | "cloudflare-ai-gateway"
        | "cloudflare-workers-ai"
        | "deepinfra-chat"
        | "digitalocean-chat"
        | "groq-chat"
        | "meta-chat"
        | "minimax-chat"
        | "moonshot-chat"
        | "openai-compatible-chat"
        | "zai-chat" => &["protocol_openai_chat"],
        _ => &[],
    }
}

fn main() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let recordings_dir = manifest_dir.join("../../ai/test/fixtures/recordings");
    let corpus_root = manifest_dir.join("corpus");

    let mut files = Vec::new();
    walk_json_files(&recordings_dir, &mut files);

    let mut sse_count = 0usize;
    let mut aws_count = 0usize;
    let mut ws_count = 0usize;
    let mut data_url_count = 0usize;
    let mut proto_count = 0usize;

    for (file_idx, path) in files.iter().enumerate() {
        let Ok(raw) = fs::read_to_string(path) else {
            continue;
        };
        let Ok(doc) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let rel = path
            .strip_prefix(&recordings_dir)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        let prefix = rel.split('/').next().unwrap_or("");
        let stem = rel
            .trim_end_matches(".json")
            .replace('/', "__")
            .replace('.', "_");

        let mut data_urls = Vec::new();
        extract_data_urls(&doc, &mut data_urls);
        for (idx, url) in data_urls.into_iter().take(4).enumerate() {
            // Keep seeds reasonably small so libFuzzer mutates quickly.
            let sample = if url.len() > 2048 {
                let mut end = 2048;
                while !url.is_char_boundary(end) {
                    end -= 1;
                }
                &url[..end]
            } else {
                url.as_str()
            };
            write_seed(
                &corpus_root,
                "data_url",
                &format!("{stem}_du_{idx}"),
                sample.as_bytes(),
            );
            data_url_count += 1;
        }

        let Some(interactions) = doc.get("interactions").and_then(Value::as_array) else {
            continue;
        };

        for (ix_idx, ix) in interactions.iter().enumerate() {
            let transport = ix.get("transport").and_then(Value::as_str).unwrap_or("");
            if transport == "websocket" {
                if let Some(events) = ix.get("events").and_then(Value::as_array) {
                    let frames: Vec<&str> = events
                        .iter()
                        .filter(|e| e.get("direction").and_then(Value::as_str) == Some("server"))
                        .filter_map(|e| e.get("body").and_then(Value::as_str))
                        .collect();
                    if !frames.is_empty() {
                        let joined = frames.join("\n");
                        write_seed(
                            &corpus_root,
                            "websocket_frames",
                            &format!("{stem}_ws_{ix_idx}"),
                            joined.as_bytes(),
                        );
                        ws_count += 1;
                    }
                }
                continue;
            }
            if transport != "http" {
                continue;
            }
            let Some(resp) = ix.get("response").and_then(Value::as_object) else {
                continue;
            };
            if resp.get("status").and_then(Value::as_u64) != Some(200) {
                continue;
            }
            let Some(body_str) = resp.get("body").and_then(Value::as_str) else {
                continue;
            };
            let is_base64 = resp.get("bodyEncoding").and_then(Value::as_str) == Some("base64");
            let body_bytes = if is_base64 {
                match STANDARD.decode(body_str.as_bytes()) {
                    Ok(b) => b,
                    Err(_) => continue,
                }
            } else {
                body_str.as_bytes().to_vec()
            };

            let content_type = resp
                .get("headers")
                .and_then(Value::as_object)
                .and_then(|h| h.get("content-type"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();

            if content_type.contains("vnd.amazon.eventstream") {
                // Prefix 1 mode byte for aws_eventstream target.
                let mut aws_seed = Vec::with_capacity(body_bytes.len() + 1);
                aws_seed.push((file_idx as u8) & 0x1f);
                aws_seed.extend_from_slice(&body_bytes);
                write_seed(
                    &corpus_root,
                    "aws_eventstream",
                    &format!("{stem}_ix{ix_idx}"),
                    &aws_seed,
                );
                aws_count += 1;
            } else if content_type.contains("text/event-stream") && sse_count < 48 {
                let mut sse_seed = Vec::with_capacity(body_bytes.len() + 1);
                sse_seed.push((file_idx as u8) & 0x7f);
                sse_seed.extend_from_slice(&body_bytes);
                write_seed(
                    &corpus_root,
                    "sse_decoder",
                    &format!("{stem}_ix{ix_idx}"),
                    &sse_seed,
                );
                sse_count += 1;
            }

            for &target in protocol_targets_for_prefix(prefix) {
                if target == "protocol_open_responses" {
                    let selector = match prefix {
                        "alibaba-responses" => 2u8,
                        "meta-responses" => 3u8,
                        _ => 0u8,
                    };
                    let mut seed = Vec::with_capacity(body_bytes.len() + 1);
                    seed.push(selector);
                    seed.extend_from_slice(&body_bytes);
                    write_seed(&corpus_root, target, &format!("{stem}_ix{ix_idx}"), &seed);
                } else {
                    write_seed(
                        &corpus_root,
                        target,
                        &format!("{stem}_ix{ix_idx}"),
                        &body_bytes,
                    );
                }
                proto_count += 1;
            }

            if rel.starts_with("pdf/xai-") {
                let mut seed = Vec::with_capacity(body_bytes.len() + 1);
                seed.push(1u8);
                seed.extend_from_slice(&body_bytes);
                write_seed(
                    &corpus_root,
                    "protocol_open_responses",
                    &format!("{stem}_ix{ix_idx}"),
                    &seed,
                );
                proto_count += 1;
            }
            if rel.starts_with("vercel-ai-gateway-reasoning") {
                write_seed(
                    &corpus_root,
                    "protocol_gateway",
                    &format!("{stem}_ix{ix_idx}"),
                    &body_bytes,
                );
                proto_count += 1;
            }
        }
    }

    // Add a few magic-byte and data URL boundary seeds to data_url corpus.
    let extra_data_urls: &[(&str, &[u8])] = &[
        (
            "seed_png_data_url",
            b"data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB",
        ),
        (
            "seed_params_data_url",
            b"DATA:text/plain;charset=utf-8;base64,SGVsbG8=",
        ),
        ("seed_http_url", b"https://example.test/image.png"),
        ("seed_utf8_prefix", "ééé".as_bytes()),
        (
            "seed_png_magic",
            &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a],
        ),
        (
            "seed_ftyp_avif",
            b"\x00\x00\x00\x18ftypmif1\x00\x00\x00\x00avif",
        ),
    ];
    for (name, bytes) in extra_data_urls {
        write_seed(&corpus_root, "data_url", name, bytes);
        data_url_count += 1;
    }

    println!(
        "Seeded fuzz corpora in {}: sse={sse_count}, aws={aws_count}, protocols={proto_count}, ws={ws_count}, data_url={data_url_count}",
        corpus_root.display()
    );
}
