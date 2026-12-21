//! Chromium-family cookie reader and OS-key decryption (`profile/chromium.ts`).
//!
//! - Windows: `v10`/`v11` AES-256-GCM via `ring::aead` (key unwrapped from `Local State` via DPAPI);
//!   `v20` app-bound encryption reported cleanly as `Protected`.
//! - macOS & Linux: `v10`/`v11` AES-128-CBC via `aes128` + `ring::pbkdf2::PBKDF2_HMAC_SHA1`.
//! - Chromium DB v24+: strips the 32-byte `SHA256(host)` prefix before UTF-8 decoding.
//! - Skips CHIPS partitioned cookies (`top_frame_site_key` non-empty) and counts damaged rows.

use std::num::NonZeroU32;
use std::path::Path;

use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::digest::{SHA256, digest};
use ring::pbkdf2;

use super::aes128::decrypt_cbc_pkcs7;
use super::database::{SnapshotScratch, snapshot_database};
use super::electron::is_probe_cookie_row;
use super::format::chromium_time;
use super::sources::zeroize_bytes;
use super::{CookieHost, CookieRead, ImportFailure};
use crate::protocol::{CookieSameSite, WireCookie};

#[derive(Clone)]
pub enum ChromiumKey {
    Gcm([u8; 32]),
    Cbc { v10: [u8; 16], v11: Vec<[u8; 16]> },
}

#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
#[derive(Default, Clone, Copy, Debug)]
pub(super) struct ChromiumDecryptStats {
    pub v10_decrypted: usize,
    pub v11_seen: usize,
    pub v11_decrypted: usize,
}

impl Drop for ChromiumKey {
    fn drop(&mut self) {
        match self {
            Self::Gcm(k) => zeroize_bytes(k),
            Self::Cbc { v10, v11 } => {
                zeroize_bytes(v10);
                v11.resize(v11.capacity(), [0u8; 16]);
                for k in v11.iter_mut() {
                    zeroize_bytes(k);
                }
            }
        }
    }
}

fn wipe_vec(buf: &mut Vec<u8>) {
    buf.resize(buf.capacity(), 0);
    zeroize_bytes(buf.as_mut_slice());
    buf.clear();
}

#[derive(Debug, PartialEq, Eq)]
pub enum Decrypted {
    Value(String),
    Protected,
    Failed,
}

const WELL_FORMED: &str = "\
typeof(host_key) = 'text' AND \
typeof(name) = 'text' AND \
typeof(value) = 'text' AND \
typeof(encrypted_value) = 'blob' AND \
typeof(path) = 'text' AND \
typeof(expires_utc) = 'integer' AND \
typeof(has_expires) = 'integer' AND \
typeof(is_secure) = 'integer' AND \
typeof(is_httponly) = 'integer' AND \
typeof(samesite) = 'integer' AND \
typeof(top_frame_site_key) IN ('text', 'null')";

/// Derives Chromium's AES-128-CBC key from a Safe Storage password (1003 rounds on macOS, 1 on Linux).
pub fn derive_cbc_key(password: &[u8], iterations: u32) -> [u8; 16] {
    let mut out = [0u8; 16];
    let Some(iters) = NonZeroU32::new(iterations.max(1)) else {
        return out;
    };
    pbkdf2::derive(pbkdf2::PBKDF2_HMAC_SHA1, iters, b"saltysalt", password, &mut out);
    out
}

/// Decrypts one Chromium `encrypted_value` blob, stripping the DB v24+ `SHA256(host)` prefix.
pub fn decrypt_chromium(encrypted: &[u8], key: &ChromiumKey, host: &str) -> Decrypted {
    let mut preferred = 0usize;
    decrypt_chromium_with_meta(encrypted, key, host, 0, &mut preferred)
}

fn decrypt_v11(
    ciphertext: &[u8],
    candidates: &[[u8; 16]],
    host: &str,
    meta_version: i64,
    preferred_idx: &mut usize,
) -> Decrypted {
    if candidates.is_empty() {
        return Decrypted::Failed;
    }
    let host_hash = digest(&SHA256, host.as_bytes());
    let start = (*preferred_idx).min(candidates.len() - 1);
    let mut fallback: Option<(usize, String)> = None;
    for offset in 0..candidates.len() {
        let idx = (start + offset) % candidates.len();
        let Some(mut plain) = decrypt_cbc_pkcs7(&candidates[idx], &[0x20u8; 16], ciphertext) else {
            continue;
        };
        if plain.len() >= 32 && plain[..32] == *host_hash.as_ref() {
            if let Ok(value) = std::str::from_utf8(&plain[32..]) {
                let owned = value.to_owned();
                wipe_vec(&mut plain);
                *preferred_idx = idx;
                return Decrypted::Value(owned);
            }
        } else if meta_version < 24
            && fallback.is_none()
            && !plain.iter().any(u8::is_ascii_control)
            && let Ok(value) = std::str::from_utf8(&plain)
        {
            fallback = Some((idx, value.to_owned()));
        }
        wipe_vec(&mut plain);
    }
    if let Some((idx, owned)) = fallback {
        *preferred_idx = idx;
        Decrypted::Value(owned)
    } else {
        Decrypted::Failed
    }
}

fn decrypt_chromium_with_meta(
    encrypted: &[u8],
    key: &ChromiumKey,
    host: &str,
    meta_version: i64,
    preferred_v11_idx: &mut usize,
) -> Decrypted {
    if encrypted.len() < 3 {
        return Decrypted::Failed;
    }
    let prefix = &encrypted[..3];
    if prefix == b"v20" {
        return Decrypted::Protected;
    }
    if prefix != b"v10" && prefix != b"v11" {
        return Decrypted::Failed;
    }
    let bytes = match key {
        ChromiumKey::Gcm(raw_key) => decrypt_gcm(raw_key, encrypted),
        ChromiumKey::Cbc { v10, v11 } => {
            if prefix == b"v11" {
                return decrypt_v11(&encrypted[3..], v11, host, meta_version, preferred_v11_idx);
            }
            decrypt_cbc_pkcs7(v10, &[0x20u8; 16], &encrypted[3..])
        }
    };
    let Some(mut plain) = bytes else {
        return Decrypted::Failed;
    };
    let host_hash = digest(&SHA256, host.as_bytes());
    let text_bytes = if plain.len() >= 32 && plain[..32] == *host_hash.as_ref() {
        &plain[32..]
    } else {
        &plain[..]
    };
    let result = match std::str::from_utf8(text_bytes) {
        Ok(value) => Decrypted::Value(value.to_owned()),
        Err(_) => Decrypted::Failed,
    };
    wipe_vec(&mut plain);
    result
}

fn decrypt_gcm(raw_key: &[u8; 32], encrypted: &[u8]) -> Option<Vec<u8>> {
    // 3-byte version ("v10"/"v11") + 12-byte nonce + ciphertext + 16-byte tag.
    if encrypted.len() < 3 + 12 + 16 {
        return None;
    }
    let unbound = UnboundKey::new(&AES_256_GCM, raw_key).ok()?;
    let key = LessSafeKey::new(unbound);
    let nonce = Nonce::try_assume_unique_for_key(&encrypted[3..15]).ok()?;
    let mut in_out = encrypted[15..].to_vec();
    let plain = key
        .open_in_place(nonce, Aad::empty(), &mut in_out)
        .ok()
        .map(|p| p.to_vec());
    wipe_vec(&mut in_out);
    plain
}

/// Reads only the plain-text host & timestamp columns for the Choose-sites list (zero decryption,
/// never asks for DPAPI/Keychain).
pub fn read_chromium_hosts(
    database: &Path,
    scratch: &SnapshotScratch,
) -> Result<Vec<CookieHost>, ImportFailure> {
    snapshot_database(database, scratch, |conn| {
        let mut stmt = conn.prepare(
            "SELECT host_key, expires_utc, has_expires, last_access_utc \
             FROM cookies \
             WHERE (top_frame_site_key IS NULL OR top_frame_site_key = '') \
               AND typeof(host_key) = 'text'",
        )?;
        let rows = stmt.query_map([], |row| {
            let host: String = row.get(0)?;
            let expires_utc: i64 = row.get(1)?;
            let has_expires: i64 = row.get(2)?;
            let last_access_utc: i64 = row.get(3)?;
            Ok(CookieHost {
                host,
                expires: if has_expires != 0 {
                    chromium_time(expires_utc)
                } else {
                    None
                },
                used: chromium_time(last_access_utc).unwrap_or(0.0),
            })
        })?;
        rows.collect()
    })
}

struct ChromiumRow {
    host_key: String,
    name: String,
    value: String,
    encrypted_value: Vec<u8>,
    path: String,
    expires_utc: i64,
    has_expires: i64,
    is_secure: i64,
    is_httponly: i64,
    samesite: i64,
    top_frame_site_key: Option<String>,
}

/// Reads and decrypts a Chromium profile's cookie database from a private snapshot.
/// When `keep` is `Some`, only matching hosts are decrypted and counted.
#[inline]
pub fn read_chromium_cookies<F>(
    database: &Path,
    key: &ChromiumKey,
    scratch: &SnapshotScratch,
    mut keep: Option<F>,
) -> Result<CookieRead, ImportFailure>
where
    F: FnMut(&str) -> bool,
{
    read_chromium_cookies_in(
        database,
        key,
        scratch,
        keep.as_mut().map(|f| f as &mut dyn FnMut(&str) -> bool),
    )
    .map(|(read, _)| read)
}

#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
#[inline]
pub(super) fn read_chromium_cookies_with_stats<F>(
    database: &Path,
    key: &ChromiumKey,
    scratch: &SnapshotScratch,
    mut keep: Option<F>,
) -> Result<(CookieRead, ChromiumDecryptStats), ImportFailure>
where
    F: FnMut(&str) -> bool,
{
    read_chromium_cookies_in(
        database,
        key,
        scratch,
        keep.as_mut().map(|f| f as &mut dyn FnMut(&str) -> bool),
    )
}

#[inline(never)]
fn read_chromium_cookies_in(
    database: &Path,
    key: &ChromiumKey,
    scratch: &SnapshotScratch,
    mut keep: Option<&mut dyn FnMut(&str) -> bool>,
) -> Result<(CookieRead, ChromiumDecryptStats), ImportFailure> {
    let (rows, damaged, meta_version) = snapshot_database(database, scratch, |conn| {
        let mut stmt = conn.prepare(&format!(
            "SELECT host_key, name, value, encrypted_value, path, expires_utc, \
                    has_expires, is_secure, is_httponly, samesite, top_frame_site_key \
             FROM cookies WHERE {WELL_FORMED}"
        ))?;
        let good = stmt
            .query_map([], |row| {
                Ok(ChromiumRow {
                    host_key: row.get(0)?,
                    name: row.get(1)?,
                    value: row.get(2)?,
                    encrypted_value: row.get(3)?,
                    path: row.get(4)?,
                    expires_utc: row.get(5)?,
                    has_expires: row.get(6)?,
                    is_secure: row.get(7)?,
                    is_httponly: row.get(8)?,
                    samesite: row.get(9)?,
                    top_frame_site_key: row.get(10)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut bad_stmt = conn.prepare(&format!(
            "SELECT CASE WHEN typeof(host_key) = 'text' THEN host_key END FROM cookies WHERE NOT ({WELL_FORMED})"
        ))?;
        let bad = bad_stmt
            .query_map([], |row| row.get::<_, Option<String>>(0))?
            .collect::<Result<Vec<_>, _>>()?;

        let version: i64 = conn
            .query_row(
                "SELECT CAST(value AS INTEGER) FROM meta WHERE key = 'version'",
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);

        Ok((good, bad, version))
    })?;

    let mut failed = 0u32;
    for host in damaged {
        let count_it = match (&mut keep, host.as_deref()) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(pred), Some(h)) => pred(h),
        };
        if count_it {
            failed = failed.saturating_add(1);
        }
    }

    let mut out = CookieRead {
        cookies: Vec::new(),
        protected: 0,
        failed,
        skipped: 0,
    };
    let mut stats = ChromiumDecryptStats::default();
    let mut preferred_v11_idx = 0usize;

    for row in rows {
        if let Some(pred) = keep.as_mut()
            && !pred(&row.host_key)
        {
            continue;
        }
        if row
            .top_frame_site_key
            .as_deref()
            .is_some_and(|s| !s.is_empty())
        {
            out.skipped = out.skipped.saturating_add(1);
            continue;
        }
        let is_probe = is_probe_cookie_row(&row.host_key, &row.name);
        let has_plain = !row.value.is_empty() || row.encrypted_value.is_empty();
        let count_v10 = !is_probe && !has_plain && row.encrypted_value.starts_with(b"v10");
        let count_v11 = !is_probe && !has_plain && row.encrypted_value.starts_with(b"v11");
        if count_v11 {
            stats.v11_seen = stats.v11_seen.saturating_add(1);
        }
        let val = if has_plain {
            Decrypted::Value(row.value)
        } else {
            decrypt_chromium_with_meta(
                &row.encrypted_value,
                key,
                &row.host_key,
                meta_version,
                &mut preferred_v11_idx,
            )
        };
        let value = match val {
            Decrypted::Value(v) => {
                if count_v11 {
                    stats.v11_decrypted = stats.v11_decrypted.saturating_add(1);
                } else if count_v10 {
                    stats.v10_decrypted = stats.v10_decrypted.saturating_add(1);
                }
                v
            }
            Decrypted::Protected => {
                out.protected = out.protected.saturating_add(1);
                continue;
            }
            Decrypted::Failed => {
                out.failed = out.failed.saturating_add(1);
                continue;
            }
        };
        let same_site = match row.samesite {
            0 => CookieSameSite::NoRestriction,
            1 => CookieSameSite::Lax,
            2 => CookieSameSite::Strict,
            _ => CookieSameSite::Unspecified,
        };
        out.cookies.push(WireCookie {
            host: row.host_key,
            name: row.name,
            value,
            path: if row.path.is_empty() {
                "/".to_owned()
            } else {
                row.path
            },
            secure: row.is_secure != 0,
            http_only: row.is_httponly != 0,
            expires: if row.has_expires != 0 {
                chromium_time(row.expires_utc)
            } else {
                None
            },
            same_site,
        });
    }

    Ok((out, stats))
}
