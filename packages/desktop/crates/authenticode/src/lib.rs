//! Windows Authenticode verification (`WinVerifyTrust` + fast startup `CryptQueryObject`)
//! delegating to `rune_update::authenticode`, plus Anomaly Innovations' publisher allowlist.
#![cfg(windows)]
#![forbid(unsafe_code)]

use std::path::Path;

pub use rune_update::authenticode::{policy_matches, verify_embedded_signer, verify_file};

/// Primary Azure Artifact Signing publisher CN currently emitted on signed releases.
pub const LEGACY_PUBLISHER: &str = "Anomaly Innovations, Inc https://anoma.ly/";
/// Clean publisher CN accepted alongside [`LEGACY_PUBLISHER`] during cert rotation.
pub const CLEAN_PUBLISHER: &str = "Anomaly Innovations, Inc";
/// All publisher CNs trusted for Anomaly Innovations signed binaries.
pub const ACCEPTED_PUBLISHERS: &[&str] = &[LEGACY_PUBLISHER, CLEAN_PUBLISHER];

/// Either Anomaly publisher satisfies an Anomaly rule. Other publishers must match exactly.
pub fn publisher_matches(actual: &str, expected: &str) -> bool {
    actual == expected
        || (ACCEPTED_PUBLISHERS.contains(&expected) && ACCEPTED_PUBLISHERS.contains(&actual))
}

/// Returns the trusted signer CN of `path` via `WinVerifyTrust`, or why Windows rejected it.
pub fn signer(path: &Path) -> Result<String, String> {
    rune_update::authenticode::signer(path).map_err(|e| e.to_string())
}

/// Returns the subject CN of the embedded PKCS#7 signature in `path` when its certificate chains
/// to a root Windows trusts, without hashing the full file.
pub fn embedded_signer(path: &Path) -> Option<String> {
    rune_update::authenticode::embedded_signer(path)
}
