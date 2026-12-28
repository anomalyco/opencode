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
//! - Linux combines `peanuts` (`v10`) with non-interactive in-process D-Bus lookups across
//!   KDE Wallet (`kwalletd6`/`kwalletd5`) and Secret Service (`org.freedesktop.secrets`) under a
//!   shared 2 s budget (never activating dormant daemons, calling `Unlock` or `KWallet.open`, or
//!   spawning `secret-tool`) (`v11`).

use std::fs;
use std::path::{Path, PathBuf};

use super::chromium::ChromiumKey;
#[cfg(any(windows, target_os = "macos"))]
use super::chromium::read_chromium_cookies;
#[cfg(not(any(windows, target_os = "macos")))]
use super::chromium::read_chromium_cookies_with_stats;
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
    /// OS key store denied non-interactive access or lacked the item (e.g. macOS
    /// `errSecInteractionNotAllowed` / `errSecItemNotFound`, missing `Local State` DPAPI key, or
    /// locked Linux keyring). Carries only non-secret diagnostics.
    KeyUnavailable {
        source_dir: PathBuf,
        os_status: Option<i32>,
        stage: &'static str,
    },
    /// Snapshot or SQLite read failed (e.g. locked file, permissions, corrupt DB).
    Failed(ImportFailure),
}

/// True when `(host, name)` identifies OpenCode's internal startup persistence probe cookie.
pub(super) fn is_probe_cookie_row(host: &str, name: &str) -> bool {
    host.trim_start_matches('.').eq_ignore_ascii_case(PROBE_COOKIE_HOST)
        && name == PROBE_COOKIE_NAME
}

/// True when `cookie` is OpenCode's internal startup persistence probe cookie.
pub(super) fn is_probe_cookie(cookie: &WireCookie) -> bool {
    is_probe_cookie_row(&cookie.host, &cookie.name)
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
/// `<Name> Key` comes first because Electron's Safe Storage item stores `acct = "OpenCode Key"`
/// (verified via metadata-only `security find-generic-password -s "OpenCode Safe Storage"`).
#[cfg(target_os = "macos")]
pub(super) fn macos_keychain_candidates(channel: ElectronChannel) -> &'static [(&'static str, &'static str)] {
    match channel {
        ElectronChannel::Stable => &[
            ("OpenCode Safe Storage", "OpenCode Key"),
            ("OpenCode Safe Storage", "OpenCode"),
        ],
        ElectronChannel::Beta => &[
            ("OpenCode Beta Safe Storage", "OpenCode Beta Key"),
            ("OpenCode Beta Safe Storage", "OpenCode Beta"),
            ("OpenCode Beta Safe Storage", "OpenCode"),
        ],
        ElectronChannel::Dev => &[
            ("OpenCode Dev Safe Storage", "OpenCode Dev Key"),
            ("OpenCode Dev Safe Storage", "OpenCode Dev"),
            ("OpenCode Dev Safe Storage", "OpenCode"),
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

/// Channel-appropriate Linux KDE Wallet `(folder, entry)` candidates for Electron OpenCode.
#[cfg(not(any(windows, target_os = "macos")))]
pub(super) fn linux_kwallet_candidates(channel: ElectronChannel) -> &'static [(&'static str, &'static str)] {
    match channel {
        ElectronChannel::Stable => &[
            ("OpenCode Keys", "OpenCode Safe Storage"),
            ("Chromium Keys", "OpenCode Safe Storage"),
            ("Chromium Keys", "Chromium Safe Storage"),
        ],
        ElectronChannel::Beta => &[
            ("OpenCode Beta Keys", "OpenCode Beta Safe Storage"),
            ("Chromium Keys", "OpenCode Beta Safe Storage"),
            ("OpenCode Keys", "OpenCode Safe Storage"),
            ("Chromium Keys", "Chromium Safe Storage"),
        ],
        ElectronChannel::Dev => &[
            ("OpenCode Dev Keys", "OpenCode Dev Safe Storage"),
            ("Chromium Keys", "OpenCode Dev Safe Storage"),
            ("OpenCode Keys", "OpenCode Safe Storage"),
            ("Chromium Keys", "Chromium Safe Storage"),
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
    #[cfg(any(windows, target_os = "macos"))]
    {
        let key = match electron_key_silent(&source) {
            Ok(key) => key,
            Err((os_status, stage)) => {
                return SilentElectronRead::KeyUnavailable {
                    source_dir: source.user_data,
                    os_status,
                    stage,
                };
            }
        };
        match read_chromium_cookies::<fn(&str) -> bool>(&source.database, &key, scratch, None) {
            Ok(mut read) => {
                read.cookies.retain(|c| !is_probe_cookie(c));
                SilentElectronRead::Read {
                    source_dir: source.user_data,
                    read,
                }
            }
            Err(err) => SilentElectronRead::Failed(err),
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let (key, saw_locked) = electron_key_silent(&source);
        match read_chromium_cookies_with_stats::<fn(&str) -> bool>(&source.database, &key, scratch, None) {
            Ok((mut read, stats)) => {
                read.cookies.retain(|c| !is_probe_cookie(c));
                if stats.v11_seen > 0
                    && stats.v11_decrypted == 0
                    && stats.v10_decrypted == 0
                    && read.cookies.is_empty()
                {
                    return SilentElectronRead::KeyUnavailable {
                        source_dir: source.user_data,
                        os_status: None,
                        stage: if saw_locked { "keychain_locked" } else { "none" },
                    };
                }
                SilentElectronRead::Read {
                    source_dir: source.user_data,
                    read,
                }
            }
            Err(err) => SilentElectronRead::Failed(err),
        }
    }
}

#[cfg(windows)]
fn electron_key_silent(source: &ElectronCookieSource) -> Result<ChromiumKey, (Option<i32>, &'static str)> {
    super::sources::read_local_state_dpapi_key(&source.user_data).ok_or((None, "none"))
}

#[cfg(target_os = "macos")]
fn electron_key_silent(source: &ElectronCookieSource) -> Result<ChromiumKey, (Option<i32>, &'static str)> {
    use super::chromium::derive_cbc_key;
    use super::sources::{trim_trailing_newlines, zeroize_bytes};

    let mut password = read_macos_keychain_candidates(macos_keychain_candidates(source.channel), false, true)?;
    let trimmed_len = trim_trailing_newlines(&password).len();
    let v10 = derive_cbc_key(&password[..trimmed_len], 1003);
    zeroize_bytes(&mut password);
    Ok(ChromiumKey::Cbc { v10, v11: Vec::new() })
}

#[cfg(not(any(windows, target_os = "macos")))]
fn electron_key_silent(source: &ElectronCookieSource) -> (ChromiumKey, bool) {
    use super::chromium::derive_cbc_key;

    #[cfg(target_os = "linux")]
    let (v11, saw_locked) = super::electron_linux::lookup_silent_all(
        linux_keyring_candidates(source.channel),
        linux_kwallet_candidates(source.channel),
    );
    #[cfg(not(target_os = "linux"))]
    let (v11, saw_locked) = {
        let _ = source;
        (Vec::new(), false)
    };
    (
        ChromiumKey::Cbc {
            v10: derive_cbc_key(b"peanuts", 1),
            v11,
        },
        saw_locked,
    )
}

/// Reads the first matching macOS login Keychain password across `candidates` (stopping immediately
/// on user cancellation, auth failure, or disallowed interaction so callers never prompt twice).
/// When `allow_service_only_fallback` is true and at least one candidate returned
/// `errSecItemNotFound (-25300)`, retries once per distinct service omitting `kSecAttrAccount`.
#[cfg(target_os = "macos")]
pub(super) fn read_macos_keychain_candidates(
    candidates: &[(&str, &str)],
    allow_ui: bool,
    allow_service_only_fallback: bool,
) -> Result<Vec<u8>, (Option<i32>, &'static str)> {
    let mut last_err: (Option<i32>, &'static str) = (None, "none");
    let mut not_found_services: Vec<&str> = Vec::new();
    for &(service, account) in candidates {
        let lookup = if allow_ui {
            macos_keychain::read_generic_password_interactive(service, Some(account))
        } else {
            macos_keychain::get_generic_password(service, Some(account), false)
        };
        match lookup {
            macos_keychain::KeychainLookup::Found(password) => return Ok(password),
            macos_keychain::KeychainLookup::NotFound(status) => {
                if !not_found_services.contains(&service) {
                    not_found_services.push(service);
                }
                last_err = (Some(status), "sec_item");
            }
            macos_keychain::KeychainLookup::Blocked { status, stage } => return Err((status, stage)),
            macos_keychain::KeychainLookup::Failed(status) => last_err = (status, "sec_item"),
        }
    }
    if allow_service_only_fallback {
        for service in not_found_services {
            let lookup = if allow_ui {
                macos_keychain::read_generic_password_interactive(service, None)
            } else {
                macos_keychain::get_generic_password(service, None, false)
            };
            match lookup {
                macos_keychain::KeychainLookup::Found(password) => return Ok(password),
                macos_keychain::KeychainLookup::Blocked { status, stage } => return Err((status, stage)),
                macos_keychain::KeychainLookup::NotFound(status) => last_err = (Some(status), "sec_item"),
                macos_keychain::KeychainLookup::Failed(status) => last_err = (status, "sec_item"),
            }
        }
    }
    Err(last_err)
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
    const ERR_SEC_USER_CANCELED: OSStatus = -128;
    const ERR_SEC_AUTH_FAILED: OSStatus = -25293;
    const ERR_SEC_ITEM_NOT_FOUND: OSStatus = -25300;
    const ERR_SEC_INTERACTION_NOT_ALLOWED: OSStatus = -25308;

    /// Serializes temporary changes to process-wide legacy `SecKeychain` user interaction.
    static KEYCHAIN_SILENT_LOCK: Mutex<()> = Mutex::new(());

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFAllocatorDefault: *const c_void;
        static kCFBooleanTrue: CFTypeRef;
        static kCFBooleanFalse: CFTypeRef;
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
        static kSecUseAuthenticationUIAllow: CFStringRef;
        static kSecUseAuthenticationUIFail: CFStringRef;
        static kSecUseDataProtectionKeychain: CFStringRef;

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

    /// RAII guard that sets legacy `SecKeychain` user-interaction prompts and restores the prior
    /// process flag on drop (must be created and dropped while holding `KEYCHAIN_SILENT_LOCK`).
    struct UserInteractionGuard {
        previous: u8,
    }

    impl UserInteractionGuard {
        fn set(allowed: bool) -> Result<Self, OSStatus> {
            let mut previous: u8 = 1;
            // SAFETY: `previous` is a valid out-pointer for macOS `Boolean` (`u8`).
            let get_status = unsafe { SecKeychainGetUserInteractionAllowed(&mut previous) };
            if get_status != ERR_SEC_SUCCESS {
                return Err(get_status);
            }
            // SAFETY: `0`/`1` sets legacy `SecKeychain` UI dialogs; serialized by `KEYCHAIN_SILENT_LOCK`.
            let set_status = unsafe { SecKeychainSetUserInteractionAllowed(u8::from(allowed)) };
            if set_status != ERR_SEC_SUCCESS {
                return Err(set_status);
            }
            Ok(Self { previous })
        }
    }

    impl Drop for UserInteractionGuard {
        fn drop(&mut self) {
            // SAFETY: Restores the prior macOS `Boolean` user-interaction flag before `KEYCHAIN_SILENT_LOCK` unlocks.
            let _ = unsafe { SecKeychainSetUserInteractionAllowed(self.previous) };
        }
    }

    fn check_default_keychain_unlocked() -> Result<(), OSStatus> {
        let mut raw_kc: SecKeychainRef = ptr::null();
        // SAFETY: `raw_kc` is a valid out-pointer; on `ERR_SEC_SUCCESS`, macOS transfers ownership
        // of a retained `SecKeychainRef` (a CoreFoundation object released via `CFRelease`).
        let copy_status = unsafe { SecKeychainCopyDefault(&mut raw_kc) };
        let kc = OwnedCf::new(raw_kc);
        if copy_status != ERR_SEC_SUCCESS {
            return Err(copy_status);
        }
        let Some(kc) = kc else {
            return Err(ERR_SEC_INTERACTION_NOT_ALLOWED);
        };
        let mut kc_status: SecKeychainStatus = 0;
        // SAFETY: `kc` is a valid non-null `SecKeychainRef` and `kc_status` is a valid out-pointer.
        let status = unsafe { SecKeychainGetStatus(kc.as_ptr(), &mut kc_status) };
        if status != ERR_SEC_SUCCESS {
            return Err(status);
        }
        if (kc_status & K_SEC_UNLOCK_STATE_STATUS) != 0 {
            Ok(())
        } else {
            Err(ERR_SEC_INTERACTION_NOT_ALLOWED)
        }
    }

    fn cf_string(s: &str) -> Option<OwnedCf> {
        let len = isize::try_from(s.len()).ok()?;
        // SAFETY: `s` points to `len` valid UTF-8 bytes; returned CFString is owned via `OwnedCf`.
        OwnedCf::new(unsafe {
            CFStringCreateWithBytes(kCFAllocatorDefault, s.as_ptr(), len, K_CF_STRING_ENCODING_UTF8, 0)
        })
    }

    pub enum KeychainLookup {
        Found(Vec<u8>),
        NotFound(OSStatus),
        Blocked { status: Option<OSStatus>, stage: &'static str },
        Failed(Option<OSStatus>),
    }

    /// Queries the macOS file-based login Keychain interactively for `(service, account)`,
    /// ensuring `SecKeychainSetUserInteractionAllowed(1)` (with RAII restore) and passing
    /// `kSecUseAuthenticationUIAllow` + `kSecUseDataProtectionKeychain = false`.
    pub fn read_generic_password_interactive(service: &str, account: Option<&str>) -> KeychainLookup {
        get_generic_password(service, account, true)
    }

    /// Queries the macOS file-based login Keychain for `(service, account)` (omitting
    /// `kSecAttrAccount` when `account` is `None`). When `allow_ui` is `false`, fails closed if
    /// legacy UI suppression fails or the default login Keychain is locked, and passes
    /// `kSecUseAuthenticationUIFail` so macOS never presents a dialog.
    pub fn get_generic_password(service: &str, account: Option<&str>, allow_ui: bool) -> KeychainLookup {
        let _lock = KEYCHAIN_SILENT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ui_guard = match UserInteractionGuard::set(allow_ui) {
            Ok(guard) => guard,
            Err(status) => {
                let stage = if allow_ui { "allow_ui_failed" } else { "suppress_failed" };
                return KeychainLookup::Blocked { status: Some(status), stage };
            }
        };
        if !allow_ui
            && let Err(status) = check_default_keychain_unlocked()
        {
            return KeychainLookup::Blocked { status: Some(status), stage: "keychain_locked" };
        }
        let Some(cf_service) = cf_string(service) else {
            return KeychainLookup::Failed(None);
        };
        let cf_account = match account {
            Some(acc) => match cf_string(acc) {
                Some(cf) => Some(cf),
                None => return KeychainLookup::Failed(None),
            },
            None => None,
        };
        // SAFETY: All `kSec*` and `kCF*` symbols are immutable framework globals, `cf_service`
        // and `cf_account` stay alive across `CFDictionaryCreate` (which retains its entries), and
        // the callback table addresses are passed as raw pointers without dereferencing.
        let query = unsafe {
            let mut keys: [CFTypeRef; 6] = [ptr::null(); 6];
            let mut values: [CFTypeRef; 6] = [ptr::null(); 6];
            let mut len = 0usize;
            keys[len] = kSecClass;
            values[len] = kSecClassGenericPassword;
            len += 1;
            keys[len] = kSecAttrService;
            values[len] = cf_service.as_ptr();
            len += 1;
            if let Some(ref acc) = cf_account {
                keys[len] = kSecAttrAccount;
                values[len] = acc.as_ptr();
                len += 1;
            }
            keys[len] = kSecReturnData;
            values[len] = kCFBooleanTrue;
            len += 1;
            keys[len] = kSecUseAuthenticationUI;
            values[len] = if allow_ui { kSecUseAuthenticationUIAllow } else { kSecUseAuthenticationUIFail };
            len += 1;
            keys[len] = kSecUseDataProtectionKeychain;
            values[len] = kCFBooleanFalse;
            len += 1;
            OwnedCf::new(CFDictionaryCreate(
                kCFAllocatorDefault,
                keys.as_ptr(),
                values.as_ptr(),
                len as isize,
                (&raw const kCFTypeDictionaryKeyCallBacks).cast::<c_void>(),
                (&raw const kCFTypeDictionaryValueCallBacks).cast::<c_void>(),
            ))
        };
        let Some(query) = query else {
            return KeychainLookup::Failed(None);
        };
        let mut out: CFTypeRef = ptr::null();
        // SAFETY: `query` is a valid non-null `CFDictionaryRef` and `out` is a valid out-pointer.
        let status = unsafe { SecItemCopyMatching(query.as_ptr(), &mut out) };
        let result = OwnedCf::new(out);
        if matches!(status, ERR_SEC_USER_CANCELED | ERR_SEC_INTERACTION_NOT_ALLOWED | ERR_SEC_AUTH_FAILED) {
            return KeychainLookup::Blocked { status: Some(status), stage: "sec_item" };
        }
        if status == ERR_SEC_ITEM_NOT_FOUND {
            return KeychainLookup::NotFound(status);
        }
        if status != ERR_SEC_SUCCESS {
            return KeychainLookup::Failed(Some(status));
        }
        let Some(result) = result else {
            return KeychainLookup::Failed(None);
        };
        // SAFETY: `result` is a non-null CoreFoundation object returned by `SecItemCopyMatching`;
        // we verify its type ID equals `CFDataGetTypeID()` and guard zero/null pointers before
        // copying its bytes.
        unsafe {
            if CFGetTypeID(result.as_ptr()) != CFDataGetTypeID() {
                return KeychainLookup::Failed(None);
            }
            let Ok(byte_len) = usize::try_from(CFDataGetLength(result.as_ptr())) else {
                return KeychainLookup::Failed(None);
            };
            if byte_len == 0 {
                return KeychainLookup::Found(Vec::new());
            }
            let ptr = CFDataGetBytePtr(result.as_ptr());
            if ptr.is_null() {
                return KeychainLookup::Failed(None);
            }
            KeychainLookup::Found(std::slice::from_raw_parts(ptr, byte_len).to_vec())
        }
    }
}