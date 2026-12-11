//! Property tests covering incremental decoders, partial JSON parsing, and error classification.

use proptest::prelude::*;
use serde_json::{Map, Value};

use crate::classify::{
    ProviderFailureInput, aws_error_type, classify_provider_failure, is_context_overflow_message,
    parse_rate_limit_details, parse_retry_after_ms, provider_codes_from_str,
    provider_codes_from_value, provider_error_message, reported_code,
};
use crate::error::{AiError, HttpContext};
use crate::partial_json::{allow, parse_partial_json, repair_json};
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

fn arb_line_ending() -> impl Strategy<Value = &'static str> {
    prop_oneof![Just("\n"), Just("\r\n"), Just("\r")]
}

fn arb_sse_text_piece() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("hello".to_owned()),
        Just("🌍🚀éñ中文".to_owned()),
        Just("[DONE]".to_owned()),
        Just("null".to_owned()),
        Just(": keepalive".to_owned()),
        Just(r#"{"delta":"a\nb","emoji":"🎉"}"#.to_owned()),
        "[ -~\u{00A0}-\u{024F}\u{1F300}-\u{1F64F}]{0,24}",
    ]
}

fn arb_sse_line() -> impl Strategy<Value = String> {
    prop_oneof![
        Just(String::new()),
        arb_sse_text_piece().prop_map(|t| format!(": {t}")),
        prop_oneof!["message", "custom", "ping", "content_block_delta", ""]
            .prop_map(|e| format!("event: {e}")),
        prop_oneof!["message", "custom"].prop_map(|e| format!("event:{e}")),
        arb_sse_text_piece().prop_map(|d| format!("data: {d}")),
        arb_sse_text_piece().prop_map(|d| format!("data:{d}")),
        arb_sse_text_piece().prop_map(|id| format!("id: {id}")),
        Just("id: has\0null".to_owned()),
        Just("retry: 1000".to_owned()),
        Just("unknown-field-without-colon".to_owned()),
    ]
}

fn arb_sse_document() -> impl Strategy<Value = Vec<u8>> {
    (
        any::<bool>(),
        prop::collection::vec((arb_sse_line(), arb_line_ending()), 0..24),
        prop::option::of(arb_sse_line()),
    )
        .prop_map(|(bom, lines, trailing)| {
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

fn arb_sse_options() -> impl Strategy<Value = SseOptions> {
    (any::<bool>(), 0u8..3).prop_map(|(include_done, filter_kind)| SseOptions {
        include_done,
        allowed_events: match filter_kind {
            0 => None,
            1 => Some(vec!["message", "custom"]),
            _ => Some(vec!["custom", "content_block_delta"]),
        },
    })
}

proptest! {
    #[test]
    fn sse_decoder_is_chunk_invariant_for_valid_utf8(
        bytes in arb_sse_document(),
        cuts in prop::collection::vec(any::<usize>(), 0..32),
        options in arb_sse_options(),
    ) {
        let baseline = decode_sse_chunks(&[bytes.as_slice()], options.clone());
        let chunks = split_at_cuts(&bytes, &cuts);
        let chunked = decode_sse_chunks(&chunks, options);
        prop_assert_eq!(baseline.is_ok(), chunked.is_ok());
        if let (Ok(a), Ok(b)) = (baseline, chunked) {
            prop_assert_eq!(a, b);
        }
    }

    #[test]
    fn sse_decoder_is_chunk_invariant_for_arbitrary_utf8_strings(
        text in ".*",
        cuts in prop::collection::vec(any::<usize>(), 0..32),
        options in arb_sse_options(),
    ) {
        let bytes = text.as_bytes();
        let baseline = decode_sse_chunks(&[bytes], options.clone());
        let chunks = split_at_cuts(bytes, &cuts);
        let chunked = decode_sse_chunks(&chunks, options);
        prop_assert_eq!(baseline.is_ok(), chunked.is_ok());
        if let (Ok(a), Ok(b)) = (baseline, chunked) {
            prop_assert_eq!(a, b);
        }
    }

    #[test]
    fn sse_decoder_never_panics_on_arbitrary_bytes_and_matches_error_status(
        bytes in prop::collection::vec(any::<u8>(), 0..256),
        cuts in prop::collection::vec(any::<usize>(), 0..32),
        options in arb_sse_options(),
    ) {
        let baseline = decode_sse_chunks(&[bytes.as_slice()], options.clone());
        let chunks = split_at_cuts(&bytes, &cuts);
        let chunked = decode_sse_chunks(&chunks, options);
        prop_assert_eq!(baseline.is_ok(), chunked.is_ok());
        if let (Ok(a), Ok(b)) = (baseline, chunked) {
            prop_assert_eq!(a, b);
        }
    }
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

    fn arb_extra_header() -> impl Strategy<Value = (String, RawHeader)> {
        let name = prop_oneof![
            Just("x-bool".to_owned()),
            Just("x-num".to_owned()),
            Just("x-bin".to_owned()),
            Just("x-str".to_owned()),
            Just("x-ts".to_owned()),
            Just("x-uuid".to_owned()),
        ];
        let val = prop_oneof![
            Just(RawHeader::BoolTrue),
            Just(RawHeader::BoolFalse),
            any::<i8>().prop_map(RawHeader::Byte),
            any::<i16>().prop_map(RawHeader::Short),
            any::<i32>().prop_map(RawHeader::Int),
            any::<i64>().prop_map(RawHeader::Long),
            prop::collection::vec(any::<u8>(), 0..16).prop_map(RawHeader::Binary),
            "[a-zA-Z0-9_.-]{0,16}".prop_map(RawHeader::String),
            any::<i64>().prop_map(RawHeader::Timestamp),
            any::<[u8; 16]>().prop_map(RawHeader::Uuid),
        ];
        (name, val)
    }

    fn arb_valid_eventstream_frame() -> impl Strategy<Value = Vec<u8>> {
        (
            prop_oneof![Just("event"), Just("exception"), Just("ignored")],
            prop_oneof![
                Just("messageStart"),
                Just("contentBlockDelta"),
                Just("messageStop"),
                Just("throttlingException"),
            ],
            prop::collection::vec(arb_extra_header(), 0..4),
            any::<bool>(),
            "[a-zA-Z0-9 _.,!🌍]{0,24}",
        )
            .prop_map(|(msg_type, event_type, mut extras, with_padding, text)| {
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

    proptest! {
        #[test]
        fn aws_eventstream_is_chunk_invariant_for_valid_frames(
            frames in prop::collection::vec(arb_valid_eventstream_frame(), 0..8),
            cuts in prop::collection::vec(any::<usize>(), 0..40),
        ) {
            let full: Vec<u8> = frames.into_iter().flatten().collect();
            let baseline = decode_eventstream_chunks(vec![full.clone()]);
            let chunks: Vec<Vec<u8>> = split_at_cuts(&full, &cuts)
                .into_iter()
                .map(|s| s.to_vec())
                .collect();
            let chunked = decode_eventstream_chunks(chunks);
            prop_assert_eq!(baseline.is_ok(), chunked.is_ok());
            if let (Ok(a), Ok(b)) = (baseline, chunked) {
                prop_assert_eq!(a, b);
            }
        }

        #[test]
        fn aws_eventstream_never_panics_on_arbitrary_bytes(
            bytes in prop::collection::vec(any::<u8>(), 0..256),
            cuts in prop::collection::vec(any::<usize>(), 0..32),
        ) {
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
        }
    }
}

fn arb_json_like_string() -> impl Strategy<Value = String> {
    let token = prop_oneof![
        Just("{".to_owned()),
        Just("}".to_owned()),
        Just("[".to_owned()),
        Just("]".to_owned()),
        Just(":".to_owned()),
        Just(",".to_owned()),
        Just("\"".to_owned()),
        Just("\\".to_owned()),
        Just("\\u".to_owned()),
        Just("\\u00".to_owned()),
        Just("\\n".to_owned()),
        Just("\\x".to_owned()),
        Just("null".to_owned()),
        Just("true".to_owned()),
        Just("false".to_owned()),
        Just("-".to_owned()),
        Just("1e".to_owned()),
        Just("1.5E+".to_owned()),
        Just("0".to_owned()),
        Just(" ".to_owned()),
        Just("\t".to_owned()),
        Just("\n".to_owned()),
        Just("\x00".to_owned()),
        Just("\x1f".to_owned()),
        Just("🎉".to_owned()),
        Just("é".to_owned()),
        Just("中".to_owned()),
        "[a-zA-Z0-9_]{1,6}",
    ];
    prop::collection::vec(token, 0..48).prop_map(|parts| parts.concat())
}

fn arb_json_value() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        (-1_000_000i64..1_000_000i64).prop_map(|n| Value::Number(n.into())),
        "[a-zA-Z0-9 _.,!\n\t🌍é中]{0,20}".prop_map(Value::String),
    ];
    leaf.prop_recursive(4, 32, 6, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..6).prop_map(Value::Array),
            prop::collection::vec(("[a-z_]{1,8}", inner), 0..6)
                .prop_map(|entries| Value::Object(entries.into_iter().collect())),
        ]
    })
}

proptest! {
    #[test]
    fn partial_json_never_panics_on_arbitrary_strings(
        input in ".*",
        allow_partial in any::<u32>(),
    ) {
        let _ = repair_json(&input);
        let _ = parse_partial_json(&input, allow_partial);
    }

    #[test]
    fn partial_json_never_panics_on_json_biased_strings(
        input in arb_json_like_string(),
        allow_partial in prop_oneof![
            Just(0u32),
            Just(allow::ALL),
            Just(allow::OBJ | allow::STR),
            Just(allow::ARR | allow::NUM),
            any::<u32>(),
        ],
    ) {
        let _ = repair_json(&input);
        let _ = parse_partial_json(&input, allow_partial);
    }

    #[test]
    fn data_url_and_media_make_never_panic_on_arbitrary_strings(
        input in ".*",
    ) {
        let _ = crate::schema::media::MediaAsset::parse_data_url(&input);
        let _ = crate::schema::media::MediaAsset::from_data_url(&input);
        let _ = crate::schema::media::MediaAsset::make(input.as_str(), None);
    }

    #[test]
    fn partial_json_round_trips_valid_json_and_all_utf8_prefixes_never_panic(
        value in arb_json_value(),
    ) {
        let encoded = serde_json::to_string(&value).expect("serialize json");
        let decoded = parse_partial_json(&encoded, allow::ALL);
        prop_assert_eq!(decoded, Ok(value));

        for (idx, _) in encoded.char_indices() {
            let prefix = &encoded[..idx];
            let _ = parse_partial_json(prefix, allow::ALL);
            let _ = parse_partial_json(prefix, 0);
        }
    }
}

fn arb_status() -> impl Strategy<Value = Option<u16>> {
    prop_oneof![
        Just(None),
        Just(Some(200)),
        Just(Some(400)),
        Just(Some(401)),
        Just(Some(402)),
        Just(Some(403)),
        Just(Some(408)),
        Just(Some(409)),
        Just(Some(413)),
        Just(Some(422)),
        Just(Some(429)),
        Just(Some(500)),
        Just(Some(502)),
        Just(Some(503)),
        Just(Some(529)),
        any::<u16>().prop_map(Some),
    ]
}

fn arb_header_entry() -> impl Strategy<Value = (String, String)> {
    let key = prop_oneof![
        Just("retry-after".to_owned()),
        Just("retry-after-ms".to_owned()),
        Just("x-amzn-errortype".to_owned()),
        Just("x-should-retry".to_owned()),
        Just("x-ratelimit-limit-requests".to_owned()),
        Just("x-ratelimit-remaining-tokens".to_owned()),
        Just("x-ratelimit-reset-requests".to_owned()),
        Just("anthropic-ratelimit-tokens-limit".to_owned()),
        Just("anthropic-ratelimit-tokens-remaining".to_owned()),
        Just("anthropic-ratelimit-tokens-reset".to_owned()),
        "[a-z0-9-]{0,24}",
    ];
    let val = prop_oneof![
        Just("0".to_owned()),
        Just("-5.5".to_owned()),
        Just("1e308".to_owned()),
        Just("NaN".to_owned()),
        Just("inf".to_owned()),
        Just("false".to_owned()),
        Just("true".to_owned()),
        Just("com.amazon.bedrock#ThrottlingException:http://internal".to_owned()),
        ".{0,48}",
    ];
    (key, val)
}

proptest! {
    #[test]
    fn error_classification_never_panics_on_arbitrary_status_and_bodies(
        status in arb_status(),
        message in ".*",
        raw_body in prop::option::of(".*"),
        data in prop::option::of(arb_json_value()),
        headers in prop::collection::btree_map(
            arb_header_entry().prop_map(|(k, _)| k),
            arb_header_entry().prop_map(|(_, v)| v),
            0..8,
        ),
        retry_after_ms in prop::option::of(any::<u64>()),
    ) {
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
        let _ = err.is_retryable();
        let _ = err.is_context_overflow();
        let _ = err.retry_after_ms();
        let _ = err.code();
        let _ = err.to_string();
    }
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
