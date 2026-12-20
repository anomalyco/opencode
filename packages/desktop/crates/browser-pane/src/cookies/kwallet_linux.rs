//! Read-only Linux KDE Wallet (`org.kde.KWallet` on `kwalletd6` / `kwalletd5`) reader for Chromium
//! and Electron browser cookie import.
//!
//! Safety invariants:
//! - Uses a private blocking `rune_dbus::Connection` (closed via RAII after any opened wallet
//!   handle is released with `force = false`).
//! - Resolves the unique bus owner (`:1.xxx`) of `org.kde.kwalletd6` / `org.kde.kwalletd5` first
//!   and pins every `org.kde.KWallet` call to that unique name.
//! - Skips the second daemon when it resolves to the same unique owner (Plasma 6 `kwalletd6`
//!   claims both `org.kde.kwalletd6` and `org.kde.kwalletd5`).
//! - Always verifies `wallets()` succeeds and contains the target wallet (failing closed on error
//!   or timeout) before calling `open`, so `kwalletd` cannot launch a first-run wallet creation
//!   wizard when wallet existence is unconfirmed.
//! - Silent mode (`allow_ui == false`) never activates a dormant daemon and never calls `open`
//!   (even when `isOpen` is `true`, `kwalletd` may prompt for application authorization and has no
//!   D-Bus query for prior approval); instead it marks `saw_locked = true` when an enabled,
//!   existing wallet is present.
//! - Strictly read-only: checks `hasFolder` (cached per folder) and `hasEntry` before calling
//!   `readPassword` with `zeroize_buffers = true`, caps passwords at 4 KiB, and wipes the full
//!   `String` allocation capacity unconditionally.

#![forbid(unsafe_code)]

use std::time::{Duration, Instant};

use rune_dbus::{Connection, Error};

use super::chromium::derive_cbc_key;
use super::electron_linux::{
    BackendOutcome, CONN_CLOSE_RESERVE, ConnectionGuard, MAX_DBUS_NAME_LEN, MAX_SEARCH_ITEMS,
    MAX_SECRET_BYTES, PROMPT_TIMEOUT, next_rpc_timeout, push_unique_key, remaining_until,
    resolve_bus_owner, zeroize_keys, zeroize_vec,
};
use super::sources::{trim_trailing_newlines, zeroize_bytes};

const KWALLET_IFACE: &str = "org.kde.KWallet";
const KWALLET_APP_ID: &str = "OpenCode";
const DEFAULT_WALLET: &str = "kdewallet";
const MAX_WALLET_NAME_BYTES: usize = MAX_DBUS_NAME_LEN;
const OPEN_ALREADY_UNLOCKED_TIMEOUT: Duration = Duration::from_secs(5);
const HANDLE_CLOSE_RESERVE: Duration = Duration::from_millis(250);
const TOTAL_CLOSE_RESERVE: Duration = Duration::from_millis(300);

#[derive(Clone, Copy)]
struct KWalletDaemon {
    service: &'static str,
    path: &'static str,
}

const KWALLET6: KWalletDaemon = KWalletDaemon { service: "org.kde.kwalletd6", path: "/modules/kwalletd6" };
const KWALLET5: KWalletDaemon = KWalletDaemon { service: "org.kde.kwalletd5", path: "/modules/kwalletd5" };

fn daemon_order() -> [KWalletDaemon; 2] {
    if std::env::var_os("KDE_SESSION_VERSION").is_some_and(|v| v == "5") {
        [KWALLET5, KWALLET6]
    } else {
        [KWALLET6, KWALLET5]
    }
}

/// Returns `true` when the active desktop session is KDE Plasma (checked via `std::env::var_os`).
pub(super) fn is_kde_session() -> bool {
    if let Some(desktop) = std::env::var_os("XDG_CURRENT_DESKTOP").filter(|v| !v.is_empty()) {
        return desktop
            .to_string_lossy()
            .split(':')
            .any(|seg| seg.trim().eq_ignore_ascii_case("KDE"));
    }
    if let Some(full) = std::env::var_os("KDE_FULL_SESSION").filter(|v| !v.is_empty()) {
        let lossy = full.to_string_lossy();
        let trimmed = lossy.trim();
        if !trimmed.is_empty() && trimmed != "0" && !trimmed.eq_ignore_ascii_case("false") {
            return true;
        }
    }
    std::env::var_os("DESKTOP_SESSION")
        .filter(|v| !v.is_empty())
        .is_some_and(|v| {
            matches!(
                v.to_string_lossy().trim().to_ascii_lowercase().as_str(),
                "kde" | "kde-plasma" | "kde4" | "kde5" | "kde6" | "plasma"
            )
        })
}

struct KWalletHandleGuard<'a> {
    conn: &'a Connection,
    owner: &'a str,
    path: &'static str,
    handle: i32,
    deadline: Option<Instant>,
}

impl Drop for KWalletHandleGuard<'_> {
    fn drop(&mut self) {
        let timeout = match self.deadline {
            Some(dl) => {
                let close_dl = dl.checked_sub(CONN_CLOSE_RESERVE).unwrap_or(dl);
                let Some(rem) = remaining_until(close_dl) else { return };
                rem.min(HANDLE_CLOSE_RESERVE)
            }
            None => HANDLE_CLOSE_RESERVE,
        };
        // `force = false` releases only OpenCode's handle reference without force-locking the wallet.
        self.conn
            .call::<(i32, bool, &str), i32>(
                Some(self.owner),
                self.path,
                Some(KWALLET_IFACE),
                "close",
                &(self.handle, false, KWALLET_APP_ID),
                timeout,
            )
            .ok();
    }
}

struct ScanState {
    allow_ui: bool,
    work_deadline: Option<Instant>,
    deadline: Option<Instant>,
    keys: Vec<[u8; 16]>,
    saw_locked: bool,
}

fn read_entries(
    conn: &Connection,
    daemon: KWalletDaemon,
    owner: &str,
    handle: i32,
    entries: &[(&str, &str)],
    state: &mut ScanState,
) {
    let mut folder_cache: Vec<(&str, bool)> = Vec::new();
    for &(folder, entry) in entries {
        if state.keys.len() >= MAX_SEARCH_ITEMS {
            break;
        }
        let has_folder = match folder_cache.iter().find(|&&(f, _)| f == folder) {
            Some(&(_, exists)) => exists,
            None => {
                let Some(t) = next_rpc_timeout(state.work_deadline) else { break };
                let exists = match conn.call::<(i32, &str, &str), bool>(
                    Some(owner), daemon.path, Some(KWALLET_IFACE), "hasFolder",
                    &(handle, folder, KWALLET_APP_ID), t,
                ) {
                    Ok(v) => v,
                    Err(Error::TimedOut | Error::Io(_)) => break,
                    Err(_) => false,
                };
                folder_cache.push((folder, exists));
                exists
            }
        };
        if !has_folder {
            continue;
        }
        let Some(t) = next_rpc_timeout(state.work_deadline) else { break };
        let has_entry = match conn.call::<(i32, &str, &str, &str), bool>(
            Some(owner), daemon.path, Some(KWALLET_IFACE), "hasEntry",
            &(handle, folder, entry, KWALLET_APP_ID), t,
        ) {
            Ok(v) => v,
            Err(Error::TimedOut | Error::Io(_)) => break,
            Err(_) => false,
        };
        if !has_entry {
            continue;
        }
        let Some(t) = next_rpc_timeout(state.work_deadline) else { break };
        let password = match conn.call_with_options::<(i32, &str, &str, &str), String>(
            Some(owner), daemon.path, Some(KWALLET_IFACE), "readPassword",
            &(handle, folder, entry, KWALLET_APP_ID), t, None, true,
        ) {
            Ok(pw) => pw,
            Err(Error::TimedOut | Error::Io(_)) => break,
            Err(_) => continue,
        };
        if password.len() <= MAX_SECRET_BYTES {
            let trimmed = trim_trailing_newlines(password.as_bytes());
            if !trimmed.is_empty() {
                let mut key = derive_cbc_key(trimmed, 1);
                push_unique_key(&mut state.keys, key);
                zeroize_bytes(&mut key);
            }
        }
        let mut bytes = password.into_bytes();
        zeroize_vec(&mut bytes);
    }
}

/// Queries one pinned `kwalletd` owner. Returns `true` if the user denied or timed out an
/// interactive unlock prompt so the caller stops immediately without trying fallback backends.
fn query_daemon(
    conn: &Connection,
    daemon: KWalletDaemon,
    owner: &str,
    entries: &[(&str, &str)],
    state: &mut ScanState,
) -> bool {
    let Some(t) = next_rpc_timeout(state.work_deadline) else { return false };
    let Ok(true) = conn.call::<_, bool>(
        Some(owner), daemon.path, Some(KWALLET_IFACE), "isEnabled", &(), t,
    ) else { return false };

    let Some(t) = next_rpc_timeout(state.work_deadline) else { return false };
    let Ok(raw_wallet) = conn.call::<_, String>(
        Some(owner), daemon.path, Some(KWALLET_IFACE), "networkWallet", &(), t,
    ) else { return false };
    let wallet = if raw_wallet.is_empty() { DEFAULT_WALLET.to_owned() } else { raw_wallet };
    if wallet.len() > MAX_WALLET_NAME_BYTES || wallet.chars().any(char::is_control) {
        return false;
    }

    // Fail closed when `wallets()` fails, times out, or omits `wallet`, so `open` can never
    // trigger KDE Wallet's first-run creation wizard without confirming the wallet exists.
    let Some(t) = next_rpc_timeout(state.work_deadline) else { return false };
    let Ok(wallets) = conn.call::<_, Vec<String>>(
        Some(owner), daemon.path, Some(KWALLET_IFACE), "wallets", &(), t,
    ) else { return false };
    if !wallets.iter().any(|w| w == &wallet) {
        return false;
    }

    let allow_ui = state.allow_ui && state.keys.is_empty();
    if !allow_ui {
        // KWallet can prompt for application authorization inside `open` even when `isOpen` is
        // `true`, and provides no D-Bus query for prior approval. Never call `open` silently.
        state.saw_locked = true;
        return false;
    }

    let Some(t) = next_rpc_timeout(state.work_deadline) else { return false };
    let Ok(is_open) = conn.call::<_, bool>(
        Some(owner), daemon.path, Some(KWALLET_IFACE), "isOpen", &(wallet.as_str(),), t,
    ) else { return false };

    let open_timeout = if is_open { OPEN_ALREADY_UNLOCKED_TIMEOUT } else { PROMPT_TIMEOUT };
    let handle = match conn.call::<(&str, i64, &str), i32>(
        Some(owner), daemon.path, Some(KWALLET_IFACE), "open",
        &(wallet.as_str(), 0i64, KWALLET_APP_ID), open_timeout,
    ) {
        Ok(h) if h > 0 => h,
        Ok(_) | Err(Error::TimedOut) if !is_open => return true,
        _ => return false,
    };
    let _handle_guard = KWalletHandleGuard {
        conn,
        owner,
        path: daemon.path,
        handle,
        deadline: state.deadline,
    };
    read_entries(conn, daemon, owner, handle, entries, state);
    false
}

/// Reads derived Chromium AES-128-CBC (`v11`) candidate keys from `org.kde.KWallet` across
/// `kwalletd6` and `kwalletd5` (ordered for `KDE_SESSION_VERSION`).
pub(super) fn lookup(
    entries: &[(&str, &str)],
    allow_ui: bool,
    deadline: Option<Instant>,
) -> BackendOutcome {
    if entries.is_empty() {
        return BackendOutcome::Keys { keys: Vec::new(), saw_locked: false };
    }
    let effective_deadline = if allow_ui { None } else { deadline };
    let work_deadline =
        effective_deadline.map(|dl| dl.checked_sub(TOTAL_CLOSE_RESERVE).unwrap_or(dl));
    let Some(connect_timeout) = next_rpc_timeout(work_deadline) else {
        return BackendOutcome::Keys { keys: Vec::new(), saw_locked: false };
    };
    let Some(conn_guard) = ConnectionGuard::open(connect_timeout) else {
        return BackendOutcome::Unavailable { bus_connected: false };
    };
    let mut state = ScanState {
        allow_ui,
        work_deadline,
        deadline: effective_deadline,
        keys: Vec::new(),
        saw_locked: false,
    };
    let mut seen_owner: Option<String> = None;
    for daemon in daemon_order() {
        let can_activate = allow_ui && state.keys.is_empty();
        let Some(owner) =
            resolve_bus_owner(conn_guard.conn(), daemon.service, can_activate, work_deadline)
        else {
            continue;
        };
        if seen_owner.as_deref() == Some(owner.as_str()) {
            continue;
        }
        seen_owner = Some(owner.clone());
        if query_daemon(conn_guard.conn(), daemon, &owner, entries, &mut state) {
            zeroize_keys(&mut state.keys);
            return BackendOutcome::Denied;
        }
    }
    if seen_owner.is_none() {
        BackendOutcome::Unavailable { bus_connected: true }
    } else {
        BackendOutcome::Keys { keys: state.keys, saw_locked: state.saw_locked }
    }
}
