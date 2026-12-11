//! BytePlus ModelArk provider (`byteplus::provider()`).

use crate::provider::{AuthSource, Provider};

pub(crate) const DEFAULT_BASE_URL: &str = crate::protocols::seedance_video::BYTEPLUS_BASE_URL;

pub use crate::protocols::seedance_video::SeedanceVideoOptions;

/// Build the BytePlus ModelArk provider targeting `https://ark.ap-southeast.bytepluses.com/api/v3` with `BYTEPLUS_API_KEY`.
pub fn provider() -> Provider {
    Provider::builder("byteplus")
        .base_url(DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env(["BYTEPLUS_API_KEY"]))
        .api(crate::protocols::seedance_video::api())
        .build_builtin()
}
