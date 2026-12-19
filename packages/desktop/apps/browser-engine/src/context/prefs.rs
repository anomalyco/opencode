//! Loopback proxy validation/matching and fail-closed `CefRequestContext` preference lockdown.

use cef::{CefString, ImplDictionaryValue, ImplPreferenceManager, ImplValue, RequestContext};

use crate::wire::RemoteProxyConfig;

const DEFAULT_PROXY_REALM: &str = "OpenCode Browser Proxy";

/// Validates that a `RemoteProxyConfig` names a strict loopback IP literal (`127.0.0.1` / `::1`,
/// never a hostname like `localhost`), non-zero port, and non-empty Basic credentials.
pub fn validate_proxy(cfg: &RemoteProxyConfig) -> Result<(), &'static str> {
    browser_policy::validate_proxy_endpoint(
        &cfg.host,
        cfg.port,
        cfg.username.as_deref(),
        cfg.password.as_deref(),
    )
}

/// Formats `cfg`'s loopback IP and port into a valid Chromium `fixed_servers` URL (bracketing IPv6).
fn format_proxy_server(cfg: &RemoteProxyConfig) -> String {
    let host = cfg.host.trim();
    let bracketed = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    format!("http://{bracketed}:{}", cfg.port)
}

/// Checks whether a CEF `auth_credentials(is_proxy == 1)` challenge matches `cfg` (`network.ts:57-66`).
pub fn proxy_matches_challenge(
    cfg: &RemoteProxyConfig,
    scheme: &str,
    host: &str,
    port: i32,
    realm: &str,
) -> bool {
    let want_realm = cfg.realm.as_deref().unwrap_or(DEFAULT_PROXY_REALM);
    let cfg_host = cfg.host.trim().trim_start_matches('[').trim_end_matches(']');
    let chal_host = host.trim().trim_start_matches('[').trim_end_matches(']');
    scheme.eq_ignore_ascii_case("basic")
        && chal_host.eq_ignore_ascii_case(cfg_host)
        && port == i32::from(cfg.port)
        && realm == want_realm
}

/// Disables non-proxied UDP WebRTC ICE host gathering on `ctx` (used on the global `Default`
/// context alongside `--disable-features=MediaRouter,DialMediaRouteProvider,CastMediaRouteProvider,WebRtcHideLocalIpsWithMdns`
/// so `NetworkService` opens zero non-loopback UDP listeners and exposes zero local LAN IPs).
pub fn disable_non_proxied_udp(ctx: &RequestContext) {
    let _ = set_and_verify_string_pref(ctx, "webrtc.ip_handling_policy", "disable_non_proxied_udp");
    let _ = set_optional_bool_pref(ctx, "webrtc.multiple_routes_enabled", false);
    let _ = set_optional_bool_pref(ctx, "webrtc.nonproxied_udp_enabled", false);
}

/// Applies full privacy/network lockdown (and mandatory `fixed_servers` + `<-loopback>` proxy for
/// `RemoteServer` contexts) AND reads every required preference back via `ctx.preference(...)` to
/// verify the written values actually took effect. Never falls back to `mode: "direct"`.
pub(super) fn apply_context_prefs(
    ctx: &RequestContext,
    proxy: Option<&RemoteProxyConfig>,
    require_proxy: bool,
) -> bool {
    let mut ok = true;
    match proxy {
        Some(cfg) => {
            if !set_and_verify_proxy_pref(ctx, cfg) {
                ok = false;
            }
        }
        None if require_proxy => return false,
        None => {}
    }
    let webrtc_ok = set_and_verify_string_pref(ctx, "webrtc.ip_handling_policy", "disable_non_proxied_udp");
    // 2 == NETWORK_PREDICTION_NEVER in Chromium's PrefService (supersedes `dns_prefetching.enabled`).
    let pred_ok = set_and_verify_int_pref(ctx, "net.network_prediction_options", 2);
    let quic_ok = set_and_verify_bool_pref(ctx, "net.quic_allowed", false);
    if std::env::var_os("OPENCODE_BROWSER_ENGINE_TRACE").is_some() {
        eprintln!(
            "context_prefs: proxy_ok={ok} webrtc.ip_handling_policy={webrtc_ok} net.network_prediction_options={pred_ok} net.quic_allowed={quic_ok}"
        );
    }
    ok &= webrtc_ok && pred_ok && quic_ok;
    // Optional legacy/global prefs: enforced + verified if registered on a CEF build.
    ok &= set_optional_bool_pref(ctx, "webrtc.multiple_routes_enabled", false);
    ok &= set_optional_bool_pref(ctx, "webrtc.nonproxied_udp_enabled", false);
    ok &= set_optional_string_pref(ctx, "dns_over_https.mode", "off");
    ok &= set_optional_bool_pref(ctx, "dns_prefetching.enabled", false);
    // Lock all 7 hardware-device and File System Access guards to `BLOCK` (2) on isolated contexts.
    for pref in crate::permissions::DEVICE_GUARD_PREFS {
        ok &= set_optional_int_pref(ctx, pref, 2);
    }
    ok &= lock_chrome_services(ctx);
    ok
}

fn set_and_verify_proxy_pref(ctx: &RequestContext, cfg: &RemoteProxyConfig) -> bool {
    let key = CefString::from("proxy");
    if ctx.has_preference(Some(&key)) == 0 || ctx.can_set_preference(Some(&key)) == 0 {
        return false;
    }
    let Some(mut dict) = cef::dictionary_value_create() else { return false };
    let server = format_proxy_server(cfg);
    dict.set_string(Some(&CefString::from("mode")), Some(&CefString::from("fixed_servers")));
    dict.set_string(Some(&CefString::from("server")), Some(&CefString::from(server.as_str())));
    dict.set_string(Some(&CefString::from("bypass_list")), Some(&CefString::from("<-loopback>")));
    let Some(mut val) = cef::value_create() else { return false };
    val.set_dictionary(Some(&mut dict));
    // `CefString::default()` maps to NULL in `cef-rs`, which CEF's `SetPreference` rejects.
    let mut err = CefString::from(" ");
    if ctx.set_preference(Some(&key), Some(&mut val), Some(&mut err)) == 0 {
        eprintln!("context: set_preference(proxy) failed: {err}");
        return false;
    }
    let Some(read_val) = ctx.preference(Some(&key)) else { return false };
    let Some(read_dict) = read_val.dictionary() else { return false };
    let got_mode = CefString::from(&read_dict.string(Some(&CefString::from("mode")))).to_string();
    let got_server = CefString::from(&read_dict.string(Some(&CefString::from("server")))).to_string();
    let got_bypass = CefString::from(&read_dict.string(Some(&CefString::from("bypass_list")))).to_string();
    got_mode == "fixed_servers" && got_server == server && got_bypass == "<-loopback>"
}

fn set_and_verify_string_pref(ctx: &RequestContext, name: &str, value: &str) -> bool {
    set_and_verify_pref(
        ctx,
        name,
        |v| { v.set_string(Some(&CefString::from(value))); },
        |v| CefString::from(&v.string()).to_string() == value,
    )
}

pub(super) fn set_and_verify_bool_pref(ctx: &RequestContext, name: &str, value: bool) -> bool {
    set_and_verify_pref(
        ctx,
        name,
        |v| { v.set_bool(i32::from(value)); },
        |v| (v.bool() != 0) == value,
    )
}

fn set_and_verify_int_pref(ctx: &RequestContext, name: &str, value: i32) -> bool {
    set_and_verify_pref(
        ctx,
        name,
        |v| { v.set_int(value); },
        |v| v.int() == value,
    )
}

/// Sets `name` and reads it back. A pref that cannot be set (a company policy, or one Chromium
/// keeps read-only on an off-the-record context) passes only if it already holds the value: an
/// admin who turned the service off must not lose the pane (READER-7 #624-B1). Every refusal names
/// the pref in the engine log.
fn set_and_verify_pref(
    ctx: &RequestContext,
    name: &str,
    write: impl Fn(&mut cef::Value),
    holds: impl Fn(&cef::Value) -> bool,
) -> bool {
    let key = CefString::from(name);
    let current = || ctx.preference(Some(&key)).is_some_and(|v| holds(&v));
    if ctx.has_preference(Some(&key)) == 0 {
        return refuse_pref(name, "is not registered");
    }
    if !pref_settable(ctx, &key, name) {
        return current() || refuse_pref(name, "is read-only at another value");
    }
    let Some(mut val) = cef::value_create() else { return refuse_pref(name, "has no value to write") };
    write(&mut val);
    let mut err = CefString::from(" ");
    if ctx.set_preference(Some(&key), Some(&mut val), Some(&mut err)) == 0 {
        return refuse_pref(name, &format!("could not be set ({err})"));
    }
    current() || refuse_pref(name, "did not keep the value")
}

fn pref_settable(ctx: &RequestContext, key: &CefString, name: &str) -> bool {
    // Debug builds only: stands in for a policy-locked pref in the policy proof.
    #[cfg(debug_assertions)]
    if std::env::var("OPENCODE_BROWSER_DEBUG_READONLY_PREFS").is_ok_and(|v| v.split(',').any(|n| n == name)) {
        return false;
    }
    #[cfg(not(debug_assertions))]
    let _ = name;
    ctx.can_set_preference(Some(key)) != 0
}

fn refuse_pref(name: &str, why: &str) -> bool {
    eprintln!("engine-prefs: pref {name} {why}; refusing the request context");
    false
}

/// Absent from this build: nothing to set. Present, not settable and not already at the
/// value: fails (READER-7 N9, #624-B1).
fn set_optional(ctx: &RequestContext, name: &str, apply: impl FnOnce() -> bool) -> bool {
    let key = CefString::from(name);
    ctx.has_preference(Some(&key)) == 0 || apply()
}

fn set_optional_string_pref(ctx: &RequestContext, name: &str, value: &str) -> bool {
    set_optional(ctx, name, || set_and_verify_string_pref(ctx, name, value))
}

pub(super) fn set_optional_bool_pref(ctx: &RequestContext, name: &str, value: bool) -> bool {
    set_optional(ctx, name, || set_and_verify_bool_pref(ctx, name, value))
}

fn set_optional_int_pref(ctx: &RequestContext, name: &str, value: i32) -> bool {
    set_optional(ctx, name, || set_and_verify_int_pref(ctx, name, value))
}

/// Turns off, on `ctx`, the Chrome services official's Electron does not contain (READER-7's
/// non-extension audit, `notes/review-rd274.md`), as prefs and content-setting locks; the
/// switches and feature flags are in `cef_runtime.rs`. Applied to `Default` and every isolated
/// context. A pref this build registers but will not take, and does not already hold, fails the
/// whole call, so the caller refuses the context instead of running with the service on (N9).
pub fn lock_chrome_services(ctx: &RequestContext) -> bool {
    const OFF: [&str; 23] = [
        // N1 Safe Browsing.
        "safebrowsing.enabled",
        "safebrowsing.enhanced",
        "safebrowsing.scout_reporting_enabled",
        // N3 sign-in, password manager, local autofill.
        "signin.allowed",
        "credentials_enable_service",
        "credentials_enable_autosignin",
        // The leak check sends a hash of each submitted sign-in to `passwordsleakcheck-pa.googleapis.com`;
        // in Chromium 156 only this pref turns it off (`PasswordLeakDetection` is no longer a feature).
        "profile.password_manager_leak_detection",
        "autofill.profile_enabled",
        "autofill.credit_card_enabled",
        "autofill.enabled",
        "signin.allowed_on_next_startup",
        // N7 payments.
        "payments.can_make_payment_enabled",
        // N6a Privacy Sandbox.
        "privacy_sandbox.m1.topics_enabled",
        "privacy_sandbox.m1.fledge_enabled",
        "privacy_sandbox.m1.ad_measurement_enabled",
        "privacy_sandbox.apis_enabled",
        // N11 Translate and the spelling service (spellcheck stays on, with local dictionaries).
        "translate.enabled",
        "spellcheck.use_spelling_service",
        // N14 the rest of Google's per-page lookups.
        "alternate_error_pages.enabled",
        "search.suggest_enabled",
        "url_keyed_anonymized_data_collection.enabled",
        "domain_reliability.allowed_by_policy",
        "dns_prefetching.enabled",
    ];
    let mut ok = true;
    for name in OFF {
        ok &= set_optional_bool_pref(ctx, name, false);
    }
    // PDFs show inline, top-level and framed, as in official's Electron 44 (its built-in viewer,
    // `navigator.pdfViewerEnabled` true). Set back explicitly: profiles from revisions 7-16 stored
    // `true`, which sent every PDF to the Save dialog.
    ok &= set_optional_bool_pref(ctx, "plugins.always_open_pdf_externally", false);
    // 2 == NETWORK_PREDICTION_NEVER.
    ok &= set_optional_int_pref(ctx, "net.network_prediction_options", 2);
    // The content settings, as their default-scope prefs (`Default` also gets them directly).
    for pref in crate::permissions::chrome_service_setting_prefs() {
        ok &= set_optional_int_pref(ctx, &pref, 2);
    }
    ok
}
