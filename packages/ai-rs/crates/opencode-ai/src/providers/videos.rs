//! Video provider constructors covering every `@opencode/ai` video entrypoint.
//!
//! Mirrors `packages/ai/src/providers/*/videos.ts` for xAI, Google, MiniMax, OpenRouter,
//! Volcengine, and BytePlus without colliding with parallel language provider PRs.

use crate::protocols::{
    google_interactions_video, minimax_video, openrouter_video, seedance_video, xai_video,
};
use crate::provider::{AuthSource, Provider};

/// xAI Video provider (`https://api.x.ai/v1`, `XAI_API_KEY`).
pub fn xai() -> Provider {
    Provider::builder("xai")
        .base_url(xai_video::DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env(["XAI_API_KEY"]))
        .api(xai_video::api())
        .build()
        .expect("xai video provider definition is valid")
}

/// Google Interactions Video provider (`https://generativelanguage.googleapis.com/v1beta`, `x-goog-api-key`).
pub fn google() -> Provider {
    Provider::builder("google")
        .base_url(google_interactions_video::DEFAULT_BASE_URL)
        .auth(AuthSource::header_env(
            "x-goog-api-key",
            [
                "GOOGLE_GENERATIVE_AI_API_KEY",
                "GEMINI_API_KEY",
                "GOOGLE_API_KEY",
            ],
        ))
        .api(google_interactions_video::api())
        .build()
        .expect("google video provider definition is valid")
}

/// MiniMax Video (H3 v2) provider (`https://api.minimax.io`, `MINIMAX_API_KEY`).
pub fn minimax() -> Provider {
    Provider::builder("minimax")
        .base_url(minimax_video::DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env(["MINIMAX_API_KEY"]))
        .api(minimax_video::api())
        .build()
        .expect("minimax video provider definition is valid")
}

/// OpenRouter Video provider (`https://openrouter.ai/api/v1`, `OPENROUTER_API_KEY`).
pub fn openrouter() -> Provider {
    Provider::builder("openrouter")
        .base_url(openrouter_video::DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env(["OPENROUTER_API_KEY"]))
        .api(openrouter_video::api())
        .build()
        .expect("openrouter video provider definition is valid")
}

/// Volcengine Ark Seedance Video provider (`https://ark.cn-beijing.volces.com/api/v3`, `ARK_API_KEY`).
pub fn volcengine() -> Provider {
    Provider::builder("volcengine")
        .base_url(seedance_video::VOLCENGINE_BASE_URL)
        .auth(AuthSource::bearer_env(["ARK_API_KEY"]))
        .api(seedance_video::api())
        .build()
        .expect("volcengine video provider definition is valid")
}

/// BytePlus ModelArk Seedance Video provider (`https://ark.ap-southeast.bytepluses.com/api/v3`, `BYTEPLUS_API_KEY`).
pub fn byteplus() -> Provider {
    Provider::builder("byteplus")
        .base_url(seedance_video::BYTEPLUS_BASE_URL)
        .auth(AuthSource::bearer_env(["BYTEPLUS_API_KEY"]))
        .api(seedance_video::api())
        .build()
        .expect("byteplus video provider definition is valid")
}
