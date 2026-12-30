//! Media assets, I/O helpers & multimodal prompts — mirrors `packages/ai/examples/media/inputs.ts`.

use std::path::Path;

use futures_util::StreamExt;
use opencode_ai::providers::openai;
use opencode_ai::{Client, MediaAsset, MediaPart, Result, TextPart, TextRequest, UserContentPart};

async fn run(
    client: &Client,
    provider: openai::OpenAi,
    photo_path: &Path,
    copy_path: &Path,
) -> Result<(usize, String)> {
    // #region assets
    // One asset type for messages, tool results and media requests.
    // Sniffed from magic bytes, else from the extension.
    let photo = MediaAsset::from_file(photo_path).await?;
    let bytes = photo.bytes(client).await?;

    let _same = [
        MediaAsset::from_bytes(bytes, "image/jpeg"),
        MediaAsset::from_base64(photo.base64(client).await?, "image/jpeg"),
        MediaAsset::from_data_url(&photo.data_url(client).await?)?,
    ];
    // Downloads lazily on read; provider refs forward only to the matching provider.
    let _remote = MediaAsset::from_url("https://example.com/receipt.png").media_type("image/png");
    let _stored = MediaAsset::from_provider_ref("openai", "file_123").media_type("application/pdf");

    let mut streamed = 0usize;
    let mut chunks = photo.chunks(client).await?;
    while let Some(chunk) = chunks.next().await {
        streamed += chunk?.len();
    }
    let owned = photo.materialize(client).await?;
    owned.write(client, copy_path).await?;
    // #endregion

    // #region media-prompt
    // Message media parts take a `MediaAsset` directly.
    let description = client
        .text(TextRequest::prompt_parts(
            provider.model("gpt-4.1-mini"),
            [
                UserContentPart::Text(TextPart::new("Describe this image in five words.")),
                UserContentPart::Media(MediaPart::new(photo)),
            ],
        ))
        .await?;
    // #endregion

    Ok((streamed, description))
}

#[tokio::main]
async fn main() -> Result<()> {
    let photo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../ai/examples/assets/photo.jpg");
    let copy = std::env::temp_dir().join("opencode-ai-photo-copy.jpg");
    let (streamed, description) = run(
        &Client::default_http(),
        openai::OpenAi::from_env(),
        &photo,
        &copy,
    )
    .await?;
    println!("streamed={streamed} description={description:?}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai::providers::openai;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn replays_media_inputs_example() {
        let transport = CassetteTransport::load("examples/media/inputs", ReplayOptions::default())
            .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let photo =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../ai/examples/assets/photo.jpg");
        let copy =
            std::env::temp_dir().join(format!("opencode-ai-photo-copy-{}.jpg", std::process::id()));
        let (streamed, description) = super::run(
            &client,
            openai::OpenAi::from_env().api_key("fixture"),
            &photo,
            &copy,
        )
        .await
        .unwrap();
        let _ = std::fs::remove_file(&copy);
        assert!(streamed > 0);
        assert!(!description.is_empty());
        transport.assert_exhausted();
    }
}
