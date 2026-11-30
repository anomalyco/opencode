//! OS-backed per-plugin encrypted keyring storage (`Secrets` service).
//!
//! Strictly namespaced per plugin (`opencode.plugin.<id>`) and fail-closed: NEVER falls back to
//! plaintext files, SQLite, or environment variables, and NEVER passes secret values via command
//! arguments or environment variables.

#[cfg(windows)]
#[allow(unsafe_code)]
mod backend {
    use windows_sys::Win32::Security::Credentials::{
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW, CredWriteW,
    };

    use super::MAX_SECRET_BYTES as MAX_WIN_CRED_BYTES;

    fn target_wide(service: &str, key: &str) -> Vec<u16> {
        format!("{service}/{key}").encode_utf16().chain([0]).collect()
    }

    fn user_wide(key: &str) -> Vec<u16> {
        key.encode_utf16().chain([0]).collect()
    }

    pub fn available() -> bool {
        true
    }

    pub fn get(service: &str, key: &str) -> Option<String> {
        let target = target_wide(service, key);
        let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: `target` is NUL-terminated UTF-16; `cred` receives a Win32-allocated pointer
        // freed unconditionally with `CredFree` on success.
        let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &raw mut cred) };
        if ok == 0 || cred.is_null() {
            return None;
        }
        // SAFETY: `cred` is valid for the duration of this block and `CredentialBlob` has
        // `CredentialBlobSize` bytes when non-null.
        let result = unsafe {
            let c = &*cred;
            if c.CredentialBlob.is_null() || c.CredentialBlobSize == 0 {
                Some(String::new())
            } else {
                let slice = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize);
                std::str::from_utf8(slice).ok().map(str::to_owned)
            }
        };
        // SAFETY: `cred` was allocated by `CredReadW`.
        unsafe { CredFree(cred.cast()) };
        result
    }

    pub fn set(service: &str, key: &str, value: &str) -> bool {
        let bytes = value.as_bytes();
        if bytes.len() > MAX_WIN_CRED_BYTES {
            return false;
        }
        let mut target = target_wide(service, key);
        let mut user = user_wide(key);
        let mut blob = bytes.to_vec();
        // SAFETY: `CREDENTIALW` is a plain C struct safe to zero-initialize.
        let mut cred: CREDENTIALW = unsafe { std::mem::zeroed() };
        cred.Type = CRED_TYPE_GENERIC;
        cred.TargetName = target.as_mut_ptr();
        cred.UserName = user.as_mut_ptr();
        cred.Persist = CRED_PERSIST_LOCAL_MACHINE;
        cred.CredentialBlobSize = blob.len() as u32;
        cred.CredentialBlob = if blob.is_empty() { std::ptr::null_mut() } else { blob.as_mut_ptr() };
        // SAFETY: `cred` holds valid pointers to stack-owned UTF-16/byte buffers alive across the
        // synchronous `CredWriteW` call.
        unsafe { CredWriteW(&raw mut cred, 0) != 0 }
    }

    pub fn delete(service: &str, key: &str) -> bool {
        let target = target_wide(service, key);
        // SAFETY: `target` is NUL-terminated UTF-16.
        unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) != 0 }
    }
}

#[cfg(target_os = "macos")]
mod backend {
    use std::io::Write as _;
    use std::path::Path;
    use std::process::{Command, Stdio};

    const SECURITY_BIN: &str = "/usr/bin/security";

    pub fn available() -> bool {
        Path::new(SECURITY_BIN).is_file()
    }

    /// Quotes an ASCII-safe argument for `security -i` interactive stdin commands.
    fn quote_interactive(s: &str) -> Option<String> {
        if s.chars().any(|c| matches!(c, '\0' | '\r' | '\n' | '"' | '\\')) {
            return None;
        }
        Some(format!("\"{s}\""))
    }

    pub fn get(service: &str, key: &str) -> Option<String> {
        let out = Command::new(SECURITY_BIN)
            .args(["find-generic-password", "-s", service, "-a", key, "-w"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let raw = String::from_utf8(out.stdout).ok()?;
        super::decode_envelope(raw.trim())
    }

    pub fn set(service: &str, key: &str, value: &str) -> bool {
        let Some(svc_q) = quote_interactive(service) else { return false };
        let Some(key_q) = quote_interactive(key) else { return false };
        let encoded = super::encode_envelope(value);
        let mut child = match Command::new(SECURITY_BIN)
            .arg("-i")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(_) => return false,
        };
        if let Some(mut stdin) = child.stdin.take() {
            // Pass the secret exclusively via stdin so it never appears in process argv.
            let line = format!("add-generic-password -U -s {svc_q} -a {key_q} -w {encoded}\n");
            if stdin.write_all(line.as_bytes()).is_err() {
                child.kill().ok();
                child.wait().ok();
                return false;
            }
        }
        child.wait().is_ok_and(|s| s.success())
    }

    pub fn delete(service: &str, key: &str) -> bool {
        Command::new(SECURITY_BIN)
            .args(["delete-generic-password", "-s", service, "-a", key])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
}

#[cfg(target_os = "linux")]
mod backend {
    use std::io::Write as _;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::sync::OnceLock;

    fn find_secret_tool() -> Option<&'static Path> {
        static BIN: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
        BIN.get_or_init(|| {
            let path = std::env::var_os("PATH")?;
            std::env::split_paths(&path)
                .map(|dir| dir.join("secret-tool"))
                .find(|p| p.is_file())
        })
        .as_deref()
    }

    fn has_session_bus() -> bool {
        if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some_and(|v| !v.is_empty()) {
            return true;
        }
        if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
            return Path::new(&dir).join("bus").exists();
        }
        false
    }

    pub fn available() -> bool {
        find_secret_tool().is_some() && has_session_bus()
    }

    pub fn get(service: &str, key: &str) -> Option<String> {
        let bin = find_secret_tool()?;
        if !has_session_bus() {
            return None;
        }
        let out = Command::new(bin)
            .args(["lookup", "--", "service", service, "account", key])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let raw = String::from_utf8(out.stdout).ok()?;
        super::decode_envelope(raw.trim())
    }

    pub fn set(service: &str, key: &str, value: &str) -> bool {
        let Some(bin) = find_secret_tool() else { return false };
        if !has_session_bus() {
            return false;
        }
        let encoded = super::encode_envelope(value);
        let label = format!("OpenCode Plugin ({service})");
        let mut child = match Command::new(bin)
            .args(["store", "--label", &label, "--", "service", service, "account", key])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(_) => return false,
        };
        if let Some(mut stdin) = child.stdin.take() {
            if stdin.write_all(encoded.as_bytes()).is_err() {
                child.kill().ok();
                child.wait().ok();
                return false;
            }
        }
        child.wait().is_ok_and(|s| s.success())
    }

    pub fn delete(service: &str, key: &str) -> bool {
        let Some(bin) = find_secret_tool() else { return false };
        if !has_session_bus() {
            return false;
        }
        Command::new(bin)
            .args(["clear", "--", "service", service, "account", key])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod backend {
    pub fn available() -> bool {
        false
    }

    pub fn get(_service: &str, _key: &str) -> Option<String> {
        None
    }

    pub fn set(_service: &str, _key: &str, _value: &str) -> bool {
        false
    }

    pub fn delete(_service: &str, _key: &str) -> bool {
        false
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
const ENVELOPE_PREFIX: &str = "v1:";

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn encode_envelope(value: &str) -> String {
    use base64::Engine as _;
    format!("{ENVELOPE_PREFIX}{}", base64::engine::general_purpose::STANDARD.encode(value.as_bytes()))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn decode_envelope(raw: &str) -> Option<String> {
    use base64::Engine as _;
    let payload = raw.strip_prefix(ENVELOPE_PREFIX)?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(payload).ok()?;
    String::from_utf8(bytes).ok()
}

const MAX_PLUGIN_ID_LEN: usize = 128;
const MAX_KEY_LEN: usize = 128;
/// Uniform cross-platform maximum secret value size in bytes: matches Windows Credential Manager's
/// 2560-byte `CRED_MAX_CREDENTIAL_BLOB_SIZE` and stays safely below macOS `security -i`'s 4 KiB
/// interactive line buffer after base64 envelope encoding.
pub const MAX_SECRET_BYTES: usize = 2560;

/// Validates `plugin_id` and builds the isolated keyring service name `opencode.plugin.<id>`.
fn service_name(plugin_id: &str) -> Option<String> {
    if plugin_id.is_empty()
        || plugin_id.len() > MAX_PLUGIN_ID_LEN
        || plugin_id.starts_with('-')
        || !plugin_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        || plugin_id.contains("..")
    {
        return None;
    }
    Some(format!("opencode.plugin.{plugin_id}"))
}

/// Validates a secret key strictly to `[A-Za-z0-9._-]` (1..=128 bytes, no leading `-`, no `..`).
fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_KEY_LEN
        && !key.starts_with('-')
        && !key.contains("..")
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// True when an OS keyring backend is available on this platform.
pub fn available() -> bool {
    backend::available()
}

/// Reads a secret in `plugin_id`'s isolated namespace. Fail-closed on invalid input or backend error.
pub fn get(plugin_id: &str, key: &str) -> Option<String> {
    let service = service_name(plugin_id)?;
    if !valid_key(key) {
        return None;
    }
    backend::get(&service, key)
}

/// Stores a secret in `plugin_id`'s isolated namespace. Fail-closed on invalid input or backend error.
pub fn set(plugin_id: &str, key: &str, value: &str) -> bool {
    let Some(service) = service_name(plugin_id) else { return false };
    if !valid_key(key) || value.len() > MAX_SECRET_BYTES {
        return false;
    }
    backend::set(&service, key, value)
}

/// Deletes a secret in `plugin_id`'s isolated namespace.
pub fn delete(plugin_id: &str, key: &str) -> bool {
    let Some(service) = service_name(plugin_id) else { return false };
    if !valid_key(key) {
        return false;
    }
    backend::delete(&service, key)
}
