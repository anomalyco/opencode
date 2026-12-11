//! Media assets, I/O helpers & multimodal prompts — mirrors `packages/ai/examples/media/inputs.ts`.

use std::path::Path;

use futures_util::StreamExt;
use opencode_ai::providers::openai;
use opencode_ai::{Client, MediaAsset, MediaPart, Request, Result, TextPart, UserContentPart};

async fn run(
    client: &Client,
    provider: openai::OpenAi,
    photo_path: &Path,
    copy_path: &Path,
) -> Result<(usize, String)> {
    // #region assets
    // One asset type for messages, tool results and media requests.
    // Sniffed from magic bytes, else from the extension.
    let photo = client.file(photo_path).await?;
    let bytes = client.bytes(&photo).await?;

    let _same = [
        MediaAsset::bytes(bytes, "image/jpeg"),
        MediaAsset::base64(client.base64(&photo).await?, "image/jpeg"),
        MediaAsset::from_data_url(&client.data_url(&photo).await?)?,
    ];
    // Downloads lazily on read; provider refs forward only to the matching provider.
    let _remote = MediaAsset::url("https://example.com/receipt.png", "image/png");
    let _stored = MediaAsset::provider_ref("openai", "file_123", "application/pdf");

    let mut streamed = 0usize;
    let mut chunks = client.chunks(&photo).await?;
    while let Some(chunk) = chunks.next().await {
        streamed += chunk?.len();
    }
    let owned = client.materialize(&photo).await?;
    client.write(&owned, copy_path).await?;
    // #endregion

    // #region media-prompt
    // Message media parts take a `MediaAsset` directly.
    let description = client
        .text(Request::prompt_parts(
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
