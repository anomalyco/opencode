//! External browser discovery, OS key-store unwrapping, Choose-sites host listing, and cookie
//! reading across all 15 Chromium/Firefox/Safari browsers (`profile/sources.ts`).
//!
//! Security properties:
//! - `read_source_hosts` and `read_source_cookies` only accept `(source_id, profile_id)` pairs
//!   returned by `list_sources()` (no caller-supplied filesystem paths).
//! - Windows unwraps Chromium `Local State` DPAPI blobs in-process via `CryptUnprotectData`
//!   (no shell, no PowerShell spawn).
//! - macOS reads Safe Storage passwords in-process via `security-framework` (`SecItemCopyMatching`).
//! - Linux talks in-process over session D-Bus to KDE Wallet (`kwalletd6`/`kwalletd5`) and
//!   Secret Service (`org.freedesktop.secrets`), falling back to `/usr/bin/secret-tool` or
//!   `/bin/secret-tool` by absolute path only when no session bus is reachable (or on non-Linux Unix).

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

#[cfg(windows)]
use base64::Engine as _;
use serde::Deserialize;

#[cfg(any(windows, target_os = "macos"))]
use super::chromium::read_chromium_cookies;
#[cfg(not(any(windows, target_os = "macos")))]
use super::chromium::{ChromiumDecryptStats, read_chromium_cookies_with_stats};
use super::chromium::{ChromiumKey, read_chromium_hosts};
use super::database::{SnapshotScratch, read_regular_bounded};
use super::firefox::{firefox_profiles_in_roots, read_firefox_cookies, read_firefox_hosts};
use super::safari::parse_binary_cookies;
use super::sites::{group_sites, site_filter};
use super::electron::{ELECTRON_PARTITION_DIR, ElectronChannel, is_probe_cookie};
use super::{
    BrowserEngineKind, BrowserProfileInfo, BrowserSource, CookieHost, CookieRead, ImportFailure,
    MAX_COOKIE_FILE_BYTES, PROBE_COOKIE_HOST, SiteList, SiteListOrder,
};

const MAX_LOCAL_STATE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChromiumLayout {
    Standard,
    Flat,
    Partition(&'static str),
}

struct Definition {
    id: &'static str,
    name: &'static str,
    engine: BrowserEngineKind,
    root: PathBuf,
    extra_roots: Vec<PathBuf>,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    keychain: &'static [(&'static str, &'static str)],
    #[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
    keyring: &'static [&'static str],
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    kwallet: &'static [(&'static str, &'static str)],
    layout: ChromiumLayout,
}

struct LocatedProfile {
    id: String,
    name: String,
    directory: PathBuf,
    database: PathBuf,
    used_ms: u128,
}

fn user_home() -> PathBuf {
    #[cfg(not(windows))]
    if let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty()) {
        return PathBuf::from(home);
    }
    #[cfg(windows)]
    if let Some(home) = std::env::var_os("USERPROFILE").filter(|s| !s.is_empty()) {
        return PathBuf::from(home);
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default()
}

fn join_rel(base: &Path, parts: &[&str]) -> PathBuf {
    parts.iter().fold(base.to_path_buf(), |p, s| p.join(s))
}

fn base_def(id: &'static str, name: &'static str, engine: BrowserEngineKind, root: PathBuf) -> Definition {
    Definition { id, name, engine, root, extra_roots: Vec::new(), keychain: &[], keyring: &[], kwallet: &[], layout: ChromiumLayout::Standard }
}

fn push_firefox_defs(out: &mut Vec<Definition>, base: &Path, specs: &[(&'static str, &'static str, &[&str])]) {
    for &(id, name, rel) in specs {
        out.push(base_def(id, name, BrowserEngineKind::Firefox, join_rel(base, rel)));
    }
}

fn electron_root(app_id: &str, fallback_base: &Path) -> PathBuf {
    rune::dirs::AppDirs::new(app_id)
        .map(|d| d.config().to_owned())
        .unwrap_or_else(|| fallback_base.join(app_id))
}

fn push_electron_defs(out: &mut Vec<Definition>, fallback_base: &Path) {
    let specs: &[(&'static str, &'static str, &'static str, ElectronChannel)] = &[
        ("opencode", "OpenCode", "ai.opencode.desktop", ElectronChannel::Stable),
        ("opencode-beta", "OpenCode Beta", "ai.opencode.desktop.beta", ElectronChannel::Beta),
        ("opencode-dev", "OpenCode Dev", "ai.opencode.desktop.dev", ElectronChannel::Dev),
    ];
    for &(id, name, app_id, channel) in specs {
        #[cfg(windows)]
        let _ = channel;
        out.push(Definition {
            id,
            name,
            engine: BrowserEngineKind::Chromium,
            root: electron_root(app_id, fallback_base),
            extra_roots: Vec::new(),
            #[cfg(target_os = "macos")]
            keychain: super::electron::macos_keychain_candidates(channel),
            #[cfg(not(target_os = "macos"))]
            keychain: &[],
            #[cfg(not(any(windows, target_os = "macos")))]
            keyring: super::electron::linux_keyring_candidates(channel),
            #[cfg(any(windows, target_os = "macos"))]
            keyring: &[],
            #[cfg(not(any(windows, target_os = "macos")))]
            kwallet: super::electron::linux_kwallet_candidates(channel),
            #[cfg(any(windows, target_os = "macos"))]
            kwallet: &[],
            layout: ChromiumLayout::Partition(ELECTRON_PARTITION_DIR),
        });
    }
}

#[cfg(windows)]
fn definitions() -> Vec<Definition> {
    let home = user_home();
    let local = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| join_rel(&home, &["AppData", "Local"]));
    let roaming = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| join_rel(&home, &["AppData", "Roaming"]));
    let chromium: &[(&'static str, &'static str, &Path, &[&str], ChromiumLayout)] = &[
        ("chrome", "Google Chrome", &local, &["Google", "Chrome", "User Data"], ChromiumLayout::Standard),
        ("edge", "Microsoft Edge", &local, &["Microsoft", "Edge", "User Data"], ChromiumLayout::Standard),
        ("helium", "Helium", &local, &["imput", "Helium", "User Data"], ChromiumLayout::Standard),
        ("brave", "Brave", &local, &["BraveSoftware", "Brave-Browser", "User Data"], ChromiumLayout::Standard),
        ("arc", "Arc", &local, &["Packages", "TheBrowserCompany.Arc_ttt1ap7aakyb4", "LocalCache", "Local", "Arc", "User Data"], ChromiumLayout::Standard),
        ("vivaldi", "Vivaldi", &local, &["Vivaldi", "User Data"], ChromiumLayout::Standard),
        ("opera", "Opera", &roaming, &["Opera Software", "Opera Stable"], ChromiumLayout::Flat),
        ("chromium", "Chromium", &local, &["Chromium", "User Data"], ChromiumLayout::Standard),
    ];
    let mut out: Vec<Definition> = chromium
        .iter()
        .map(|&(id, name, base, rel, layout)| Definition {
            layout,
            ..base_def(id, name, BrowserEngineKind::Chromium, join_rel(base, rel))
        })
        .collect();
    push_electron_defs(&mut out, &roaming);
    push_firefox_defs(&mut out, &roaming, &[
        ("firefox", "Firefox", &["Mozilla", "Firefox"]),
        ("zen", "Zen", &["zen"]),
        ("librewolf", "LibreWolf", &["librewolf"]),
        ("floorp", "Floorp", &["Floorp"]),
    ]);
    out
}

#[cfg(target_os = "macos")]
type KeychainPair = (&'static str, &'static str);

#[cfg(target_os = "macos")]
type MacChromiumSpec = (&'static str, &'static str, &'static [&'static str], &'static [KeychainPair], ChromiumLayout);

#[cfg(target_os = "macos")]
fn definitions() -> Vec<Definition> {
    let home = user_home();
    let support = join_rel(&home, &["Library", "Application Support"]);
    let chromium: &[MacChromiumSpec] = &[
        ("chrome", "Google Chrome", &["Google", "Chrome"], &[("Chrome Safe Storage", "Chrome")], ChromiumLayout::Standard),
        ("edge", "Microsoft Edge", &["Microsoft Edge"], &[("Microsoft Edge Safe Storage", "Microsoft Edge")], ChromiumLayout::Standard),
        ("helium", "Helium", &["net.imput.helium"], &[("Helium Storage Key", "Helium")], ChromiumLayout::Standard),
        ("arc", "Arc", &["Arc", "User Data"], &[("Arc Safe Storage", "Arc")], ChromiumLayout::Standard),
        ("brave", "Brave", &["BraveSoftware", "Brave-Browser"], &[("Brave Safe Storage", "Brave")], ChromiumLayout::Standard),
        ("dia", "Dia", &["Dia", "User Data"], &[("Dia Safe Storage", "Dia")], ChromiumLayout::Standard),
        ("comet", "Comet", &["Comet"], &[("Comet Safe Storage", "Comet")], ChromiumLayout::Standard),
        ("vivaldi", "Vivaldi", &["Vivaldi"], &[("Vivaldi Safe Storage", "Vivaldi")], ChromiumLayout::Standard),
        ("opera", "Opera", &["com.operasoftware.Opera"], &[("Opera Safe Storage", "Opera")], ChromiumLayout::Flat),
        ("chromium", "Chromium", &["Chromium"], &[("Chromium Safe Storage", "Chromium")], ChromiumLayout::Standard),
    ];
    let mut out: Vec<Definition> = chromium
        .iter()
        .map(|&(id, name, rel, keychain, layout)| Definition {
            keychain,
            layout,
            ..base_def(id, name, BrowserEngineKind::Chromium, join_rel(&support, rel))
        })
        .collect();
    push_electron_defs(&mut out, &support);
    out.push(base_def("safari", "Safari", BrowserEngineKind::Safari, home.join("Library")));
    push_firefox_defs(&mut out, &support, &[
        ("firefox", "Firefox", &["Firefox"]),
        ("zen", "Zen", &["zen"]),
        ("librewolf", "LibreWolf", &["librewolf"]),
        ("floorp", "Floorp", &["Floorp"]),
    ]);
    out
}

#[cfg(not(any(windows, target_os = "macos")))]
type UnixChromiumSpec = (&'static str, &'static str, &'static [&'static str], &'static [&'static str], &'static [(&'static str, &'static str)], ChromiumLayout);

#[cfg(not(any(windows, target_os = "macos")))]
fn definitions() -> Vec<Definition> {
    let home = user_home();
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    let chromium: &[UnixChromiumSpec] = &[
        ("chrome", "Google Chrome", &["google-chrome"], &["chrome"], &[("Chrome Keys", "Chrome Safe Storage")], ChromiumLayout::Standard),
        ("edge", "Microsoft Edge", &["microsoft-edge"], &["microsoft-edge", "chromium"], &[("Microsoft Edge Keys", "Microsoft Edge Safe Storage"), ("Chromium Keys", "Microsoft Edge Safe Storage"), ("Chromium Keys", "Chromium Safe Storage")], ChromiumLayout::Standard),
        ("helium", "Helium", &["net.imput.helium"], &["helium", "chromium"], &[("Helium Keys", "Helium Safe Storage"), ("Helium Keys", "Helium Storage Key"), ("Chromium Keys", "Helium Safe Storage"), ("Chromium Keys", "Helium Storage Key"), ("Chromium Keys", "Chromium Safe Storage")], ChromiumLayout::Standard),
        ("brave", "Brave", &["BraveSoftware", "Brave-Browser"], &["brave", "chromium"], &[("Brave Keys", "Brave Safe Storage"), ("Chromium Keys", "Brave Safe Storage"), ("Chromium Keys", "Chromium Safe Storage")], ChromiumLayout::Standard),
        ("vivaldi", "Vivaldi", &["vivaldi"], &["vivaldi", "chrome", "chromium"], &[("Vivaldi Keys", "Vivaldi Safe Storage"), ("Chrome Keys", "Vivaldi Safe Storage"), ("Chrome Keys", "Chrome Safe Storage"), ("Chromium Keys", "Chrome Safe Storage")], ChromiumLayout::Standard),
        ("opera", "Opera", &["opera"], &["opera", "chromium", "chrome"], &[("Opera Keys", "Opera Safe Storage"), ("Chromium Keys", "Opera Safe Storage"), ("Chromium Keys", "Chromium Safe Storage"), ("Chrome Keys", "Chrome Safe Storage")], ChromiumLayout::Flat),
        ("chromium", "Chromium", &["chromium"], &["chromium"], &[("Chromium Keys", "Chromium Safe Storage")], ChromiumLayout::Standard),
    ];
    let mut out: Vec<Definition> = chromium
        .iter()
        .map(|&(id, name, rel, keyring, kwallet, layout)| Definition {
            keyring,
            kwallet,
            layout,
            ..base_def(id, name, BrowserEngineKind::Chromium, join_rel(&config, rel))
        })
        .collect();
    push_electron_defs(&mut out, &config);
    let flatpak = join_rel(&home, &[".var", "app", "org.mozilla.firefox"]);
    out.push(Definition {
        extra_roots: vec![join_rel(&home, &[".mozilla", "firefox"])],
        ..base_def("firefox", "Firefox", BrowserEngineKind::Firefox, join_rel(&config, &["mozilla", "firefox"]))
    });
    out.push(base_def("firefox-snap", "Firefox (Snap)", BrowserEngineKind::Firefox, join_rel(&home, &["snap", "firefox", "common", ".mozilla", "firefox"])));
    out.push(Definition {
        extra_roots: vec![join_rel(&flatpak, &[".mozilla", "firefox"])],
        ..base_def("firefox-flatpak", "Firefox (Flatpak)", BrowserEngineKind::Firefox, join_rel(&flatpak, &["config", "mozilla", "firefox"]))
    });
    push_firefox_defs(&mut out, &home, &[
        ("zen", "Zen", &[".zen"]),
        ("librewolf", "LibreWolf", &[".librewolf"]),
        ("floorp", "Floorp", &[".floorp"]),
    ]);
    out
}

fn sanitize_profile_name(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|&c| {
            !c.is_control()
                && !matches!(
                    c,
                    '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
                )
        })
        .take(120)
        .collect();
    if cleaned.is_empty() { fallback.to_owned() } else { cleaned }
}

/// Lists installed external browsers with at least one profile holding cookies, ordered by most
/// recently modified cookie database first (`sources.ts::listSources`).
pub fn list_sources() -> Vec<BrowserSource> {
    let mut found: Vec<(u128, usize, BrowserSource)> = Vec::new();
    for (seq, def) in definitions().into_iter().enumerate() {
        let mut profiles: Vec<(usize, LocatedProfile)> = locate_profiles(&def).into_iter().enumerate().collect();
        if profiles.is_empty() {
            continue;
        }
        profiles.sort_unstable_by_key(|(p_seq, p)| (Reverse(p.used_ms), *p_seq));
        let newest = profiles[0].1.used_ms;
        found.push((
            newest,
            seq,
            BrowserSource {
                id: def.id.to_owned(),
                name: def.name.to_owned(),
                engine: def.engine,
                profiles: profiles
                    .into_iter()
                    .map(|(_, p)| {
                        let name = sanitize_profile_name(&p.name, &p.id);
                        BrowserProfileInfo { id: p.id, name }
                    })
                    .collect(),
            },
        ));
    }
    found.sort_unstable_by_key(|(used, seq, _)| (Reverse(*used), *seq));
    found.into_iter().map(|(_, _, s)| s).collect()
}

/// Lists the registrable sites a browser profile has cookies for (without reading or decrypting any
/// cookie name/value, so no DPAPI/Keychain prompt is triggered; `sources.ts::readSourceHosts`).
pub fn list_source_sites(
    source_id: &str,
    profile_id: &str,
    scratch: &SnapshotScratch,
    now_secs: f64,
) -> SiteList {
    let hosts = match read_source_hosts(source_id, profile_id, scratch) {
        Ok(h) => h,
        Err(reason) => {
            let reason = if reason == ImportFailure::Key {
                ImportFailure::Read
            } else {
                reason
            };
            return SiteList::Failed { reason };
        }
    };
    let order = if hosts.iter().any(|h| h.used > 0.0) {
        SiteListOrder::Recent
    } else {
        SiteListOrder::Name
    };
    SiteList::Listed {
        sites: group_sites(&hosts, now_secs),
        order,
    }
}

/// The browsing-history database of a validated `(source_id, profile_id)` (`sources.ts:300-318`
/// `readSourceHistory`): Chromium's `<profile>/History`, Firefox's `<profile>/places.sqlite`,
/// Safari's `~/Library/Safari/History.db`. Only ids `list_sources()` returned resolve.
pub fn source_history_database(source_id: &str, profile_id: &str) -> Option<(BrowserEngineKind, PathBuf)> {
    let (def, target) = locate_one(source_id, profile_id)?;
    let path = match def.engine {
        BrowserEngineKind::Chromium => target.directory.join("History"),
        BrowserEngineKind::Firefox => target.directory.join("places.sqlite"),
        BrowserEngineKind::Safari => def.root.join("Safari").join("History.db"),
    };
    Some((def.engine, path))
}

/// Reads plain-text cookie hosts & timestamps for a validated `(source_id, profile_id)`.
pub fn read_source_hosts(
    source_id: &str,
    profile_id: &str,
    scratch: &SnapshotScratch,
) -> Result<Vec<CookieHost>, ImportFailure> {
    let (def, target) = locate_one(source_id, profile_id).ok_or(ImportFailure::Read)?;
    match def.engine {
        BrowserEngineKind::Firefox => read_firefox_hosts(&target.directory, scratch),
        BrowserEngineKind::Safari => {
            let data = read_regular_bounded(&target.database, MAX_COOKIE_FILE_BYTES)?;
            let read = parse_binary_cookies(&data, false).ok_or(ImportFailure::Read)?;
            Ok(read
                .cookies
                .into_iter()
                .map(|c| CookieHost {
                    host: c.host,
                    expires: c.expires,
                    used: 0.0,
                })
                .collect())
        }
        BrowserEngineKind::Chromium => {
            let mut hosts = read_chromium_hosts(&target.database, scratch)?;
            if matches!(def.layout, ChromiumLayout::Partition(_)) {
                hosts.retain(|h| !h.host.trim_start_matches('.').eq_ignore_ascii_case(PROBE_COOKIE_HOST));
            }
            Ok(hosts)
        }
    }
}

/// Reads and decrypts cookies from a validated `(source_id, profile_id)`, optionally restricted to
/// `chosen_sites` from `list_source_sites` (`sources.ts::readSource`).
pub fn read_source_cookies(
    source_id: &str,
    profile_id: &str,
    scratch: &SnapshotScratch,
    chosen_sites: Option<&[String]>,
) -> Result<CookieRead, ImportFailure> {
    read_source_cookies_with_status(source_id, profile_id, scratch, chosen_sites).map_err(|(err, _)| err)
}

/// Like [`read_source_cookies`], also returning any non-secret OS key-store error status code
/// (such as macOS Keychain `OSStatus`) when key retrieval fails.
pub fn read_source_cookies_with_status(
    source_id: &str,
    profile_id: &str,
    scratch: &SnapshotScratch,
    chosen_sites: Option<&[String]>,
) -> Result<CookieRead, (ImportFailure, Option<i32>)> {
    let (def, target) = locate_one(source_id, profile_id).ok_or((ImportFailure::Read, None))?;
    match def.engine {
        BrowserEngineKind::Firefox => match chosen_sites {
            Some(sites) => read_firefox_cookies(&target.directory, scratch, Some(site_filter(sites))),
            None => read_firefox_cookies::<fn(&str) -> bool>(&target.directory, scratch, None),
        }
        .map_err(|err| (err, None)),
        BrowserEngineKind::Safari => {
            let data = read_regular_bounded(&target.database, MAX_COOKIE_FILE_BYTES).map_err(|err| (err, None))?;
            let mut read = parse_binary_cookies(&data, true).ok_or((ImportFailure::Read, None))?;
            if let Some(sites) = chosen_sites {
                let mut keep = site_filter(sites);
                read.cookies.retain(|c| keep(&c.host));
            }
            Ok(read)
        }
        BrowserEngineKind::Chromium => {
            let mut read = read_chromium_source(&def, &target.database, scratch, chosen_sites)?;
            if matches!(def.layout, ChromiumLayout::Partition(_)) {
                read.cookies.retain(|c| !is_probe_cookie(c));
            }
            Ok(read)
        }
    }
}

/// Returns the static canonical id when `source_id` matches a known browser source definition,
/// or `"unknown"` so diagnostic logs never record raw caller-supplied strings.
pub fn canonical_source_id(source_id: &str) -> &'static str {
    definitions().into_iter().find(|d| d.id == source_id).map_or("unknown", |d| d.id)
}

fn locate_one(source_id: &str, profile_id: &str) -> Option<(Definition, LocatedProfile)> {
    let def = definitions().into_iter().find(|d| d.id == source_id)?;
    let target = locate_profiles(&def)
        .into_iter()
        .find(|p| p.id == profile_id)?;
    Some((def, target))
}

fn locate_profiles(def: &Definition) -> Vec<LocatedProfile> {
    match def.engine {
        BrowserEngineKind::Safari => {
            let candidates = [
                def.root
                    .join("Containers")
                    .join("com.apple.Safari")
                    .join("Data")
                    .join("Library")
                    .join("Cookies")
                    .join("Cookies.binarycookies"),
                def.root.join("Cookies").join("Cookies.binarycookies"),
            ];
            let Some(file) = candidates.into_iter().find(|p| p.is_file()) else {
                return Vec::new();
            };
            let used_ms = modified_ms(&file);
            vec![LocatedProfile {
                id: "default".to_owned(),
                name: "Default".to_owned(),
                directory: file.clone(),
                database: file,
                used_ms,
            }]
        }
        BrowserEngineKind::Firefox => {
            let mut roots = Vec::with_capacity(1 + def.extra_roots.len());
            roots.push(def.root.clone());
            roots.extend(def.extra_roots.iter().cloned());
            firefox_profiles_in_roots(&roots)
                .into_iter()
                .map(|p| {
                    let db = p.directory.join("cookies.sqlite");
                    LocatedProfile { used_ms: modified_ms(&db), id: p.id, name: p.name, directory: p.directory, database: db }
                })
                .collect()
        }
        BrowserEngineKind::Chromium => match def.layout {
            ChromiumLayout::Flat => {
                let Some(db) = chromium_cookie_db(&def.root) else {
                    return Vec::new();
                };
                vec![LocatedProfile {
                    used_ms: modified_ms(&db),
                    id: "default".to_owned(),
                    name: "Default".to_owned(),
                    directory: def.root.clone(),
                    database: db,
                }]
            }
            ChromiumLayout::Partition(partition) => {
                let dir = def.root.join("Partitions").join(partition);
                let Some(db) = super::electron::find_partition_cookie_db(&dir) else {
                    return Vec::new();
                };
                vec![LocatedProfile {
                    used_ms: modified_ms(&db),
                    id: "default".to_owned(),
                    name: "Default".to_owned(),
                    directory: dir,
                    database: db,
                }]
            }
            ChromiumLayout::Standard => local_state_profiles(&def.root)
                .into_iter()
                .filter_map(|(id, name)| {
                    let dir = def.root.join(&id);
                    let db = chromium_cookie_db(&dir)?;
                    Some(LocatedProfile {
                        used_ms: modified_ms(&db),
                        id,
                        name,
                        directory: dir,
                        database: db,
                    })
                })
                .collect(),
        }
    }
}

fn chromium_cookie_db(dir: &Path) -> Option<PathBuf> {
    let network = dir.join("Network").join("Cookies");
    if network.is_file() {
        return Some(network);
    }
    let flat = dir.join("Cookies");
    if flat.is_file() {
        return Some(flat);
    }
    None
}

fn modified_ms(db: &Path) -> u128 {
    let mut wal = db.as_os_str().to_os_string();
    wal.push("-wal");
    [db.to_path_buf(), PathBuf::from(wal)]
        .into_iter()
        .filter_map(|p| {
            fs::metadata(p)
                .ok()?
                .modified()
                .ok()?
                .duration_since(UNIX_EPOCH)
                .ok()
                .map(|d| d.as_millis())
        })
        .max()
        .unwrap_or(0)
}

#[derive(Deserialize)]
struct LocalState {
    #[serde(default)]
    profile: Option<LocalStateProfile>,
    #[cfg(windows)]
    #[serde(default)]
    os_crypt: Option<LocalStateOsCrypt>,
}

#[derive(Deserialize)]
struct LocalStateProfile {
    #[serde(default)]
    info_cache: BTreeMap<String, LocalStateProfileInfo>,
}

#[derive(Deserialize)]
struct LocalStateProfileInfo {
    #[serde(default)]
    name: Option<String>,
}

#[cfg(windows)]
#[derive(Deserialize)]
struct LocalStateOsCrypt {
    #[serde(default)]
    encrypted_key: Option<String>,
}

fn read_local_state(root: &Path) -> Option<LocalState> {
    let bytes = read_regular_bounded(&root.join("Local State"), MAX_LOCAL_STATE_BYTES).ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    serde_json::from_str(text).ok()
}

fn local_state_profiles(root: &Path) -> BTreeMap<String, String> {
    let mut names = BTreeMap::new();
    if let Some(state) = read_local_state(root)
        && let Some(profile) = state.profile
    {
        for (id, info) in profile.info_cache {
            // Only accept plain single-component directory names (`sources.ts:424`).
            let plain = !id.is_empty()
                && id != "."
                && id != ".."
                && !id.contains('/')
                && !id.contains('\\');
            if plain {
                let display = info.name.filter(|s| !s.is_empty()).unwrap_or_else(|| id.clone());
                names.insert(id, display);
            }
        }
    }
    names.entry("Default".to_owned()).or_insert_with(|| "Default".to_owned());
    names
}

pub(super) fn zeroize_bytes(buf: &mut [u8]) {
    buf.fill(0);
    std::hint::black_box(buf);
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

#[cfg(any(windows, target_os = "macos"))]
fn read_chromium_source(
    def: &Definition,
    database: &Path,
    scratch: &SnapshotScratch,
    chosen_sites: Option<&[String]>,
) -> Result<CookieRead, (ImportFailure, Option<i32>)> {
    let key = chromium_key(def)?;
    match chosen_sites {
        Some(sites) => read_chromium_cookies(database, &key, scratch, Some(site_filter(sites))),
        None => read_chromium_cookies::<fn(&str) -> bool>(database, &key, scratch, None),
    }
    .map_err(|err| (err, None))
}

#[cfg(windows)]
pub(super) fn read_local_state_dpapi_key(root: &Path) -> Option<ChromiumKey> {
    let encoded = read_local_state(root)?.os_crypt?.encrypted_key?;
    let wrapped = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .ok()?;
    let payload = wrapped.strip_prefix(b"DPAPI")?;
    let mut raw = dpapi_unprotect(payload)?;
    let key: Option<[u8; 32]> = raw.as_slice().try_into().ok();
    zeroize_bytes(&mut raw);
    key.map(ChromiumKey::Gcm)
}

#[cfg(windows)]
fn chromium_key(def: &Definition) -> Result<ChromiumKey, (ImportFailure, Option<i32>)> {
    read_local_state_dpapi_key(&def.root).ok_or((ImportFailure::Key, None))
}

#[cfg(windows)]
#[allow(unsafe_code)]
pub fn dpapi_unprotect(blob: &[u8]) -> Option<Vec<u8>> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
    };

    let len = u32::try_from(blob.len()).ok()?;
    let input = CRYPT_INTEGER_BLOB {
        cbData: len,
        pbData: blob.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: `input` points to valid read-only `blob` bytes for the duration of the synchronous
    // Win32 call; `CryptUnprotectData` allocates `output.pbData` with `LocalAlloc` on success,
    // which we copy, zeroize in place, and unconditionally release via `LocalFree` below.
    let ok = unsafe {
        CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut output)
    };
    if ok.is_err() || output.pbData.is_null() {
        return None;
    }
    // SAFETY: `CryptUnprotectData` succeeded and returned `output.cbData` valid mutable bytes at `pbData`.
    let out_slice = unsafe { std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize) };
    let bytes = out_slice.to_vec();
    zeroize_bytes(out_slice);
    // SAFETY: `output.pbData` was allocated by `CryptUnprotectData` and is freed once here.
    let _ = unsafe { LocalFree(Some(HLOCAL(output.pbData.cast()))) };
    Some(bytes)
}

#[cfg(target_os = "macos")]
fn chromium_key(def: &Definition) -> Result<ChromiumKey, (ImportFailure, Option<i32>)> {
    use super::chromium::derive_cbc_key;

    let allow_service_only = matches!(def.layout, ChromiumLayout::Partition(_));
    let mut password = super::electron::read_macos_keychain_candidates(def.keychain, true, allow_service_only)
        .map_err(|(os_status, _)| (ImportFailure::Key, os_status))?;
    let trimmed_len = trim_trailing_newlines(&password).len();
    let v10 = derive_cbc_key(&password[..trimmed_len], 1003);
    zeroize_bytes(&mut password);
    Ok(ChromiumKey::Cbc { v10, v11: Vec::new() })
}

#[cfg(not(any(windows, target_os = "macos")))]
fn lookup_linux_keyring(candidates: &[&str]) -> Option<[u8; 16]> {
    use std::process::{Command, Stdio};

    use super::chromium::derive_cbc_key;

    let tool = ["/usr/bin/secret-tool", "/bin/secret-tool"]
        .into_iter()
        .find(|p| Path::new(p).is_file())?;
    let bin_dir = Path::new(tool).parent()?;
    candidates.iter().find_map(|app| {
        let mut out = Command::new(tool)
            .current_dir(bin_dir)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .args(["lookup", "application", app])
            .output()
            .ok()?;
        if !out.status.success() {
            zeroize_bytes(&mut out.stdout);
            return None;
        }
        let len = trim_trailing_newlines(&out.stdout).len();
        let key = (len > 0).then(|| derive_cbc_key(&out.stdout[..len], 1));
        zeroize_bytes(&mut out.stdout);
        key
    })
}

#[cfg(not(any(windows, target_os = "macos")))]
fn read_chromium_with_key(
    database: &Path,
    key: &ChromiumKey,
    scratch: &SnapshotScratch,
    chosen_sites: Option<&[String]>,
) -> Result<(CookieRead, ChromiumDecryptStats), (ImportFailure, Option<i32>)> {
    match chosen_sites {
        Some(sites) => read_chromium_cookies_with_stats(database, key, scratch, Some(site_filter(sites))),
        None => read_chromium_cookies_with_stats::<fn(&str) -> bool>(database, key, scratch, None),
    }
    .map_err(|err| (err, None))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn read_chromium_source(
    def: &Definition,
    database: &Path,
    scratch: &SnapshotScratch,
    chosen_sites: Option<&[String]>,
) -> Result<CookieRead, (ImportFailure, Option<i32>)> {
    #[cfg(target_os = "linux")]
    {
        super::electron_linux::read_chromium_interactive(
            def.keyring,
            def.kwallet,
            |key| read_chromium_with_key(database, key, scratch, chosen_sites),
            || lookup_linux_keyring(def.keyring),
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        let key = ChromiumKey::Cbc {
            v10: super::chromium::derive_cbc_key(b"peanuts", 1),
            v11: lookup_linux_keyring(def.keyring).into_iter().collect(),
        };
        let (read, stats) = read_chromium_with_key(database, &key, scratch, chosen_sites)?;
        if stats.v11_seen > 0
            && stats.v11_decrypted == 0
            && stats.v10_decrypted == 0
            && read.cookies.iter().all(is_probe_cookie)
        {
            return Err((ImportFailure::Key, None));
        }
        Ok(read)
    }
}

#[cfg(not(windows))]
pub(super) fn trim_trailing_newlines(bytes: &[u8]) -> &[u8] {
    let mut end = bytes.len();
    while end > 0 && matches!(bytes[end - 1], b'\n' | b'\r') {
        end -= 1;
    }
    &bytes[..end]
}
