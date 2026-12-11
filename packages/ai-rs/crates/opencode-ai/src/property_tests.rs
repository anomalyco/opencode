//! Property tests powered by `tear-pbt` covering incremental decoders, partial JSON parsing,
//! error classification, and data URL parsing.
//!
//! Re-run with `PBT_SEED=<seed>`, `PBT_REPLAY=tpbt1_...`, `PBT_PROFILE=nightly`, or
//! `PBT_STATS=1` to reproduce failures or inspect generator distributions.

use std::collections::BTreeMap;

use serde_json::{Map, Value};
use tear_pbt::prelude::*;

use crate::classify::{
    ProviderFailureInput, aws_error_type, classify_provider_failure, is_context_overflow_message,
    parse_rate_limit_details, parse_retry_after_ms, provider_codes_from_str,
    provider_codes_from_value, provider_error_message, reported_code,
};
use crate::error::{AiError, HttpContext};
use crate::partial_json::{allow, parse_partial_json, repair_json};
use crate::schema::media::MediaAsset;
use crate::transport::sse::{SseDecoder, SseEvent, SseOptions};

/// Split `bytes` at arbitrary cut offsets (including duplicate cuts to exercise empty chunks).
fn split_at_cuts<'a>(bytes: &'a [u8], raw_cuts: &[usize]) -> Vec<&'a [u8]> {
    if bytes.is_empty() {
        return vec![&[]];
    }
    let mut cuts: Vec<usize> = raw_cuts.iter().map(|&c| c % (bytes.len() + 1)).collect();
    cuts.sort_unstable();
    let mut chunks = Vec::with_capacity(cuts.len() + 1);
    let mut start = 0usize;
    for end in cuts {
        chunks.push(&bytes[start..end]);
        start = end;
    }
    chunks.push(&bytes[start..]);
    chunks
}

fn decode_sse_chunks(chunks: &[&[u8]], options: SseOptions) -> crate::Result<Vec<SseEvent>> {
    let mut decoder = SseDecoder::new(options);
    let mut events = Vec::new();
    for chunk in chunks {
        events.extend(decoder.push(chunk)?);
    }
    events.extend(decoder.finish()?);
    Ok(events)
}

fn gen_sse_text_piece() -> Gen<String> {
    r#gen::one_of([
        r#gen::constant("hello".to_owned()),
        r#gen::constant("🌍🚀éñ中文".to_owned()),
        r#gen::constant("[DONE]".to_owned()),
        r#gen::constant("null".to_owned()),
        r#gen::constant(": keepalive".to_owned()),
        r#gen::constant(r#"{"delta":"a\nb","emoji":"🎉"}"#.to_owned()),
        r#gen::string().max_len(24),
    ])
}

fn gen_sse_line() -> Gen<String> {
    r#gen::one_of([
        r#gen::constant(String::new()),
        gen_sse_text_piece().map(|t| format!(": {t}")),
        r#gen::constant_from(["message", "custom", "ping", "content_block_delta", ""])
            .map(|e| format!("event: {e}")),
        r#gen::constant_from(["message", "custom"]).map(|e| format!("event:{e}")),
        gen_sse_text_piece().map(|d| format!("data: {d}")),
        gen_sse_text_piece().map(|d| format!("data:{d}")),
        gen_sse_text_piece().map(|id| format!("id: {id}")),
        r#gen::constant("id: has\0null".to_owned()),
        r#gen::constant("retry: 1000".to_owned()),
        r#gen::constant("unknown-field-without-colon".to_owned()),
    ])
}

fn gen_sse_document() -> Gen<Vec<u8>> {
    let line_ending = r#gen::constant_from(["\n", "\r\n", "\r"]);
    r#gen::tuple((
        r#gen::bool(),
        r#gen::vec(r#gen::tuple((gen_sse_line(), line_ending)), 0..=24),
        r#gen::option(gen_sse_line()),
    ))
    .map(|(bom, lines, trailing)| {
        let mut doc = String::new();
        if bom {
            doc.push('\u{FEFF}');
        }
        for (line, ending) in lines {
            doc.push_str(&line);
            doc.push_str(ending);
        }
        if let Some(tail) = trailing {
            doc.push_str(&tail);
        }
        doc.into_bytes()
    })
}

fn gen_sse_options() -> Gen<SseOptions> {
    r#gen::tuple((r#gen::bool(), r#gen::u8_range(0..=2))).map(|(include_done, filter_kind)| {
        SseOptions {
            include_done,
            allowed_events: match filter_kind {
                0 => None,
                1 => Some(vec!["message", "custom"]),
                _ => Some(vec!["custom", "content_block_delta"]),
            },
        }
    })
}

fn gen_cuts_for(len: usize, max_cuts: usize) -> Gen<Vec<usize>> {
    r#gen::vec(r#gen::usize_range(0..=len), 0..=max_cuts)
}

#[tear_pbt::test]
fn sse_decoder_is_chunk_invariant_for_valid_utf8() {
    let case_gen = gen_sse_document().flat_map(|bytes| {
        let len = bytes.len();
        r#gen::tuple((
            r#gen::constant(bytes),
            gen_cuts_for(len, 32),
            gen_sse_options(),
        ))
    });

    property(case_gen, |cx, (bytes, cuts, options)| {
        let baseline = decode_sse_chunks(&[bytes.as_slice()], options.clone());
        let chunks = split_at_cuts(&bytes, &cuts);
        let chunked = decode_sse_chunks(&chunks, options);
        cx.collect_in(
            "sse_bom",
            if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
                "with-bom"
            } else {
                "no-bom"
            },
        );
        prop_assert_eq!(baseline.is_ok(), chunked.is_ok());
        if let (Ok(a), Ok(b)) = (baseline, chunked) {
            prop_assert_eq!(a, b);
        }
    })
    .example((
        "\u{feff}data: hello 🌍\r\n\r\ndata: [DONE]\n\n"
            .as_bytes()
            .to_vec(),
        (0..=36).collect(),
        SseOptions {
            include_done: true,
            allowed_events: None,
        },
    ))
    .check();
}

#[tear_pbt::test]
fn sse_decoder_is_chunk_invariant_for_arbitrary_utf8_strings() {
    let case_gen = r#gen::string().max_len(96).flat_map(|text| {
        let len = text.len();
        r#gen::tuple((
            r#gen::constant(text),
            gen_cuts_for(len, 32),
            gen_sse_options(),
        ))
    });

    property(case_gen, |_cx, (text, cuts, options)| {
        let bytes = text.as_bytes();
        let baseline = decode_sse_chunks(&[bytes], options.clone());
        let chunks = split_at_cuts(bytes, &cuts);
        let chunked = decode_sse_chunks(&chunks, options);
        prop_assert_eq!(baseline.is_ok(), chunked.is_ok());
        if let (Ok(a), Ok(b)) = (baseline, chunked) {
            prop_assert_eq!(a, b);
        }
    })
    .check();
}

#[tear_pbt::test]
fn sse_decoder_never_panics_on_arbitrary_bytes_and_matches_error_status() {
    let case_gen = r#gen::bytes_len(0..=256).flat_map(|bytes| {
        let len = bytes.len();
        r#gen::tuple((
            r#gen::constant(bytes),
            gen_cuts_for(len, 32),
            gen_sse_options(),
        ))
    });

    property(case_gen, |cx, (bytes, cuts, options)| {
        let baseline = decode_sse_chunks(&[bytes.as_slice()], options.clone());
        let chunks = split_at_cuts(&bytes, &cuts);
        let chunked = decode_sse_chunks(&chunks, options);
        cx.collect_in(
            "sse_raw_outcome",
            if baseline.is_ok() { "ok" } else { "err" },
        );
        prop_assert_eq!(baseline.is_ok(), chunked.is_ok());
        if let (Ok(a), Ok(b)) = (baseline, chunked) {
            prop_assert_eq!(a, b);
        }
    })
    .check();
}

#[cfg(feature = "amazon-bedrock")]
mod aws_eventstream_properties {
    use super::*;
    use bytes::Bytes;
    use futures_util::StreamExt;

    use crate::transport::TimedBodyStream;
    use crate::transport::aws_eventstream::{AwsEventStream, EventStreamFrame, crc32};

    #[derive(Debug, Clone)]
    enum RawHeader {
        BoolTrue,
        BoolFalse,
        Byte(i8),
        Short(i16),
        Int(i32),
        Long(i64),
        Binary(Vec<u8>),
        String(String),
        Timestamp(i64),
        Uuid([u8; 16]),
    }

    fn encode_arbitrary_frame(headers: &[(String, RawHeader)], payload: &[u8]) -> Vec<u8> {
        let mut header_bytes = Vec::new();
        for (name, val) in headers {
            let name_b = name.as_bytes();
            let name_len = name_b.len().min(u8::MAX as usize);
            header_bytes.push(name_len as u8);
            header_bytes.extend_from_slice(&name_b[..name_len]);
            match val {
                RawHeader::BoolTrue => header_bytes.push(0),
                RawHeader::BoolFalse => header_bytes.push(1),
                RawHeader::Byte(v) => {
                    header_bytes.push(2);
                    header_bytes.push(*v as u8);
                }
                RawHeader::Short(v) => {
                    header_bytes.push(3);
                    header_bytes.extend_from_slice(&v.to_be_bytes());
                }
                RawHeader::Int(v) => {
                    header_bytes.push(4);
                    header_bytes.extend_from_slice(&v.to_be_bytes());
                }
                RawHeader::Long(v) => {
                    header_bytes.push(5);
                    header_bytes.extend_from_slice(&v.to_be_bytes());
                }
                RawHeader::Binary(b) => {
                    header_bytes.push(6);
                    let len = b.len().min(u16::MAX as usize);
                    header_bytes.extend_from_slice(&(len as u16).to_be_bytes());
                    header_bytes.extend_from_slice(&b[..len]);
                }
                RawHeader::String(s) => {
                    header_bytes.push(7);
                    let b = s.as_bytes();
                    let len = b.len().min(u16::MAX as usize);
                    header_bytes.extend_from_slice(&(len as u16).to_be_bytes());
                    header_bytes.extend_from_slice(&b[..len]);
                }
                RawHeader::Timestamp(v) => {
                    header_bytes.push(8);
                    header_bytes.extend_from_slice(&v.to_be_bytes());
                }
                RawHeader::Uuid(u) => {
                    header_bytes.push(9);
                    header_bytes.extend_from_slice(u);
                }
            }
        }

        let total_len = (16 + header_bytes.len() + payload.len()) as u32;
        let headers_len = header_bytes.len() as u32;
        let mut frame = Vec::with_capacity(total_len as usize);
        frame.extend_from_slice(&total_len.to_be_bytes());
        frame.extend_from_slice(&headers_len.to_be_bytes());
        let prelude_crc = crc32(&frame[0..8]);
        frame.extend_from_slice(&prelude_crc.to_be_bytes());
        frame.extend_from_slice(&header_bytes);
        frame.extend_from_slice(payload);
        let message_crc = crc32(&frame);
        frame.extend_from_slice(&message_crc.to_be_bytes());
        frame
    }

    fn gen_extra_header() -> Gen<(String, RawHeader)> {
        let name = r#gen::constant_from([
            "x-bool".to_owned(),
            "x-num".to_owned(),
            "x-bin".to_owned(),
            "x-str".to_owned(),
            "x-ts".to_owned(),
            "x-uuid".to_owned(),
        ]);
        let val = r#gen::one_of([
            r#gen::constant(RawHeader::BoolTrue),
            r#gen::constant(RawHeader::BoolFalse),
            i8::arbitrary().map(RawHeader::Byte),
            i16::arbitrary().map(RawHeader::Short),
            i32::arbitrary().map(RawHeader::Int),
            i64::arbitrary().map(RawHeader::Long),
            r#gen::bytes_len(0..=16).map(RawHeader::Binary),
            r#gen::alphanumeric().max_len(16).map(RawHeader::String),
            i64::arbitrary().map(RawHeader::Timestamp),
            <[u8; 16]>::arbitrary().map(RawHeader::Uuid),
        ]);
        r#gen::tuple((name, val))
    }

    fn gen_valid_eventstream_frame() -> Gen<Vec<u8>> {
        r#gen::tuple((
            r#gen::constant_from(["event", "exception", "ignored"]),
            r#gen::constant_from([
                "messageStart",
                "contentBlockDelta",
                "messageStop",
                "throttlingException",
            ]),
            r#gen::vec(gen_extra_header(), 0..=4),
            r#gen::bool(),
            r#gen::string().max_len(24),
        ))
        .map(|(msg_type, event_type, mut extras, with_padding, text)| {
            let mut headers = vec![(
                ":message-type".to_owned(),
                RawHeader::String(msg_type.to_owned()),
            )];
            if msg_type == "event" {
                headers.push((
                    ":event-type".to_owned(),
                    RawHeader::String(event_type.to_owned()),
                ));
            } else if msg_type == "exception" {
                headers.push((
                    ":exception-type".to_owned(),
                    RawHeader::String(event_type.to_owned()),
                ));
            }
            headers.append(&mut extras);

            let mut obj = Map::new();
            obj.insert("text".to_owned(), Value::String(text));
            if with_padding {
                obj.insert("p".to_owned(), Value::String("padding".to_owned()));
            }
            let payload = serde_json::to_vec(&Value::Object(obj)).unwrap_or_default();
            encode_arbitrary_frame(&headers, &payload)
        })
    }

    fn decode_eventstream_chunks(chunks: Vec<Vec<u8>>) -> crate::Result<Vec<EventStreamFrame>> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("current_thread runtime");
        rt.block_on(async move {
            let body: TimedBodyStream = Box::pin(futures_util::stream::iter(
                chunks.into_iter().map(|c| Ok(Bytes::from(c))),
            ));
            let mut stream = AwsEventStream::new(body, "bedrock-converse", None);
            let mut out = Vec::new();
            while let Some(item) = stream.next().await {
                out.push(item?);
            }
            Ok(out)
        })
    }

    #[tear_pbt::test]
    fn aws_eventstream_is_chunk_invariant_for_valid_frames() {
        let case_gen = r#gen::vec(gen_valid_eventstream_frame(), 0..=8).flat_map(|frames| {
            let full: Vec<u8> = frames.into_iter().flatten().collect();
            let len = full.len();
            r#gen::tuple((r#gen::constant(full), gen_cuts_for(len, 40)))
        });

        property(case_gen, |cx, (full, cuts)| {
            let baseline = decode_eventstream_chunks(vec![full.clone()]);
            let chunks: Vec<Vec<u8>> = split_at_cuts(&full, &cuts)
                .into_iter()
                .map(|s| s.to_vec())
                .collect();
            let chunked = decode_eventstream_chunks(chunks);
            cx.collect_in(
                "aws_frame_stream",
                if full.is_empty() {
                    "empty"
                } else {
                    "non-empty"
                },
            );
            prop_assert_eq!(baseline.is_ok(), chunked.is_ok());
            if let (Ok(a), Ok(b)) = (baseline, chunked) {
                prop_assert_eq!(a, b);
            }
        })
        .check();
    }

    #[tear_pbt::test]
    fn aws_eventstream_never_panics_on_arbitrary_bytes() {
        let case_gen = r#gen::bytes_len(0..=256).flat_map(|bytes| {
            let len = bytes.len();
            r#gen::tuple((r#gen::constant(bytes), gen_cuts_for(len, 32)))
        });

        property(case_gen, |_cx, (bytes, cuts)| {
            let baseline = decode_eventstream_chunks(vec![bytes.clone()]);
            let chunks: Vec<Vec<u8>> = split_at_cuts(&bytes, &cuts)
                .into_iter()
                .map(|s| s.to_vec())
                .collect();
            let chunked = decode_eventstream_chunks(chunks);
            prop_assert_eq!(baseline.is_ok(), chunked.is_ok());
            if let (Ok(a), Ok(b)) = (baseline, chunked) {
                prop_assert_eq!(a, b);
            }
        })
        .check();
    }
}

fn gen_json_like_string() -> Gen<String> {
    let token = r#gen::one_of([
        r#gen::constant_from([
            "{", "}", "[", "]", ":", ",", "\"", "\\", "\\u", "\\u00", "\\n", "\\x", "null", "true",
            "false", "-", "1e", "1.5E+", "0", " ", "\t", "\n", "\x00", "\x1f", "🎉", "é", "中",
        ])
        .map(str::to_owned),
        r#gen::alphanumeric().min_len(1).max_len(6),
    ]);
    r#gen::vec(token, 0..=48).map(|parts| parts.concat())
}

fn gen_json_value() -> Gen<Value> {
    let leaf = r#gen::one_of([
        r#gen::constant(Value::Null),
        r#gen::bool().map(Value::Bool),
        r#gen::i64_range(-1_000_000..=1_000_000).map(|n| Value::Number(n.into())),
        r#gen::string().max_len(20).map(Value::String),
    ]);
    r#gen::recursive_with_depth(leaf, 4, |inner| {
        r#gen::one_of([
            r#gen::vec(inner.clone(), 0..=6).map(Value::Array),
            r#gen::vec(
                r#gen::tuple((r#gen::alphanumeric().min_len(1).max_len(8), inner)),
                0..=6,
            )
            .map(|entries| Value::Object(entries.into_iter().collect())),
        ])
    })
}

#[tear_pbt::test]
fn partial_json_never_panics_on_arbitrary_strings() {
    property(
        r#gen::tuple((r#gen::string().max_len(128), u32::arbitrary())),
        |_cx, (input, allow_partial)| {
            let _ = repair_json(&input);
            let _ = parse_partial_json(&input, allow_partial);
        },
    )
    .example(("{🎉}".to_owned(), allow::ALL))
    .example((r#"{é"}"#.to_owned(), allow::ALL))
    .check();
}

#[tear_pbt::test]
fn partial_json_never_panics_on_json_biased_strings() {
    let allow_gen = r#gen::one_of([
        r#gen::constant_from([
            0u32,
            allow::ALL,
            allow::OBJ | allow::STR,
            allow::ARR | allow::NUM,
        ]),
        u32::arbitrary(),
    ]);
    property(
        r#gen::tuple((gen_json_like_string(), allow_gen)),
        |cx, (input, allow_partial)| {
            let _ = repair_json(&input);
            let parsed = parse_partial_json(&input, allow_partial);
            cx.collect_in(
                "partial_json_outcome",
                if parsed.is_ok() { "ok" } else { "err" },
            );
        },
    )
    .check();
}

#[tear_pbt::test]
fn partial_json_round_trips_valid_json_and_all_utf8_prefixes_never_panic() {
    property(gen_json_value(), |_cx, value| {
        let encoded = serde_json::to_string(&value).expect("serialize json");
        let decoded = parse_partial_json(&encoded, allow::ALL);
        prop_assert_eq!(decoded, Ok(value));

        for (idx, _) in encoded.char_indices() {
            let prefix = &encoded[..idx];
            let _ = parse_partial_json(prefix, allow::ALL);
            let _ = parse_partial_json(prefix, 0);
        }
    })
    .check();
}

#[tear_pbt::test]
fn data_url_and_media_make_never_panic_on_arbitrary_strings() {
    property(r#gen::string().max_len(128), |_cx, input| {
        let _ = MediaAsset::parse_data_url(&input);
        let _ = MediaAsset::from_data_url(&input);
        let _ = MediaAsset::make(input.as_str(), None);
    })
    .example("ééé".to_owned())
    .example("éééé".to_owned())
    .example("🎉🎉".to_owned())
    .example("http://é".to_owned())
    .example("https:/é".to_owned())
    .check();
}

fn gen_status() -> Gen<Option<u16>> {
    r#gen::one_of([
        r#gen::constant_from([
            None,
            Some(200),
            Some(400),
            Some(401),
            Some(402),
            Some(403),
            Some(408),
            Some(409),
            Some(413),
            Some(422),
            Some(429),
            Some(500),
            Some(502),
            Some(503),
            Some(529),
        ]),
        u16::arbitrary().map(Some),
    ])
}

fn gen_headers() -> Gen<BTreeMap<String, String>> {
    let key = r#gen::one_of([
        r#gen::constant_from([
            "retry-after",
            "retry-after-ms",
            "x-amzn-errortype",
            "x-should-retry",
            "x-ratelimit-limit-requests",
            "x-ratelimit-remaining-tokens",
            "x-ratelimit-reset-requests",
            "anthropic-ratelimit-tokens-limit",
            "anthropic-ratelimit-tokens-remaining",
            "anthropic-ratelimit-tokens-reset",
        ])
        .map(str::to_owned),
        r#gen::alphanumeric().max_len(24),
    ]);
    let val = r#gen::one_of([
        r#gen::constant_from([
            "0",
            "-5.5",
            "1e308",
            "NaN",
            "inf",
            "false",
            "true",
            "com.amazon.bedrock#ThrottlingException:http://internal",
        ])
        .map(str::to_owned),
        r#gen::string().max_len(48),
    ]);
    r#gen::btree_map(key, val, 0..=8)
}

#[tear_pbt::test]
fn error_classification_never_panics_on_arbitrary_status_and_bodies() {
    let input_gen = r#gen::tuple((
        gen_status(),
        r#gen::string().max_len(96),
        r#gen::option(r#gen::string().max_len(128)),
        r#gen::option(gen_json_value()),
        gen_headers(),
        r#gen::option(u64::arbitrary()),
    ));

    property(
        input_gen,
        |cx, (status, message, raw_body, data, headers, retry_after_ms)| {
            if let Some(body) = raw_body.as_deref() {
                let _ = provider_error_message(body);
                let _ = provider_codes_from_str(body);
            }
            if let Some(val) = data.as_ref() {
                let _ = provider_codes_from_value(val);
            }
            let _ = is_context_overflow_message(&message);
            let _ = aws_error_type(headers.get("x-amzn-errortype").map(String::as_str));
            let parsed_retry = parse_retry_after_ms(&headers);
            let rate_limit = parse_rate_limit_details(&headers);
            let http = status.map(|s| HttpContext {
                url: "https://api.example.test/v1".to_owned(),
                status: s,
                headers: headers.clone(),
            });
            let _ = reported_code(raw_body.as_deref(), http.as_ref());

            let reason = classify_provider_failure(ProviderFailureInput {
                message,
                status,
                raw_body,
                data,
                http,
                retry_after_ms: retry_after_ms.or(parsed_retry),
                rate_limit,
            });
            let err = AiError::new(reason);
            cx.collect_in(
                "retryable",
                if err.is_retryable() {
                    "retryable"
                } else {
                    "non-retryable"
                },
            );
            let _ = err.is_context_overflow();
            let _ = err.retry_after_ms();
            let _ = err.code();
            let _ = err.to_string();
        },
    )
    .check();
}

#[test]
fn partial_json_rejects_deep_nesting_without_stack_overflow() {
    let deep_arrays = "[".repeat(20_000);
    assert!(parse_partial_json(&deep_arrays, allow::ALL).is_err());

    let deep_objects = r#"{"a":"#.repeat(20_000);
    assert!(parse_partial_json(&deep_objects, allow::ALL).is_err());

    // Non-quote UTF-8 tokens where an object key is expected never slice mid-codepoint.
    for input in ["{🎉}", r#"{é"}"#, r#"{"a":1, 🎉}"#] {
        let _ = parse_partial_json(input, allow::ALL);
        let _ = parse_partial_json(input, 0);
    }
}
