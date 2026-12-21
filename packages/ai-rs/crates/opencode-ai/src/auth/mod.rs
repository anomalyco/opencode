//! Provider authentication helpers (AWS SigV4, Google ADC / OAuth2, ...).

#[cfg(feature = "amazon-bedrock")]
pub(crate) mod aws_sigv4;
#[cfg(feature = "google-vertex")]
pub(crate) mod google_adc;

#[cfg(feature = "amazon-bedrock")]
pub use aws_sigv4::{AwsAuthMode, AwsCredentialProvider, AwsCredentialSource, AwsCredentials};
#[cfg(feature = "google-vertex")]
pub use google_adc::{AdcCredentials, GoogleAdcAuth};
