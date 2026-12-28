//! Volcengine Ark provider ([`Volcengine`]).

use crate::provider::{AuthSource, Provider};

pub(crate) const DEFAULT_BASE_URL: &str = crate::protocols::seedance_video::VOLCENGINE_BASE_URL;

pub use crate::protocols::seedance_video::SeedanceVideoOptions;

define_provider_handle! {
    /// Typed Volcengine Ark provider handle serving Seedance video generation.
    pub struct Volcengine;
}
impl_provider_default_from_env!(Volcengine);
impl_provider_video!(Volcengine);

impl Volcengine {
    /// Build the Volcengine Ark provider targeting
    /// `https://ark.cn-beijing.volces.com/api/v3` with `ARK_API_KEY`.
    pub fn from_env() -> Self {
        let pb = Provider::builder("volcengine")
            .base_url(DEFAULT_BASE_URL)
            .auth(AuthSource::bearer_env(["ARK_API_KEY"]))
            .api(crate::protocols::seedance_video::api());
        #[cfg(feature = "catalog")]
        let pb = pb.catalog(crate::catalog::volcengine().clone());
        Self::from_provider(pb.build_builtin())
    }
}
