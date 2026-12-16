//! Read-only, channel-aware Electron OpenCode (`ai.opencode.desktop*`) browser cookie discovery
//! and silent per-OS decryption (`Partitions/opencode-browser`).
//!
//! Safety invariants:
//! - Strictly read-only: never writes to, locks, or creates files inside Electron's `userData`
//!   directory; cookie SQLite databases are read exclusively through `SnapshotScratch`.
//! - macOS silent path verifies the default login Keychain is unlocked (`SecKeychainCopyDefault` +
//!   `SecKeychainGetStatus`), suppresses legacy Keychain UI (`SecKeychainSetUserInteractionAllowed(0)`
//!   under a process lock with RAII restore), and queries `SecItemCopyMatching` with
//!   `kSecUseAuthenticationUI = kSecUseAuthenticationUIFail` so macOS never presents a dialog.
//! - Windows unwraps `<electron_userData>/Local State` `os_crypt.encrypted_key` in-process via
//!   DPAPI `CryptUnprotectData` with `CRYPTPROTECT_UI_FORBIDDEN`.
//! - Linux combines `peanuts` (`v10`) with pure non-unlocking in-process D-Bus Secret Service
//!   calls (`NameHasOwner` -> `SearchItems` unlocked list only -> `OpenSession("plain")` ->
//!   `GetSecrets` -> `Session.Close`, bounded 2 s, never calling `Unlock` or `secret-tool`) (`v11`).

use std::fs;
use std::path::{Path, PathBuf};

use super::chromium::{ChromiumKey, read_chromium_cookies};
use super::database::SnapshotScratch;
use super::{CookieRead, ImportFailure, PROBE_COOKIE_HOST, PROBE_COOKIE_NAME};
use crate::protocol::WireCookie;

/// Electron's persistent in-app browser partition folder (`PARTITION = "persist:opencode-browser"`).
pub const ELECTRON_PARTITION_DIR: &str = "opencode-browser";

/// Electron OpenCode channel derived from its `userData` folder name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElectronChannel {
    Stable,
    Beta,
    Dev,
}

impl ElectronChannel {
    pub fn from_user_data_dir(user_data: &Path) -> Self {
        match user_data.file_name().and_then(|n| n.to_str()) {
            Some("ai.opencode.desktop.beta") => Self::Beta,
            Some("ai.opencode.desktop.dev") => Self::Dev,
            _ => Self::Stable,
        }
    }
}

/// A discovered Electron OpenCode browser partition holding a cookie SQLite database.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ElectronCookieSource {
    pub user_data: PathBuf,
    pub partition_dir: PathBuf,
    pub database: PathBuf,
    pub channel: ElectronChannel,
}

/// Outcome of a strictly read-only, non-interactive read of Electron's browser cookie store.
#[derive(Debug)]
pub enum SilentElectronRead {
    /// Successfully read and decrypted cookies from `source_dir`.
    Read {
        source_dir: PathBuf,
        read: CookieRead,
    },
    /// No Electron `Partitions/opencode-browser` cookie database exists in any candidate folder.
    NoSource,
    /// OS key store denied non-interactive access (e.g. macOS `errSecInteractionNotAllowed`,
    /// missing `Local State` DPAPI key, or locked Linux keyring). Caller settles silently.
    KeyUnavailable,
    /// Snapshot or SQLite read failed (e.g. locked file, permissions, corrupt DB).
    Failed(ImportFailure),
}

/// True when `cookie` is OpenCode's internal startup persistence probe cookie.
pub(super) fn is_probe_cookie(cookie: &WireCookie) -> bool {
    cookie.host.trim_start_matches('.').eq_ignore_ascii_case(PROBE_COOKIE_HOST)
        && cookie.name == PROBE_COOKIE_NAME
}

fn is_regular_file_nofollow(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
}

/// Locates Electron's cookie DB inside a partition directory (`Network/Cookies` on Windows and
/// newer Chromium, else `Cookies` on macOS / Linux), rejecting symlinks.
pub fn find_partition_cookie_db(partition_dir: &Path) -> Option<PathBuf> {
    let network = partition_dir.join("Network").join("Cookies");
    if is_regular_file_nofollow(&network) {
        return Some(network);
    }
    let flat = partition_dir.join("Cookies");
    if is_regular_file_nofollow(&flat) {
        return Some(flat);
    }
    None
}

/// Discovers the first Electron `userData` folder in `official_dirs` (caller-supplied channel
/// priority order, e.g. `dirs::official()`) that contains a non-symlink
/// `Partitions/opencode-browser` cookie database.
pub fn discover_electron_source(official_dirs: &[PathBuf]) -> Option<ElectronCookieSource> {
    for user_data in official_dirs {
        let partition_dir = user_data.join("Partitions").join(ELECTRON_PARTITION_DIR);
        if let Some(database) = find_partition_cookie_db(&partition_dir) {
            return Some(ElectronCookieSource {
                user_data: user_data.clone(),
                partition_dir,
                database,
                channel: ElectronChannel::from_user_data_dir(user_data),
            });
        }
    }
    None
}

/// Channel-appropriate macOS login Keychain `(service, account)` pairs for Electron OpenCode.
#[cfg(target_os = "macos")]
pub(super) fn macos_keychain_candidates(channel: ElectronChannel) -> &'static [(&'static str, &'static str)] {
    match channel {
        ElectronChannel::Stable => &[("OpenCode Safe Storage", "OpenCode")],
        ElectronChannel::Beta => &[
            ("OpenCode Beta Safe Storage", "OpenCode"),
            ("OpenCode Beta Safe Storage", "OpenCode Beta"),
        ],
        ElectronChannel::Dev => &[
            ("OpenCode Dev Safe Storage", "OpenCode"),
            ("OpenCode Dev Safe Storage", "OpenCode Dev"),
        ],
    }
}

/// Channel-appropriate Linux Secret Service (`secret-tool lookup application <name>`) attributes.
#[cfg(not(any(windows, target_os = "macos")))]
pub(super) fn linux_keyring_candidates(channel: ElectronChannel) -> &'static [&'static str] {
    match channel {
        ElectronChannel::Stable => &[
            "OpenCode Safe Storage",
            "OpenCode",
            "opencode",
            "Chromium Safe Storage",
            "chromium",
        ],
        ElectronChannel::Beta => &[
            "OpenCode Beta Safe Storage",
            "OpenCode Beta",
            "opencode-beta",
            "Chromium Safe Storage",
            "chromium",
        ],
        ElectronChannel::Dev => &[
            "OpenCode Dev Safe Storage",
            "OpenCode Dev",
            "opencode-dev",
            "Chromium Safe Storage",
            "chromium",
        ],
    }
}

/// Discovers Electron's channel-matched browser cookie store in `official_dirs` and reads/decrypts
/// it strictly read-only and non-interactively using `scratch`.
pub fn read_electron_cookies_silent(
    official_dirs: &[PathBuf],
    scratch: &SnapshotScratch,
) -> SilentElectronRead {
    let Some(source) = discover_electron_source(official_dirs) else {
        return SilentElectronRead::NoSource;
    };
    let Some(key) = electron_key_silent(&source) else {
        return SilentElectronRead::KeyUnavailable;
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    let key_v11_missing = matches!(key, ChromiumKey::Cbc { v11: None, .. });

    match read_chromium_cookies::<fn(&str) -> bool>(&source.database, &key, scratch, None) {
        Ok(mut read) => {
            read.cookies.retain(|c| !is_probe_cookie(c));
            #[cfg(not(any(windows, target_os = "macos")))]
            if key_v11_missing && read.cookies.is_empty() && read.failed > 0 {
                return SilentElectronRead::KeyUnavailable;
            }
            SilentElectronRead::Read {
                source_dir: source.user_data,
                read,
            }
        }
        Err(err) => SilentElectronRead::Failed(err),
    }
}

#[cfg(windows)]
fn electron_key_silent(source: &ElectronCookieSource) -> Option<ChromiumKey> {
    super::sources::read_local_state_dpapi_key(&source.user_data)
}

#[cfg(target_os = "macos")]
fn electron_key_silent(source: &ElectronCookieSource) -> Option<ChromiumKey> {
    use super::chromium::derive_cbc_key;
    use super::sources::{trim_trailing_newlines, zeroize_bytes};

    for &(service, account) in macos_keychain_candidates(source.channel) {
        match macos_keychain::get_generic_password_silent(service, account) {
            macos_keychain::SilentLookup::Found(mut password) => {
                let trimmed_len = trim_trailing_newlines(&password).len();
                let v10 = derive_cbc_key(&password[..trimmed_len], 1003);
                zeroize_bytes(&mut password);
                return Some(ChromiumKey::Cbc { v10, v11: None });
            }
            macos_keychain::SilentLookup::InteractionNotAllowed => return None,
            macos_keychain::SilentLookup::NotFound => continue,
        }
    }
    None
}

#[cfg(not(any(windows, target_os = "macos")))]
fn electron_key_silent(source: &ElectronCookieSource) -> Option<ChromiumKey> {
    use super::chromium::derive_cbc_key;

    #[cfg(target_os = "linux")]
    let v11 = super::electron_linux::lookup_silent(linux_keyring_candidates(source.channel));
    #[cfg(not(target_os = "linux"))]
    let v11 = {
        let _ = source;
        None
    };
    Some(ChromiumKey::Cbc {
        v10: derive_cbc_key(b"peanuts", 1),
        v11,
    })
}

/// Runs an interactive macOS Keychain lookup under the same lock that guards silent
/// `SecKeychainSetUserInteractionAllowed(0)` suppression, so manual and silent lookups
/// never overlap.
#[cfg(target_os = "macos")]
pub(super) fn with_interactive_keychain<T>(f: impl FnOnce() -> T) -> T {
    macos_keychain::with_interactive_keychain(f)
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos_keychain {
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::Mutex;

    type CFTypeRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFDictionaryRef = *const c_void;
    type CFDataRef = *const c_void;
    type SecKeychainRef = CFTypeRef;
    type SecKeychainStatus = u32;
    type OSStatus = i32;

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_SEC_UNLOCK_STATE_STATUS: SecKeychainStatus = 1 << 0;
    const ERR_SEC_SUCCESS: OSStatus = 0;
    const ERR_SEC_AUTH_FAILED: OSStatus = -25293;
    const ERR_SEC_INTERACTION_NOT_ALLOWED: OSStatus = -25308;

    /// Serializes temporary suppression of process-wide legacy `SecKeychain` user interaction.
    static KEYCHAIN_SILENT_LOCK: Mutex<()> = Mutex::new(());

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFAllocatorDefault: *const c_void;
        static kCFBooleanTrue: CFTypeRef;
        static kCFTypeDictionaryKeyCallBacks: u8;
        static kCFTypeDictionaryValueCallBacks: u8;

        fn CFStringCreateWithBytes(
            alloc: *const c_void,
            bytes: *const u8,
            num_bytes: isize,
            encoding: u32,
            is_external_representation: u8,
        ) -> CFStringRef;
        fn CFDictionaryCreate(
            allocator: *const c_void,
            keys: *const *const c_void,
            values: *const *const c_void,
            num_values: isize,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> CFDictionaryRef;
        fn CFGetTypeID(cf: CFTypeRef) -> usize;
        fn CFDataGetTypeID() -> usize;
        fn CFDataGetLength(the_data: CFDataRef) -> isize;
        fn CFDataGetBytePtr(the_data: CFDataRef) -> *const u8;
        fn CFRelease(cf: CFTypeRef);
    }

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        static kSecClass: CFStringRef;
        static kSecClassGenericPassword: CFStringRef;
        static kSecAttrService: CFStringRef;
        static kSecAttrAccount: CFStringRef;
        static kSecReturnData: CFStringRef;
        static kSecUseAuthenticationUI: CFStringRef;
        static kSecUseAuthenticationUIFail: CFStringRef;

        fn SecItemCopyMatching(query: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
        fn SecKeychainCopyDefault(keychain: *mut SecKeychainRef) -> OSStatus;
        fn SecKeychainGetStatus(keychain: SecKeychainRef, keychain_status: *mut SecKeychainStatus) -> OSStatus;
        fn SecKeychainGetUserInteractionAllowed(state: *mut u8) -> OSStatus;
        fn SecKeychainSetUserInteractionAllowed(state: u8) -> OSStatus;
    }

    struct OwnedCf(CFTypeRef);

    impl OwnedCf {
        fn new(ptr: CFTypeRef) -> Option<Self> {
            if ptr.is_null() {
                None
            } else {
                Some(Self(ptr))
            }
        }

        fn as_ptr(&self) -> CFTypeRef {
            self.0
        }
    }

    impl Drop for OwnedCf {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is a non-null CoreFoundation object owned by `Self` under the Create Rule.
                unsafe { CFRelease(self.0) };
            }
        }
    }

    /// RAII guard that disables legacy `SecKeychain` user-interaction prompts and restores the
    /// prior process flag on drop (must be created and dropped while holding `KEYCHAIN_SILENT_LOCK`).
    struct UserInteractionGuard {
        previous: u8,
    }

    impl UserInteractionGuard {
        fn suppress() -> Option<Self> {
            let mut previous: u8 = 1;
            // SAFETY: `previous` is a valid out-pointer for macOS `Boolean` (`u8`).
            if unsafe { SecKeychainGetUserInteractionAllowed(&mut previous) } != ERR_SEC_SUCCESS {
                return None;
            }
            // SAFETY: `0` (`false`) disables legacy `SecKeychain` UI dialogs; serialized by `KEYCHAIN_SILENT_LOCK`.
            if unsafe { SecKeychainSetUserInteractionAllowed(0) } != ERR_SEC_SUCCESS {
                return None;
            }
            Some(Self { previous })
        }
    }

    impl Drop for UserInteractionGuard {
        fn drop(&mut self) {
            // SAFETY: Restores the prior macOS `Boolean` user-interaction flag before `KEYCHAIN_SILENT_LOCK` unlocks.
            let _ = unsafe { SecKeychainSetUserInteractionAllowed(self.previous) };
        }
    }

    fn default_keychain_unlocked() -> bool {
        let mut raw_kc: SecKeychainRef = ptr::null();
        // SAFETY: `raw_kc` is a valid out-pointer; on `ERR_SEC_SUCCESS`, macOS transfers ownership
        // of a retained `SecKeychainRef` (a CoreFoundation object released via `CFRelease`).
        let copy_status = unsafe { SecKeychainCopyDefault(&mut raw_kc) };
        let kc = OwnedCf::new(raw_kc);
        if copy_status != ERR_SEC_SUCCESS {
            return false;
        }
        let Some(kc) = kc else {
            return false;
        };
        let mut kc_status: SecKeychainStatus = 0;
        // SAFETY: `kc` is a valid non-null `SecKeychainRef` and `kc_status` is a valid out-pointer.
        let status = unsafe { SecKeychainGetStatus(kc.as_ptr(), &mut kc_status) };
        status == ERR_SEC_SUCCESS && (kc_status & K_SEC_UNLOCK_STATE_STATUS) != 0
    }

    /// Serializes interactive macOS Keychain lookups against silent `SecKeychain` UI suppression.
    pub fn with_interactive_keychain<T>(f: impl FnOnce() -> T) -> T {
        let _lock = KEYCHAIN_SILENT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        f()
    }

    pub enum SilentLookup {
        Found(Vec<u8>),
        InteractionNotAllowed,
        NotFound,
    }

    /// Queries the macOS login Keychain for `(service, account)` strictly non-interactively:
    /// checks that the default login Keychain is unlocked, suppresses legacy `SecKeychain` UI
    /// prompts under `KEYCHAIN_SILENT_LOCK`, and queries `SecItemCopyMatching` with
    /// `kSecUseAuthenticationUI = kSecUseAuthenticationUIFail`.
    /// Returns `InteractionNotAllowed` instead of ever presenting a macOS Keychain password dialog.
    pub fn get_generic_password_silent(service: &str, account: &str) -> SilentLookup {
        let _lock = KEYCHAIN_SILENT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(_no_ui) = UserInteractionGuard::suppress() else {
            return SilentLookup::InteractionNotAllowed;
        };
        if !default_keychain_unlocked() {
            return SilentLookup::InteractionNotAllowed;
        }
        let Ok(svc_len) = isize::try_from(service.len()) else {
            return SilentLookup::NotFound;
        };
        let Ok(acc_len) = isize::try_from(account.len()) else {
            return SilentLookup::NotFound;
        };
        // SAFETY: `service` points to `svc_len` valid UTF-8 bytes; the returned CFString is owned
        // via `OwnedCf` (or null on failure).
        let Some(cf_service) = OwnedCf::new(unsafe {
            CFStringCreateWithBytes(
                kCFAllocatorDefault,
                service.as_ptr(),
                svc_len,
                K_CF_STRING_ENCODING_UTF8,
                0,
            )
        }) else {
            return SilentLookup::NotFound;
        };
        // SAFETY: `account` points to `acc_len` valid UTF-8 bytes; the returned CFString is owned
        // via `OwnedCf` (or null on failure).
        let Some(cf_account) = OwnedCf::new(unsafe {
            CFStringCreateWithBytes(
                kCFAllocatorDefault,
                account.as_ptr(),
                acc_len,
                K_CF_STRING_ENCODING_UTF8,
                0,
            )
        }) else {
            return SilentLookup::NotFound;
        };
        // SAFETY: All `kSec*` and `kCF*` symbols are immutable framework globals, `cf_service`
        // and `cf_account` stay alive across `CFDictionaryCreate` (which retains its entries), and
        // the callback table addresses are passed as raw pointers without dereferencing.
        let query = unsafe {
            let keys: [CFTypeRef; 5] = [
                kSecClass,
                kSecAttrService,
                kSecAttrAccount,
                kSecReturnData,
                kSecUseAuthenticationUI,
            ];
            let values: [CFTypeRef; 5] = [
                kSecClassGenericPassword,
                cf_service.as_ptr(),
                cf_account.as_ptr(),
                kCFBooleanTrue,
                kSecUseAuthenticationUIFail,
            ];
            OwnedCf::new(CFDictionaryCreate(
                kCFAllocatorDefault,
                keys.as_ptr(),
                values.as_ptr(),
                5,
                (&raw const kCFTypeDictionaryKeyCallBacks).cast::<c_void>(),
                (&raw const kCFTypeDictionaryValueCallBacks).cast::<c_void>(),
            ))
        };
        let Some(query) = query else {
            return SilentLookup::NotFound;
        };
        let mut out: CFTypeRef = ptr::null();
        // SAFETY: `query` is a valid non-null `CFDictionaryRef` and `out` is a valid out-pointer.
        let status = unsafe { SecItemCopyMatching(query.as_ptr(), &mut out) };
        let result = OwnedCf::new(out);
        if matches!(status, ERR_SEC_INTERACTION_NOT_ALLOWED | ERR_SEC_AUTH_FAILED) {
            return SilentLookup::InteractionNotAllowed;
        }
        if status != ERR_SEC_SUCCESS {
            return SilentLookup::NotFound;
        }
        let Some(result) = result else {
            return SilentLookup::NotFound;
        };
        // SAFETY: `result` is a non-null CoreFoundation object returned by `SecItemCopyMatching`;
        // we verify its type ID equals `CFDataGetTypeID()` and guard zero/null pointers before
        // copying its bytes.
        unsafe {
            if CFGetTypeID(result.as_ptr()) != CFDataGetTypeID() {
                return SilentLookup::NotFound;
            }
            let Ok(byte_len) = usize::try_from(CFDataGetLength(result.as_ptr())) else {
                return SilentLookup::NotFound;
            };
            if byte_len == 0 {
                return SilentLookup::Found(Vec::new());
            }
            let ptr = CFDataGetBytePtr(result.as_ptr());
            if ptr.is_null() {
                return SilentLookup::NotFound;
            }
            SilentLookup::Found(std::slice::from_raw_parts(ptr, byte_len).to_vec())
        }
    }
}