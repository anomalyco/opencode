//! Building plain media requests across all modalities — mirrors `packages/ai/examples/media/requests.ts`.

#[cfg(all(
    feature = "openai",
    feature = "assemblyai",
    feature = "deepgram",
    feature = "xai",
    feature = "image",
    feature = "speech",
    feature = "transcription",
    feature = "video",
    feature = "embedding",
    feature = "decision",
))]
mod example {
    use bytes::Bytes;
    use opencode_ai::providers::{assemblyai, deepgram, openai, xai};
    use opencode_ai::{
        ApiKind, DecisionPart, DecisionQuestion, DecisionRequest, EmbeddingRequest, ImageRequest,
        MediaAsset, SpeechRequest, TranscriptionRequest, VideoRequest,
    };
    use serde_json::json;

    pub fn build_requests() -> Vec<ApiKind> {
        let provider = openai::OpenAi::from_env();
        // #region requests
        let image = ImageRequest::new(provider.image("gpt-image-2"), "A lighthouse").aspect("16:9");
        let speech = SpeechRequest::new(
            deepgram::Deepgram::from_env().speech("aura-2-thalia-en"),
            "Hello",
        );
        let transcription = TranscriptionRequest::new(
            assemblyai::AssemblyAi::from_env().transcription("universal-3-5-pro"),
            MediaAsset::from_bytes(Bytes::from_static(&[0xff, 0xfb, 0x90, 0x00]), "audio/mpeg"),
        );
        let video = VideoRequest::new(
            xai::Xai::from_env().video("grok-imagine-video-1.5"),
            "A red balloon",
        )
        .duration(std::time::Duration::from_secs(2));
        let embedding =
            EmbeddingRequest::new(provider.embedding("text-embedding-3-small"), ["hello"]);
        let decision = DecisionRequest::new(
            provider.decision("gpt-6-luna"),
            [DecisionPart::json(json!({ "ticket": "Refund please" }))],
            [DecisionQuestion::predicate(
                "refund",
                "Is this a refund request?",
            )],
        );
        // Requests are plain structs: clone and tweak them before passing to `generate`.
        let wider = image.aspect("21:9");
        // #endregion
        vec![
            wider.model.kind(),
            speech.model.kind(),
            transcription.model.kind(),
            video.model.kind(),
            embedding.model.kind(),
            decision.model.kind(),
        ]
    }
}

#[cfg(all(
    feature = "openai",
    feature = "assemblyai",
    feature = "deepgram",
    feature = "xai",
    feature = "image",
    feature = "speech",
    feature = "transcription",
    feature = "video",
    feature = "embedding",
    feature = "decision",
))]
fn main() -> opencode_ai::Result<()> {
    println!("{:?}", example::build_requests());
    Ok(())
}

#[cfg(not(all(
    feature = "openai",
    feature = "assemblyai",
    feature = "deepgram",
    feature = "xai",
    feature = "image",
    feature = "speech",
    feature = "transcription",
    feature = "video",
    feature = "embedding",
    feature = "decision",
)))]
fn main() {}

#[cfg(all(
    test,
    feature = "openai",
    feature = "assemblyai",
    feature = "deepgram",
    feature = "xai",
    feature = "image",
    feature = "speech",
    feature = "transcription",
    feature = "video",
    feature = "embedding",
    feature = "decision",
))]
mod tests {
    use opencode_ai::ApiKind;

    #[test]
    fn builds_all_media_request_kinds() {
        assert_eq!(
            super::example::build_requests(),
            vec![
                ApiKind::Image,
                ApiKind::Speech,
                ApiKind::Transcription,
                ApiKind::Video,
                ApiKind::Embedding,
                ApiKind::Decision,
            ]
        );
    }
}
