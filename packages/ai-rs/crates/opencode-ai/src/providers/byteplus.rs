//! BytePlus ModelArk provider ([`BytePlus`]).

use crate::provider::{AuthSource, Provider};

pub(crate) const DEFAULT_BASE_URL: &str = crate::protocols::seedance_video::BYTEPLUS_BASE_URL;

pub use crate::protocols::seedance_video::SeedanceVideoOptions;

define_provider_handle! {
    /// Typed BytePlus ModelArk provider handle serving Seedance video generation.
    pub struct BytePlus;
}
impl_provider_default_from_env!(BytePlus);
impl_provider_video!(BytePlus);

impl BytePlus {
    /// Build the BytePlus ModelArk provider targeting
    /// `https://ark.ap-southeast.bytepluses.com/api/v3` with `BYTEPLUS_API_KEY`.
    pub fn from_env() -> Self {
        let pb = Provider::builder("byteplus")
            .base_url(DEFAULT_BASE_URL)
            .auth(AuthSource::bearer_env(["BYTEPLUS_API_KEY"]))
            .api(crate::protocols::seedance_video::api());
        #[cfg(feature = "catalog")]
        let pb = pb.catalog(crate::catalog::byteplus().clone());
        Self::from_provider(pb.build_builtin())
    }
}
