//! In-place cassette replay conformance tests for all 22 dedicated image generation/editing cassettes
//! in `packages/ai/test/fixtures/recordings/`.

use std::path::PathBuf;
use std::sync::Arc;

use opencode_ai::providers::{
    alibaba,
    cloudflare_workers_ai::{self, CloudflareWorkersAiConfig},
    google, meta, minimax, openai, openrouter, vercel_ai_gateway, xai, zai,
};
use opencode_ai::{Client, ImageEvent, ImageRequest, MediaAsset, MediaSource};
use opencode_ai_replay::{CassetteTransport, RedactOptions, ReplayOptions};
use serde_json::json;
use std::num::NonZeroU32;

fn edit_source_jpeg() -> MediaAsset {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../ai/test/fixtures/images/edit-source.jpg");
    let bytes = std::fs::read(&path).expect("edit-source.jpg fixture exists");
    MediaAsset::from_bytes(bytes, "image/jpeg")
}

fn client_for(cassette: &str, options: ReplayOptions) -> (Client, CassetteTransport) {
    let transport = CassetteTransport::load(cassette, options).expect("cassette loads");
    let client = Client::builder()
        .transport(Arc::new(transport.clone()))
        .build()
        .unwrap();
    (client, transport)
}

/// Port of `packages/ai/test/lib/image.ts` `dimensions()` for PNG and JPEG verification.
fn image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    // PNG: 8-byte signature + IHDR chunk length/type + width/height at bytes 16..24.
    if bytes.len() >= 24 && bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]) {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return Some((w, h));
    }
    // JPEG: scan SOF0..SOF3/SOF5..SOF7/SOF9..SOF11/SOF13..SOF15 markers.
    if bytes.len() >= 4 && bytes[0] == 0xff && bytes[1] == 0xd8 {
        let mut i = 2;
        while i + 3 < bytes.len() {
            if bytes[i] != 0xff {
                break;
            }
            while i < bytes.len() && bytes[i] == 0xff {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            let marker = bytes[i];
            i += 1;
            if matches!(marker, 0xd8 | 0xd9 | 0x01 | 0xd0..=0xd7) {
                continue;
            }
            if i + 1 >= bytes.len() {
                break;
            }
            let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
            if matches!(
                marker,
                0xc0 | 0xc1
                    | 0xc2
                    | 0xc3
                    | 0xc5
                    | 0xc6
                    | 0xc7
                    | 0xc9
                    | 0xca
                    | 0xcb
                    | 0xcd
                    | 0xce
                    | 0xcf
            ) && i + 6 < bytes.len()
            {
                let h = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]) as u32;
                let w = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
                return Some((w, h));
            }
            if seg_len < 2 {
                break;
            }
            i += seg_len;
        }
    }
    None
}

// ---------------------------------------------------------------------------
// OpenAI Images (3 cassettes)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn replays_openai_images_generates_an_image() {
    let (client, transport) =
        client_for("openai-images/generates-an-image", ReplayOptions::default());
    let model = openai::OpenAi::from_env()
        .api_key("fixture")
        .image("gpt-image-1-mini");

    let response = client
        .image()
        .generate(
            ImageRequest::new(
                model,
                "A simple flat black circle centered on a plain white background.",
            )
            .aspect("1:1")
            .provider_options(
                opencode_ai::providers::openai::OpenAiImageOptions::default()
                    .output_format("jpeg")
                    .quality("low")
                    .output_compression(10),
            ),
        )
        .await
        .unwrap();

    assert_eq!(response.images.len(), 1);
    assert_eq!(response.images[0].media_type, "image/jpeg");
    let info = response.images[0].info.as_ref().unwrap();
    assert_eq!(info.format.as_deref(), Some("jpeg"));
    assert_eq!(info.width, Some(1024));
    assert_eq!(info.height, Some(1024));
    assert!(
        !client
            .media()
            .bytes(&response.images[0])
            .await
            .unwrap()
            .is_empty()
    );
    let meta = &response.native.as_ref().unwrap()["openai"];
    assert_eq!(meta["outputFormat"], "jpeg");
    assert_eq!(meta["size"], "1024x1024");
    assert_eq!(meta["quality"], "low");
    assert_eq!(meta["background"], "opaque");
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_openai_images_edits_an_image() {
    let opts = ReplayOptions {
        matcher: Some(Arc::new(|incoming, recorded| {
            incoming.method == recorded.method && incoming.url == recorded.url
        })),
        ..ReplayOptions::default()
    };
    let (client, transport) = client_for("openai-images/edits-an-image", opts);
    let model = openai::OpenAi::from_env()
        .api_key("fixture")
        .image("gpt-image-1-mini");

    let response = client
        .image()
        .generate(
            ImageRequest::new(
                model,
                "Keep the simple shape and change it from black to bright green.",
            )
            .image(edit_source_jpeg())
            .provider_options(
                opencode_ai::providers::openai::OpenAiImageOptions::default()
                    .size("1024x1024")
                    .output_format("jpeg")
                    .quality("low")
                    .output_compression(10),
            ),
        )
        .await
        .unwrap();

    assert_eq!(response.images[0].media_type, "image/jpeg");
    let bytes = client.media().bytes(&response.images[0]).await.unwrap();
    assert_eq!(image_dimensions(&bytes), Some((1024, 1024)));
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_openai_images_streams_a_partial_image_before_the_final_image() {
    let (client, transport) = client_for(
        "openai-images/streams-a-partial-image-before-the-final-image",
        ReplayOptions {
            chunk_size: Some(128),
            ..ReplayOptions::default()
        },
    );
    let model = openai::OpenAi::from_env()
        .api_key("fixture")
        .image("gpt-image-1-mini");

    let mut stream = client
        .image()
        .stream(
            ImageRequest::new(
                model,
                "A simple flat black circle centered on a plain white background.",
            )
            .aspect("1:1")
            .resolution("1K")
            .provider_options(
                opencode_ai::providers::openai::OpenAiImageOptions::default()
                    .output_format("jpeg")
                    .quality("low")
                    .output_compression(10)
                    .partial_images(1),
            ),
        )
        .await
        .unwrap();

    let mut events = Vec::new();
    while let Some(ev) = stream.next().await {
        events.push(ev.unwrap());
    }
    let types: Vec<&str> = events.iter().map(ImageEvent::event_type).collect();
    assert_eq!(types, vec!["image-partial", "image", "finish"]);

    let final_img = events
        .iter()
        .find_map(|ev| match ev {
            ImageEvent::Image { image, .. } => Some(image),
            _ => None,
        })
        .unwrap();
    assert_eq!(final_img.media_type, "image/jpeg");
    assert_eq!(
        image_dimensions(&client.media().bytes(final_img).await.unwrap()),
        Some((1024, 1024))
    );

    let (usage, native) = events
        .iter()
        .find_map(|ev| match ev {
            ImageEvent::Finish(f) => Some((&f.usage, &f.native)),
            _ => None,
        })
        .unwrap();
    let usage = usage.as_ref().unwrap();
    assert!(usage.input_tokens.is_some());
    assert!(usage.output_tokens.is_some());
    assert!(
        usage
            .image
            .as_ref()
            .and_then(|f| f.output.as_ref())
            .and_then(|m| m.tokens)
            .is_some()
    );
    let meta = &native.as_ref().unwrap()["openai"];
    assert_eq!(meta["outputFormat"], "jpeg");
    assert_eq!(meta["size"], "1024x1024");
    assert_eq!(meta["quality"], "low");
    assert_eq!(meta["background"], "opaque");
    transport.assert_exhausted();
}

// ---------------------------------------------------------------------------
// Google Images (2 cassettes)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn replays_google_images_generates_an_image() {
    let (client, transport) =
        client_for("google-images/generates-an-image", ReplayOptions::default());
    let model = google::Google::from_env()
        .api_key("fixture")
        .image("gemini-3.1-flash-image");

    let response = client
        .image()
        .generate(
            ImageRequest::new(
                model,
                "A simple flat blue circle centered on a plain white background.",
            )
            .aspect("1:1"),
        )
        .await
        .unwrap();

    assert_eq!(response.images.len(), 1);
    assert!(response.images[0].media_type.starts_with("image/"));
    assert!(
        response
            .usage
            .as_ref()
            .and_then(|u| u.image.as_ref())
            .and_then(|f| f.output.as_ref())
            .and_then(|m| m.tokens)
            .unwrap_or(0)
            > 0
    );
    assert!(
        !client
            .media()
            .bytes(&response.images[0])
            .await
            .unwrap()
            .is_empty()
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_google_images_edits_an_image() {
    let (client, transport) = client_for("google-images/edits-an-image", ReplayOptions::default());
    let model = google::Google::from_env()
        .api_key("fixture")
        .image("gemini-3.1-flash-image");

    let response = client
        .image()
        .generate(
            ImageRequest::new(
                model,
                "Transform this minimal source into a bright orange sun icon with eight rounded rays on a pale blue background.",
            )
            .image(edit_source_jpeg())
            .aspect("1:1"),
        )
        .await
        .unwrap();

    assert_eq!(response.images[0].media_type, "image/jpeg");
    let bytes = client.media().bytes(&response.images[0]).await.unwrap();
    assert_eq!(image_dimensions(&bytes), Some((1024, 1024)));
    transport.assert_exhausted();
}

// ---------------------------------------------------------------------------
// Alibaba Images (3 cassettes)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn replays_alibaba_images_qwen_image() {
    let (client, transport) = client_for(
        "alibaba-images/generates-qwen-image-images",
        ReplayOptions::default(),
    );
    let model = alibaba::Alibaba::region("ap-southeast-1")
        .unwrap()
        .api_key("fixture")
        .image("qwen-image-2.0");

    let response = client
        .image()
        .generate(
            ImageRequest::new(
                model,
                "A simple flat red circle centered on a plain white background.",
            )
            .n(NonZeroU32::new(2).unwrap())
            .aspect("1:1")
            .resolution("0.5K")
            .provider_options(opencode_ai::providers::alibaba::AlibabaImageOptions {
                seed: Some(7),
                prompt_extend: Some(false),
                watermark: Some(false),
                ..Default::default()
            }),
        )
        .await
        .unwrap();

    assert_eq!(response.images.len(), 2);
    assert!(matches!(
        &response.images[0].source,
        MediaSource::Url { url } if url.starts_with("https://")
    ));
    assert_eq!(
        response
            .usage
            .as_ref()
            .and_then(|u| u.image.as_ref())
            .and_then(|f| f.output.as_ref())
            .and_then(|m| m.images),
        Some(2)
    );
    let ali = &response.native.as_ref().unwrap()["alibaba"];
    assert_eq!(ali["usage"]["image_count"], 2);
    assert_eq!(ali["usage"]["width"], 512);
    assert_eq!(ali["usage"]["height"], 512);
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_alibaba_images_wan() {
    let (client, transport) = client_for(
        "alibaba-images/generates-wan-images",
        ReplayOptions::default(),
    );
    let model = alibaba::Alibaba::region("ap-southeast-1")
        .unwrap()
        .api_key("fixture")
        .image("wan2.7-image");

    let response = client
        .image()
        .generate(
            ImageRequest::new(
                model,
                "A simple flat blue square centered on a plain white background.",
            )
            .n(NonZeroU32::new(2).unwrap())
            .resolution("0.75K")
            .provider_options(opencode_ai::providers::alibaba::AlibabaImageOptions {
                thinking_mode: Some(false),
                ..Default::default()
            }),
        )
        .await
        .unwrap();

    assert_eq!(response.images.len(), 2);
    assert_eq!(
        response
            .usage
            .as_ref()
            .and_then(|u| u.image.as_ref())
            .and_then(|f| f.output.as_ref())
            .and_then(|m| m.images),
        Some(2)
    );
    let ali = &response.native.as_ref().unwrap()["alibaba"];
    assert_eq!(ali["usage"]["image_count"], 2);
    assert_eq!(ali["usage"]["size"], "768*768");
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_alibaba_images_edits_an_image() {
    let (client, transport) = client_for("alibaba-images/edits-an-image", ReplayOptions::default());
    let model = alibaba::Alibaba::region("ap-southeast-1")
        .unwrap()
        .api_key("fixture")
        .image("qwen-image-2.0");

    let response = client
        .image()
        .generate(
            ImageRequest::new(
                model,
                "Keep the simple shape and change it from black to bright purple.",
            )
            .image(edit_source_jpeg())
            .provider_options(opencode_ai::providers::alibaba::AlibabaImageOptions {
                size: Some("512*512".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();

    assert_eq!(response.images.len(), 1);
    assert!(matches!(response.images[0].source, MediaSource::Url { .. }));
    transport.assert_exhausted();
}

// ---------------------------------------------------------------------------
// Cloudflare Workers AI Images (2 cassettes)
// ---------------------------------------------------------------------------

fn cf_redact() -> RedactOptions {
    RedactOptions {
        url: Some(Arc::new(|url: &str| {
            let re = regex::Regex::new(r"/accounts/[^/]+/ai/").unwrap();
            re.replace(url, "/accounts/{account}/ai/").into_owned()
        })),
        ..RedactOptions::default()
    }
}

fn cf_replay_options() -> ReplayOptions {
    ReplayOptions {
        redact: cf_redact(),
        matcher: Some(Arc::new(|incoming, recorded| {
            incoming.method == recorded.method && incoming.url == recorded.url
        })),
        ..ReplayOptions::default()
    }
}

#[tokio::test]
async fn replays_cloudflare_workers_ai_raw_binary_image() {
    let (client, transport) = client_for(
        "cloudflare-workers-ai-images/generates-a-raw-binary-image",
        ReplayOptions {
            redact: cf_redact(),
            ..ReplayOptions::default()
        },
    );
    let model = cloudflare_workers_ai::CloudflareWorkersAi::from_config(
        CloudflareWorkersAiConfig::account("fixture-account"),
    )
    .api_key("fixture")
    .image("@cf/bytedance/stable-diffusion-xl-lightning")
    .unwrap();

    let response = client
        .image()
        .generate(
            ImageRequest::new(model, "A red apple on a wooden table")
                .aspect("1:1")
                .resolution("0.25K")
                .provider_options(
                    opencode_ai::providers::cloudflare_workers_ai::CloudflareWorkersAiImageOptions {
                        seed: Some(3),
                        num_steps: Some(1),
                        ..Default::default()
                    },
                ),
        )
        .await
        .unwrap();

    assert_eq!(response.images[0].media_type, "image/jpeg");
    let bytes = client.media().bytes(&response.images[0]).await.unwrap();
    assert_eq!(image_dimensions(&bytes), Some((256, 256)));
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_cloudflare_workers_ai_flux_2_multipart() {
    let (client, transport) = client_for(
        "cloudflare-workers-ai-images/generates-a-flux-2-image-from-multipart-fields",
        cf_replay_options(),
    );
    let model = cloudflare_workers_ai::CloudflareWorkersAi::from_config(
        CloudflareWorkersAiConfig::account("fixture-account"),
    )
    .api_key("fixture")
    .image("@cf/black-forest-labs/flux-2-klein-4b")
    .unwrap();

    let response = client
        .image()
        .generate(
            ImageRequest::new(model, "A red apple on a wooden table").provider_options(
                opencode_ai::providers::cloudflare_workers_ai::CloudflareWorkersAiImageOptions {
                    width: Some(64),
                    height: Some(64),
                    seed: Some(3),
                    steps: Some(1),
                    ..Default::default()
                },
            ),
        )
        .await
        .unwrap();

    assert_eq!(response.images[0].media_type, "image/jpeg");
    let bytes = client.media().bytes(&response.images[0]).await.unwrap();
    assert_eq!(image_dimensions(&bytes), Some((64, 64)));
    transport.assert_exhausted();
}

// ---------------------------------------------------------------------------
// Meta Images (2 direct image API cassettes)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn replays_meta_images_generates_default_webp() {
    let (client, transport) = client_for(
        "meta-images/generates-default-webp-bytes",
        ReplayOptions::default(),
    );
    let model = meta::Meta::from_env()
        .api_key("fixture")
        .image("muse-image-1.0");

    let response = client
        .image()
        .generate(
            ImageRequest::new(
                model,
                "A flat black square centered on a plain white background. No text.",
            )
            .n(NonZeroU32::new(1).unwrap())
            .provider_options(opencode_ai::providers::meta::MetaImageOptions {
                reasoning_strength: Some("low".into()),
                tool_enablement: Some(json!({
                    "enable_image_search": false,
                    "enable_web_search": false,
                    "enable_shell": false
                })),
                size: Some("256x256".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();

    assert_eq!(response.images.len(), 1);
    assert_eq!(response.images[0].media_type, "image/webp");
    let bytes = client.media().bytes(&response.images[0]).await.unwrap();
    assert_eq!(&bytes[0..4], b"RIFF");
    assert_eq!(&bytes[8..12], b"WEBP");
    assert!(
        response
            .usage
            .as_ref()
            .and_then(|u| u.output_tokens)
            .unwrap_or(0)
            > 0
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_meta_images_edits_and_returns_png() {
    let (client, transport) = client_for(
        "meta-images/edits-image-bytes-and-returns-png",
        ReplayOptions::default(),
    );
    let model = meta::Meta::from_env()
        .api_key("fixture")
        .image("muse-image-1.0");

    let response = client
        .image()
        .generate(
            ImageRequest::new(
                model,
                "Change the shape to bright purple. Keep the plain white background.",
            )
            .image(edit_source_jpeg())
            .n(NonZeroU32::new(1).unwrap())
            .provider_options(opencode_ai::providers::meta::MetaImageOptions {
                reasoning_strength: Some("low".into()),
                tool_enablement: Some(json!({
                    "enable_image_search": false,
                    "enable_web_search": false,
                    "enable_shell": false
                })),
                size: Some("256x256".into()),
                output_format: Some("png".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();

    assert_eq!(response.images[0].media_type, "image/png");
    let bytes = client.media().bytes(&response.images[0]).await.unwrap();
    assert_eq!(&bytes[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
    transport.assert_exhausted();
}

// ---------------------------------------------------------------------------
// MiniMax Images (2 cassettes)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn replays_minimax_images_generates_an_image() {
    let (client, transport) = client_for(
        "minimax-images/generates-an-image",
        ReplayOptions::default(),
    );
    let model = minimax::MiniMax::from_env()
        .api_key("fixture")
        .image("image-01");

    let response = client
        .image()
        .generate(
            ImageRequest::new(
                model,
                "A simple flat red circle centered on a plain white background.",
            )
            .aspect("1:1")
            .resolution("0.5K"),
        )
        .await
        .unwrap();

    assert_eq!(response.images.len(), 1);
    assert!(matches!(
        response.images[0].media_type.as_str(),
        "image/jpeg" | "image/png"
    ));
    let bytes = client.media().bytes(&response.images[0]).await.unwrap();
    assert_eq!(image_dimensions(&bytes), Some((512, 512)));
    assert!(response.native.as_ref().unwrap().contains_key("minimax"));
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_minimax_images_subject_reference() {
    let (client, transport) = client_for(
        "minimax-images/generates-from-a-subject-reference",
        ReplayOptions::default(),
    );
    let model = minimax::MiniMax::from_env()
        .api_key("fixture")
        .image("image-01");

    let response = client
        .image()
        .generate(
            ImageRequest::new(
                model,
                "The same woman reading a book in a quiet library, soft window light.",
            )
            .image(MediaAsset::from_url(
                "https://cdn.hailuoai.com/prod/2025-08-12-17/video_cover/1754990600020238321-411603868533342214-cover.jpg",
            ))
            .resolution("0.5K"),
        )
        .await
        .unwrap();

    assert_eq!(response.images.len(), 1);
    let bytes = client.media().bytes(&response.images[0]).await.unwrap();
    assert_eq!(image_dimensions(&bytes), Some((512, 512)));
    transport.assert_exhausted();
}

// ---------------------------------------------------------------------------
// OpenRouter Images (3 cassettes)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn replays_openrouter_images_gemini_2k() {
    let (client, transport) = client_for(
        "openrouter-images/renders-gemini-at-the-requested-2k-tier",
        ReplayOptions::default(),
    );
    let model = openrouter::OpenRouter::from_env()
        .api_key("fixture")
        .image("google/gemini-3.1-flash-image");

    let response = client
        .image()
        .generate(
            ImageRequest::new(
                model,
                "A simple flat black circle centered on a plain white background.",
            )
            .aspect("16:9")
            .resolution("2K"),
        )
        .await
        .unwrap();

    let bytes = client.media().bytes(&response.images[0]).await.unwrap();
    assert_eq!(image_dimensions(&bytes), Some((2752, 1536)));
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_openrouter_images_flux_3() {
    let (client, transport) = client_for(
        "openrouter-images/renders-flux-3-from-an-aspect-ratio-and-tier",
        ReplayOptions::default(),
    );
    let model = openrouter::OpenRouter::from_env()
        .api_key("fixture")
        .image("black-forest-labs/flux-3-image-klein");

    let response = client
        .image()
        .generate(
            ImageRequest::new(
                model,
                "A simple flat black circle centered on a plain white background.",
            )
            .aspect("16:9")
            .resolution("1K"),
        )
        .await
        .unwrap();

    let bytes = client.media().bytes(&response.images[0]).await.unwrap();
    assert_eq!(image_dimensions(&bytes), Some((1360, 768)));
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_openrouter_images_edits_via_input_references() {
    let (client, transport) = client_for(
        "openrouter-images/edits-an-image-through-input-references",
        ReplayOptions::default(),
    );
    let model = openrouter::OpenRouter::from_env()
        .api_key("fixture")
        .image("openai/gpt-image-1-mini");

    let response = client
        .image()
        .generate(
            ImageRequest::new(
                model,
                "Keep the simple shape and change it from black to bright green.",
            )
            .image(edit_source_jpeg())
            .aspect("1:1")
            .resolution("1K")
            .provider_options(
                opencode_ai::providers::openai::OpenAiImageOptions::default()
                    .output_format("jpeg")
                    .quality("low")
                    .output_compression(10),
            ),
        )
        .await
        .unwrap();

    assert_eq!(response.images[0].media_type, "image/jpeg");
    let bytes = client.media().bytes(&response.images[0]).await.unwrap();
    assert_eq!(image_dimensions(&bytes), Some((1024, 1024)));
    transport.assert_exhausted();
}

// ---------------------------------------------------------------------------
// Vercel AI Gateway Images (2 cassettes)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn replays_vercel_ai_gateway_generates_an_image() {
    let (client, transport) = client_for(
        "vercel-ai-gateway-images/generates-an-image",
        ReplayOptions::default(),
    );
    let model = vercel_ai_gateway::VercelAiGateway::from_env()
        .api_key("fixture")
        .image("meta/muse-image-1.0");

    let response = client
        .image()
        .generate(
            ImageRequest::new(
                model.clone(),
                "A simple flat black circle centered on a plain white background.",
            )
            .provider_options(
                opencode_ai::providers::openai::OpenAiImageOptions::default().output_format("webp"),
            ),
        )
        .await
        .unwrap();

    assert_eq!(response.images.len(), 1);
    assert_eq!(response.images[0].media_type, "image/webp");
    let bytes = client.media().bytes(&response.images[0]).await.unwrap();
    assert_eq!(&bytes[8..12], b"WEBP");
    assert_eq!(model.provider(), "vercel-ai-gateway");
    assert!(
        response
            .usage
            .as_ref()
            .and_then(|u| u.native.as_ref())
            .is_some_and(|n| n.contains_key("vercel-ai-gateway"))
    );
    assert!(
        response
            .native
            .as_ref()
            .is_some_and(|n| n.contains_key("vercel-ai-gateway"))
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_vercel_ai_gateway_sizes_grok_via_xai_provider_options() {
    let (client, transport) = client_for(
        "vercel-ai-gateway-images/sizes-grok-through-xai-provider-options",
        ReplayOptions::default(),
    );
    let model = vercel_ai_gateway::VercelAiGateway::from_env()
        .api_key("fixture")
        .image("spacexai/grok-imagine-image");

    let response = client
        .image()
        .generate(
            ImageRequest::new(
                model,
                "A simple flat black circle centered on a plain white background.",
            )
            .aspect("16:9")
            .resolution("1K"),
        )
        .await
        .unwrap();

    let bytes = client.media().bytes(&response.images[0]).await.unwrap();
    assert_eq!(image_dimensions(&bytes), Some((1280, 720)));
    transport.assert_exhausted();
}

// ---------------------------------------------------------------------------
// xAI Images (2 cassettes)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn replays_xai_images_generates_an_image() {
    let (client, transport) = client_for("xai-images/generates-an-image", ReplayOptions::default());
    let model = xai::Xai::from_env()
        .api_key("fixture")
        .image("grok-imagine-image");

    let response = client
        .image()
        .generate(
            ImageRequest::new(
                model,
                "A simple flat black diamond centered on a plain white background.",
            )
            .aspect("1:1")
            .resolution("1K"),
        )
        .await
        .unwrap();

    assert_eq!(response.images.len(), 1);
    assert!(response.images[0].media_type.starts_with("image/"));
    let cost = response
        .usage
        .as_ref()
        .and_then(|u| u.cost.as_ref())
        .unwrap();
    assert!((cost.usd - 0.02).abs() < 1e-9);
    assert!(
        !client
            .media()
            .bytes(&response.images[0])
            .await
            .unwrap()
            .is_empty()
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_xai_images_edits_an_image() {
    let (client, transport) = client_for("xai-images/edits-an-image", ReplayOptions::default());
    let model = xai::Xai::from_env()
        .api_key("fixture")
        .image("grok-imagine-image");

    let response = client
        .image()
        .generate(
            ImageRequest::new(
                model,
                "Keep the simple shape and change it from black to bright purple.",
            )
            .image(edit_source_jpeg())
            .aspect("1:1")
            .resolution("1K"),
        )
        .await
        .unwrap();

    assert!(matches!(
        response.images[0].media_type.as_str(),
        "image/jpeg" | "image/png"
    ));
    let cost = response
        .usage
        .as_ref()
        .and_then(|u| u.cost.as_ref())
        .unwrap();
    assert!((cost.usd - 0.022).abs() < 1e-9);
    let bytes = client.media().bytes(&response.images[0]).await.unwrap();
    assert_eq!(image_dimensions(&bytes), Some((1024, 1024)));
    transport.assert_exhausted();
}

// ---------------------------------------------------------------------------
// Z.ai Images (1 cassette)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn replays_zai_images_generates_an_image() {
    let (client, transport) = client_for("zai-images/generates-an-image", ReplayOptions::default());
    let model = zai::Zai::from_env()
        .api_key("fixture")
        .image("cogview-4-250304");

    let response = client
        .image()
        .generate(
            ImageRequest::new(
                model,
                "A simple flat red circle centered on a plain white background.",
            )
            .aspect("1:1")
            .provider_options(opencode_ai::providers::zai::ZaiImageOptions {
                quality: Some("standard".into()),
                user_id: Some("opencode-image-test".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();

    assert_eq!(response.images.len(), 1);
    assert_eq!(response.images[0].media_type, "application/octet-stream");
    assert!(matches!(
        &response.images[0].source,
        MediaSource::Url { url } if url.starts_with("https://")
    ));
    assert!(response.native.as_ref().unwrap().contains_key("zai"));
    transport.assert_exhausted();
}

// ---------------------------------------------------------------------------
// Google Interactions Images (4 cassettes)
// ---------------------------------------------------------------------------

fn interactions_image_client(cassette: &str) -> (Client, CassetteTransport) {
    let transport =
        CassetteTransport::load(cassette, ReplayOptions::default()).expect("cassette loads");
    let client = Client::builder()
        .transport(Arc::new(transport.clone()))
        .clock(Arc::new(opencode_ai_replay::InstantClock::new()))
        .build()
        .unwrap();
    (client, transport)
}

#[tokio::test]
async fn replays_google_interactions_images_generates_an_image() {
    let (client, transport) =
        interactions_image_client("google-interactions-images/generates-an-image");
    let model = google::Google::from_env()
        .api_key("fixture")
        .image_with(
            "gemini-nano-banana-3",
            opencode_ai::ModelDefinition::api("interactions-images"),
        )
        .unwrap();

    let job = client
        .image()
        .start(
            ImageRequest::new(
                model.clone(),
                "A simple flat blue circle centered on a plain white background.",
            )
            .aspect("1:1")
            .resolution("1K")
            .provider_options(
                opencode_ai::providers::google::GoogleInteractionsImageOptions {
                    response_format: Some(json!({ "mime_type": "image/jpeg" })),
                    generation_config: Some(json!({ "thinking_level": "minimal" })),
                    ..Default::default()
                },
            ),
        )
        .await
        .unwrap();

    let last_completed;
    loop {
        let status = client.image().status(&model, &job.id).await.unwrap();
        if status.is_terminal() {
            last_completed = status.is_completed();
            break;
        }
    }
    assert!(last_completed);

    let response = client.image().result(&model, &job.id).await.unwrap();
    assert_eq!(response.images.len(), 1);
    assert_eq!(response.images[0].media_type, "image/jpeg");
    assert_eq!(
        image_dimensions(&client.media().bytes(&response.images[0]).await.unwrap()),
        Some((1024, 1024))
    );
    assert!(
        response
            .usage
            .as_ref()
            .and_then(|u| u.image.as_ref())
            .and_then(|f| f.output.as_ref())
            .and_then(|m| m.tokens)
            .unwrap_or(0)
            > 0
    );
    assert_eq!(
        response.native.as_ref().unwrap()["google"]["interactionId"],
        job.id
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_google_interactions_images_chains_stateful_edit() {
    let (client, transport) = interactions_image_client(
        "google-interactions-images/chains-a-stateful-edit-with-previous-interaction-id",
    );
    let model = google::Google::from_env()
        .api_key("fixture")
        .image_with(
            "gemini-nano-banana-3",
            opencode_ai::ModelDefinition::api("interactions-images"),
        )
        .unwrap();

    let first = client
        .image()
        .generate(
            ImageRequest::new(
                model.clone(),
                "A simple flat red square centered on a plain white background.",
            )
            .aspect("1:1")
            .resolution("1K")
            .provider_options(
                opencode_ai::providers::google::GoogleInteractionsImageOptions {
                    store: Some(true),
                    response_format: Some(json!({ "mime_type": "image/jpeg" })),
                    generation_config: Some(json!({ "thinking_level": "minimal" })),
                    ..Default::default()
                },
            ),
        )
        .await
        .unwrap();
    let first_id = first.native.as_ref().unwrap()["google"]["interactionId"]
        .as_str()
        .unwrap()
        .to_owned();

    let edited = client
        .image()
        .generate(
            ImageRequest::new(
                model,
                "Turn the red square into a green triangle on the same plain white background.",
            )
            .aspect("1:1")
            .resolution("1K")
            .provider_options(
                opencode_ai::providers::google::GoogleInteractionsImageOptions {
                    previous_interaction_id: Some(first_id.clone()),
                    store: Some(true),
                    response_format: Some(json!({ "mime_type": "image/jpeg" })),
                    generation_config: Some(json!({ "thinking_level": "minimal" })),
                    ..Default::default()
                },
            ),
        )
        .await
        .unwrap();
    assert_eq!(edited.images.len(), 1);
    assert_eq!(edited.images[0].media_type, "image/jpeg");
    assert!(
        !client
            .media()
            .bytes(&edited.images[0])
            .await
            .unwrap()
            .is_empty()
    );
    assert_ne!(
        edited.native.as_ref().unwrap()["google"]["interactionId"].as_str(),
        Some(first_id.as_str())
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_google_interactions_images_edits_an_input_image() {
    let (client, transport) =
        interactions_image_client("google-interactions-images/edits-an-input-image");
    let model = google::Google::from_env()
        .api_key("fixture")
        .image_with(
            "gemini-nano-banana-3",
            opencode_ai::ModelDefinition::api("interactions-images"),
        )
        .unwrap();

    let response = client
        .image()
        .generate(
            ImageRequest::new(
                model,
                "Transform this minimal source into a bright orange sun icon with eight rounded rays on a pale blue background.",
            )
            .image(edit_source_jpeg())
            .aspect("1:1")
            .resolution("1K")
            .provider_options(opencode_ai::providers::google::GoogleInteractionsImageOptions {
                response_format: Some(json!({ "mime_type": "image/jpeg" })),
                generation_config: Some(json!({ "thinking_level": "minimal" })),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
    assert_eq!(response.images.len(), 1);
    assert_eq!(response.images[0].media_type, "image/jpeg");
    assert_eq!(
        image_dimensions(&client.media().bytes(&response.images[0]).await.unwrap()),
        Some((1024, 1024))
    );
    assert!(
        response
            .usage
            .as_ref()
            .and_then(|u| u.image.as_ref())
            .and_then(|f| f.output.as_ref())
            .and_then(|m| m.tokens)
            .unwrap_or(0)
            > 0
    );
    transport.assert_exhausted();
}

#[tokio::test]
async fn replays_google_interactions_images_cancels_a_background_generation() {
    let (client, transport) =
        interactions_image_client("google-interactions-images/cancels-a-background-generation");
    let model = google::Google::from_env()
        .api_key("fixture")
        .image_with(
            "gemini-nano-banana-3",
            opencode_ai::ModelDefinition::api("interactions-images"),
        )
        .unwrap();

    let job = client
        .image()
        .start(
            ImageRequest::new(
                model.clone(),
                "An intricate hand-drawn architectural cutaway of a lighthouse.",
            )
            .aspect("1:1")
            .resolution("2K")
            .provider_options(
                opencode_ai::providers::google::GoogleInteractionsImageOptions {
                    response_format: Some(json!({ "mime_type": "image/jpeg" })),
                    generation_config: Some(json!({ "thinking_level": "high" })),
                    ..Default::default()
                },
            ),
        )
        .await
        .unwrap();
    client.image().cancel(&model, &job.id).await.unwrap();
    transport.assert_exhausted();
}
