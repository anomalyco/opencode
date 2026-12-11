//! Provider authentication helpers (AWS SigV4, Google ADC / OAuth2, ...).

#[cfg(feature = "amazon-bedrock")]
pub mod aws_sigv4;
#[cfg(feature = "google-vertex")]
pub(crate) mod google_adc;
