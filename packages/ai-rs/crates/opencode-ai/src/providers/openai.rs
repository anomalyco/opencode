//! OpenAI provider (`openai::provider()`, `openai::builder()`).

use crate::protocols::openai_chat;
#[cfg(feature = "speech")]
use crate::protocols::openai_speech;
#[cfg(feature = "transcription")]
use crate::protocols::openai_transcription;
use crate::provider::{AuthSource, Provider};
use crate::secret::Secret;

#[cfg(feature = "speech")]
pub use crate::protocols::openai_speech::OpenAiSpeechOptions;
#[cfg(feature = "transcription")]
pub use crate::protocols::openai_transcription::OpenAiTranscriptionOptions;

pub const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";

/// Build the default OpenAI provider reading `OPENAI_API_KEY` lazily on each request.
pub fn provider() -> Provider {
    builder().build()
}

/// Start configuring an OpenAI provider (`organization`, `project`, `query_param`, `base_url`, ...).
pub fn builder() -> OpenAiProviderBuilder {
    OpenAiProviderBuilder::default()
}

#[derive(Debug, Clone, Default)]
pub struct OpenAiProviderBuilder {
    base_url: Option<String>,
    api_key: Option<Secret>,
    organization: Option<String>,
    project: Option<String>,
    headers: Vec<(String, String)>,
    query: Vec<(String, String)>,
}

impl OpenAiProviderBuilder {
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }

    pub fn api_key(mut self, key: impl Into<Secret>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    pub fn organization(mut self, organization: impl Into<String>) -> Self {
        self.organization = Some(organization.into());
        self
    }

    pub fn project(mut self, project: impl Into<String>) -> Self {
        self.project = Some(project.into());
        self
    }

    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn query_param(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.query.push((name.into(), value.into()));
        self
    }

    pub fn build(self) -> Provider {
        let auth = match self.api_key {
            Some(key) => AuthSource::bearer(key),
            None => AuthSource::bearer_env(["OPENAI_API_KEY"]),
        };
        let mut pb = Provider::builder("openai")
            .base_url(self.base_url.unwrap_or_else(|| DEFAULT_BASE_URL.to_owned()))
            .auth(auth)
            .api(openai_chat::api());

        #[cfg(feature = "speech")]
        {
            pb = pb.api(openai_speech::api());
        }
        #[cfg(feature = "transcription")]
        {
            pb = pb.api(openai_transcription::api());
        }

        if let Some(org) = self.organization {
            pb = pb.header("openai-organization", org);
        }
        if let Some(proj) = self.project {
            pb = pb.header("openai-project", proj);
        }
        for (k, v) in self.headers {
            pb = pb.header(k, v);
        }
        for (k, v) in self.query {
            pb = pb.query_param(k, v);
        }

        pb.build().expect("openai provider definition is valid")
    }
}
