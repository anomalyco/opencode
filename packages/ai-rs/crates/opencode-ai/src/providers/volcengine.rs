//! Volcengine Ark provider (`volcengine::provider()`).

use crate::provider::{AuthSource, Provider};

pub(crate) const DEFAULT_BASE_URL: &str = crate::protocols::seedance_video::VOLCENGINE_BASE_URL;

pub use crate::protocols::seedance_video::SeedanceVideoOptions;

/// Build the Volcengine Ark provider targeting `https://ark.cn-beijing.volces.com/api/v3` with `ARK_API_KEY`.
pub fn provider() -> Provider {
    Provider::builder("volcengine")
        .base_url(DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env(["ARK_API_KEY"]))
        .api(crate::protocols::seedance_video::api())
        .build_builtin()
}
