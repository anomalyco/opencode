//! One-time pairing links. Remote pairing enables the tunnel before requesting its URL.

use std::net::Ipv4Addr;
use std::time::Duration;

use opencode_api::client::Client;
use opencode_api::generated::ServerInfo;
use opencode_local::service_config::Info;
use opencode_service::delegate;
use opencode_service::ts_command::TsCommand;
use opencode_tui_ui::qr;
use opencode_util::{bail, err, error};

use super::Context;
use super::client::{block_on, connect};
use super::service::Local;
use super::stats::js_round;
use crate::args::PairArgs;
use crate::output::{Exit, print};
use crate::prompt;

const NOT_ENABLED: &str = "Remote access was not enabled. Run `opencode link` to pair without it.";
const DEFAULT_RELAY_URL: &str = "wss://p2p.anoma.ly/ws";

pub const REMOTE_WARNING: &str = "This will expose your OpenCode server to the internet.\nTraffic is end-to-end encrypted, and access is limited to paired devices and your server password.\nTo pair without enabling remote access, run `opencode link` without the --remote flag.";

pub fn run(context: &Context, args: &PairArgs) -> error::Result<()> {
    if let Some(name) = &args.name {
        if args.remote {
            bail!("--name cannot be combined with --remote");
        }
        if args.url.is_some() {
            bail!("--name cannot be combined with --url");
        }
        return super::device::add(context, name);
    }
    if context.server.standalone {
        bail!("--standalone starts a server for this command only; pairing needs one that keeps running.");
    }
    if context.server.server.is_some() {
        if args.remote {
            bail!("--remote cannot be combined with --server");
        }
        return block_on(pair_server(context, args))?;
    }
    let local = Local::from_env()?;
    let config = local.config().read()?;
    if config.disabled == Some(true) {
        bail!("Pairing requires the background service; run `opencode service unset disabled` first");
    }
    if args.remote && args.url.is_some() {
        bail!("--remote cannot be combined with --url");
    }
    if args.remote && config.remote.is_none() {
        block_on(local.assert_remote_allowed(None))??;
        if !consent(&local, &config, args.yes)? {
            return Ok(());
        }
        // Changing the setting restarts the service, and the ensure below starts it again with the tunnel.
        let child = delegate::enable_remote(&TsCommand::from_env()?)?;
        match delegate::exit_code(crate::signals::wait_child("enable remote access", child, false)?) {
            0 => {}
            code => return Err(Exit(u8::try_from(code).unwrap_or(1)).into()),
        }
    }
    block_on(pair(&local, args))?
}

fn p2p_pairing(info: &ServerInfo) -> bool {
    info.experimental.as_ref().and_then(|exp| exp.devices.as_ref()).and_then(|d| d.p2p_pairing) == Some(true)
}

fn server_relays(info: &ServerInfo) -> Vec<String> {
    info.experimental.as_ref().and_then(|exp| exp.devices.as_ref()).and_then(|d| d.relays.clone()).unwrap_or_default()
}

fn custom_relays(relays: &[String]) -> Option<Vec<&str>> {
    let cleaned: Vec<&str> = relays.iter().map(|r| r.trim()).filter(|r| !r.is_empty()).collect();
    if cleaned.is_empty() || (cleaned.len() == 1 && cleaned[0].trim_end_matches('/') == DEFAULT_RELAY_URL) {
        return None;
    }
    Some(cleaned)
}

fn shell_quote(value: &str) -> std::borrow::Cow<'_, str> {
    if !value.is_empty() && value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) {
        return std::borrow::Cow::Borrowed(value);
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    std::borrow::Cow::Owned(out)
}

fn valid_relay_url(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) || trimmed.contains('#') {
        return None;
    }
    let parsed = opencode_api::js::parse_url(trimmed).ok()?;
    if !matches!(parsed.scheme(), "ws" | "wss")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.host_str().is_none_or(str::is_empty)
    {
        return None;
    }
    Some(trimmed)
}

fn valid_remote_server_url(raw: &str) -> Option<&str> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) || trimmed.contains('#') || trimmed.contains('?')
    {
        return None;
    }
    let parsed = opencode_api::js::parse_url(trimmed).ok()?;
    let host = parsed.host_str().filter(|h| !h.is_empty())?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || is_loopback(host)
    {
        return None;
    }
    Some(trimmed)
}

pub(super) fn worker_join_hint(code: &str, info: &ServerInfo) -> Option<String> {
    let devices = info.experimental.as_ref().and_then(|exp| exp.devices.as_ref());
    match devices.and_then(|d| d.p2p_pairing) {
        Some(true) => {
            let relays = devices.and_then(|d| d.relays.as_deref()).and_then(custom_relays)?;
            let relay = relays.into_iter().find_map(valid_relay_url)?;
            Some(format!("opencode-link join --relay {} -- {}", shell_quote(relay), shell_quote(code)))
        }
        Some(false) => {
            let server = info.urls.iter().find_map(|u| valid_remote_server_url(u))?;
            Some(format!("opencode-link join --server {} -- {}", shell_quote(server), shell_quote(code)))
        }
        None => None,
    }
}

async fn server_target(client: &Client, url: Option<&str>) -> error::Result<(Vec<String>, bool, Vec<String>)> {
    let info = client.server_info().await?;
    let devices = p2p_pairing(&info);
    let relays = server_relays(&info);
    let urls = match url {
        Some(url) => vec![url.to_owned()],
        None => info.urls,
    };
    Ok((urls, devices, relays))
}

async fn pair_server(context: &Context, args: &PairArgs) -> error::Result<()> {
    let connected = connect(context).await?;
    let (urls, devices, relays) = server_target(&connected.client, args.url.as_deref()).await?;
    let pairing = connected.client.server_pair().await?;
    print(&links(&urls, &pairing.code, pairing.expires_in, devices, &relays))
}

async fn pair(local: &Local, args: &PairArgs) -> error::Result<()> {
    let found = local.ensure().await?;
    let endpoint = found.service.endpoint;
    let client = endpoint.client(local.transport())?;
    // Before the wait for the tunnel, which such a policy keeps from starting.
    if args.remote {
        local.assert_remote_allowed(Some(&client)).await?;
    }
    let (urls, devices, relays) = match args.remote {
        true => {
            let (url, devices, relays) = remote_target(local, &client).await?;
            (vec![url], devices, relays)
        }
        false => server_target(&client, args.url.as_deref()).await?,
    };
    let pairing = client.server_pair().await?;
    print(&links(&urls, &pairing.code, pairing.expires_in, devices, &relays))?;
    if devices || args.remote || args.url.is_some() {
        return Ok(());
    }
    if let Some(hint) = ssh_hint(&endpoint.url) {
        eprint!("{hint}");
    }
    Ok(())
}

/// The links, QR code, and (for device pairing invitations) the pairing code below the QR, as TS prints them to stdout.
fn links(urls: &[String], code: &str, expires_in: i64, devices: bool, relays: &[String]) -> String {
    let links: Vec<String> = urls
        .iter()
        .map(|url| {
            // `new URL(`/auth/connect/${code}`, url).href`.
            opencode_api::js::parse_url(url)
                .and_then(|base| opencode_api::js::join_url(&base, &format!("/auth/connect/{code}")))
                .map_or_else(|_| format!("{url}/auth/connect/{code}"), String::from)
        })
        .collect();
    // Prefer reachable non-loopback URLs in the QR code so scanning devices do not dial themselves.
    // With device pairing (devices flag on), fall back to all URLs including loopback when none are non-loopback.
    let remote: Vec<&String> = urls
        .iter()
        .filter(|url| !opencode_api::js::parse_url(url).is_ok_and(|url| is_loopback(url.host_str().unwrap_or(""))))
        .collect();
    let qr_urls: Vec<&String> = if devices && remote.is_empty() { urls.iter().collect() } else { remote };
    let mut lines = vec![
        String::new(),
        format!(
            "  Open a link to connect. Links work once and expire in {} minutes.",
            js_round(expires_in as f64 / 60.0)
        ),
        String::new(),
    ];
    if links.is_empty() {
        lines.push("  (no server URLs)".into());
    }
    lines.extend(links.iter().map(|link| format!("  {link}")));
    if devices || !qr_urls.is_empty() {
        let mut map = serde_json::Map::new();
        map.insert("code".into(), serde_json::json!(code));
        if !qr_urls.is_empty() {
            map.insert("urls".into(), serde_json::json!(qr_urls));
        }
        if devices && let Some(relays) = custom_relays(relays) {
            map.insert("relays".into(), serde_json::json!(relays));
        }
        let payload = serde_json::Value::Object(map).to_string();
        lines.push(String::new());
        lines.push(
            qr::render_unicode_compact(&payload, 2)
                .split('\n')
                .map(|line| format!("  {line}"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    if devices {
        lines.push(String::new());
        lines.push(format!("  {code}"));
    }
    lines.push(String::new());
    lines.join("\n") + "\n"
}

/// The SSH port-forwarding hint for a service on a loopback address, for stderr.
fn ssh_hint(endpoint: &str) -> Option<String> {
    let url = opencode_api::js::parse_url(endpoint).ok()?;
    let host = url.host_str()?;
    if !["localhost", "127.0.0.1", "[::1]"].contains(&host) {
        return None;
    }
    let port = url.port().map(|port| port.to_string()).unwrap_or_default();
    Some(
        [
            "  Over SSH? Forward the port, then open the link on your machine:".to_string(),
            format!("  ssh -L {port}:{host}:{port} <host>"),
            format!("  If port {port} is busy locally, forward another port and use it in the link."),
            String::new(),
            "  To connect from other devices, run `opencode service set hostname 0.0.0.0`.".into(),
            String::new(),
        ]
        .join("\n")
            + "\n",
    )
}

pub(crate) fn is_loopback(hostname: &str) -> bool {
    let normalized = hostname.strip_suffix('.').unwrap_or(hostname);
    matches!(normalized, "localhost" | "::1" | "[::1]")
        || normalized.ends_with(".localhost")
        || normalized.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
}

/// `remoteConsent`: remote access is explained and accepted only the first time it is turned on. Returns
/// whether it may be enabled; a refusal without a terminal or a cancel ends the command with its exit code.
fn consent(local: &Local, config: &Info, yes: bool) -> error::Result<bool> {
    if config.remote.is_some() || config.remote_accepted {
        return Ok(true);
    }
    if !yes && !prompt::is_interactive() {
        eprintln!("{REMOTE_WARNING}\nRun interactively or pass --yes to continue.");
        return Err(Exit(1).into());
    }
    prompt::log::warn(REMOTE_WARNING);
    if !yes {
        match prompt::confirm("Expose your server to the internet?").initial_value(true).prompt() {
            Err(prompt::Cancelled) => {
                prompt::cancel(NOT_ENABLED);
                return Err(Exit(130).into());
            }
            Ok(false) => {
                prompt::log::info(NOT_ENABLED);
                return Ok(false);
            }
            Ok(true) => {}
        }
    }
    local.config().accept_remote()?;
    Ok(true)
}

/// Tunnel attachment runs in the background. Poll `/api/info` until it is ready; get the route from this channel's
/// service config.
async fn remote_target(local: &Local, client: &Client) -> error::Result<(String, bool, Vec<String>)> {
    let attempt = async || -> Option<(String, bool, Vec<String>)> {
        let route = local.config().read().ok()?.remote?.route;
        let hostname = delegate::tunnel_hostname(&local.paths, &route).ok()??;
        let info = client.server_info().await.ok()?;
        let devices = p2p_pairing(&info);
        let relays = server_relays(&info);
        let url = info.urls.into_iter().find(|candidate| {
            opencode_api::js::parse_url(candidate).is_ok_and(|url| url.host_str() == Some(hostname.as_str()))
        })?;
        Some((url, devices, relays))
    };
    let poll = async {
        loop {
            if let Some(url) = attempt().await {
                return url;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(180), poll)
        .await
        .map_err(|_| {
            err!(
                "Timed out waiting for the remote tunnel; run `opencode link --remote` again to retry.\nBehind an HTTP proxy, give the background service its address with `opencode service set env HTTPS_PROXY <url>` (and `NO_PROXY` for hosts to reach directly)."
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_follow_the_server_urls() {
        let text = links(&["http://127.0.0.1:4096".into(), "http://[::1]:4096/".into()], "abc", 600, false, &[]);
        assert_eq!(
            text,
            "\n  Open a link to connect. Links work once and expire in 10 minutes.\n\n  http://127.0.0.1:4096/auth/connect/abc\n  http://[::1]:4096/auth/connect/abc\n\n"
        );
        // Legacy 22-char base64url codes (no invitation id) stay in legacy mode.
        let legacy_token = links(&["http://127.0.0.1:4096".into()], "ABEiM0RVZneImaq7zN3u_w", 300, false, &[]);
        assert!(!legacy_token.contains("████"));
        assert!(!legacy_token.ends_with("\n\n  ABEiM0RVZneImaq7zN3u_w\n\n"));
        assert!(links(&[], "abc", 90, false, &[]).contains("expire in 2 minutes.\n\n  (no server URLs)\n"));
        let remote = links(&["https://x.example/base".into()], "abc", 600, false, &[]);
        assert!(remote.contains("  https://x.example/auth/connect/abc\n\n  ████"));
        assert!(!links(&["http://localhost.:4096".into()], "abc", 600, false, &[]).contains("████"));
        assert!(links(&["https://127.example.com".into()], "abc", 600, false, &[]).contains("████"));
    }

    #[test]
    fn device_links_always_include_qr_and_code() {
        let code = "ABEiM0RVZneImaq7zN3u_w";
        let loopback = links(&["http://127.0.0.1:4096".into(), "http://[::1]:4096".into()], code, 300, true, &[]);
        let expected_loopback_qr = qr::render_unicode_compact(
            &serde_json::json!({ "code": code, "urls": ["http://127.0.0.1:4096", "http://[::1]:4096"] }).to_string(),
            2,
        )
        .split('\n')
        .map(|line| format!("  {line}"))
        .collect::<Vec<_>>()
        .join("\n");
        assert!(loopback.contains("expire in 5 minutes."));
        assert!(loopback.contains(&expected_loopback_qr));
        assert!(loopback.ends_with(&format!("\n\n  {code}\n\n")));

        let mixed = links(&["http://127.0.0.1:4096".into(), "http://192.168.1.20:4096".into()], code, 300, true, &[]);
        let expected_remote_qr = qr::render_unicode_compact(
            &serde_json::json!({ "code": code, "urls": ["http://192.168.1.20:4096"] }).to_string(),
            2,
        )
        .split('\n')
        .map(|line| format!("  {line}"))
        .collect::<Vec<_>>()
        .join("\n");
        assert!(mixed.contains(&format!("  http://127.0.0.1:4096/auth/connect/{code}")));
        assert!(mixed.contains(&format!("  http://192.168.1.20:4096/auth/connect/{code}")));
        assert!(mixed.contains(&expected_remote_qr));
        assert!(mixed.ends_with(&format!("\n\n  {code}\n\n")));

        let flagged = links(&["http://127.0.0.1:4096".into()], "CUSTOM", 300, true, &[]);
        assert!(flagged.contains("████") && flagged.ends_with("\n\n  CUSTOM\n\n"));
    }

    #[test]
    fn qr_omits_default_relay_and_includes_custom_relays() {
        let code = "ABEiM0RVZneImaq7zN3u_w";
        let urls = vec!["http://127.0.0.1:4096".to_owned()];
        let base = links(&urls, code, 300, true, &[]);
        assert_eq!(links(&urls, code, 300, true, &["wss://p2p.anoma.ly/ws".into()]), base);
        assert_eq!(links(&urls, code, 300, true, &[" wss://p2p.anoma.ly/ws/ ".into()]), base);

        let custom = vec!["wss://relay.example.com/ws".to_owned()];
        let expected_qr = qr::render_unicode_compact(
            &serde_json::json!({ "code": code, "urls": urls, "relays": custom }).to_string(),
            2,
        )
        .split('\n')
        .map(|line| format!("  {line}"))
        .collect::<Vec<_>>()
        .join("\n");
        let out = links(&urls, code, 300, true, &custom);
        assert_ne!(out, base);
        assert!(out.contains(&expected_qr));

        let remote_urls = vec!["https://remote.example".to_owned()];
        assert_eq!(links(&remote_urls, code, 300, false, &custom), links(&remote_urls, code, 300, false, &[]));

        let empty_qr = qr::render_unicode_compact(&serde_json::json!({ "code": code }).to_string(), 2)
            .split('\n')
            .map(|line| format!("  {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(links(&[], code, 300, true, &[]).contains(&empty_qr));

        let relay_info: ServerInfo = serde_json::from_value(serde_json::json!({
            "version": "1", "pid": 1, "urls": ["https://remote.example"], "paths": { "tmp": "/tmp" },
            "experimental": { "devices": { "p2pPairing": true, "relays": ["wss://relay.example.com/ws"] } },
        }))
        .unwrap();
        assert_eq!(
            worker_join_hint(code, &relay_info).as_deref(),
            Some("opencode-link join --relay 'wss://relay.example.com/ws' -- ABEiM0RVZneImaq7zN3u_w")
        );
        let server_info: ServerInfo = serde_json::from_value(serde_json::json!({
            "version": "1", "pid": 1, "urls": ["http://127.0.0.1:4096", "https://remote.example/"], "paths": { "tmp": "/tmp" },
            "experimental": { "devices": { "p2pPairing": false, "relays": ["wss://relay.example.com/ws"] } },
        }))
        .unwrap();
        assert_eq!(
            worker_join_hint(code, &server_info).as_deref(),
            Some("opencode-link join --server 'https://remote.example' -- ABEiM0RVZneImaq7zN3u_w")
        );
    }

    /// device.test.ts "service URL classification".
    #[test]
    fn loopback_hosts_match_typescript() {
        for (hostname, expected) in [
            ("localhost", true),
            ("localhost.", true),
            ("api.localhost.", true),
            ("127.0.0.1", true),
            ("127.example.com", false),
            ("::1", true),
            ("[::1]", true),
            ("example.com", false),
        ] {
            assert_eq!(is_loopback(hostname), expected, "{hostname}");
        }
    }

    #[test]
    fn server_urls_with_non_ascii_hosts_do_not_panic() {
        let url = "https://Bücher.example";
        assert!(matches!(opencode_api::js::parse_url(url), Err(opencode_api::js::UrlError::NonAsciiHost(_))));
        assert!(
            links(&[url.into()], "abc", 600, false, &[])
                .contains("  https://Bücher.example/auth/connect/abc\n\n  ████")
        );
        assert_eq!(ssh_hint(url), None);
    }

    #[test]
    fn rejects_standalone_and_remote_with_server() {
        use crate::args::ServerFlags;

        let standalone =
            Context { server: ServerFlags { standalone: true, server: None }, args: Vec::new(), resume_token: None };
        let args = PairArgs { name: None, url: None, remote: false, yes: false };
        assert_eq!(
            run(&standalone, &args).unwrap_err().to_string(),
            "--standalone starts a server for this command only; pairing needs one that keeps running."
        );

        let explicit = Context {
            server: ServerFlags { standalone: false, server: Some("http://127.0.0.1:1".into()) },
            args: Vec::new(),
            resume_token: None,
        };
        let remote = PairArgs { name: None, url: None, remote: true, yes: false };
        assert_eq!(run(&explicit, &remote).unwrap_err().to_string(), "--remote cannot be combined with --server");
    }
}
