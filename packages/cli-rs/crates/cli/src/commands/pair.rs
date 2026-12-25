//! One-time pairing links. Remote pairing enables the tunnel before requesting its URL.

use std::net::Ipv4Addr;
use std::time::Duration;

use opencode_api::client::Client;
use opencode_local::service_config::Info;
use opencode_service::delegate;
use opencode_service::ts_command::TsCommand;
use opencode_tui_ui::qr;
use opencode_util::{bail, err, error};

use super::Context;
use super::client::block_on;
use super::service::Local;
use super::stats::js_round;
use crate::args::PairArgs;
use crate::output::{Exit, print};
use crate::prompt;

const NOT_ENABLED: &str = "Remote access was not enabled. To pair locally, run `opencode pair`.";

pub const REMOTE_WARNING: &str = "This will expose your OpenCode server to the internet.\nTraffic is end-to-end encrypted, and access requires your server password.\nTo pair locally instead, run `opencode pair` without the --remote flag.";

pub fn run(_context: &Context, args: &PairArgs) -> error::Result<()> {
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
    block_on(pair(&local, args, config.hostname.as_deref()))?
}

async fn pair(local: &Local, args: &PairArgs, hostname: Option<&str>) -> error::Result<()> {
    let found = local.ensure().await?;
    let endpoint = found.service.endpoint;
    let client = endpoint.client(local.transport())?;
    // Before the wait for the tunnel, which such a policy keeps from starting.
    if args.remote {
        local.assert_remote_allowed(Some(&client)).await?;
    }
    let urls = match args.remote {
        true => vec![remote_url(local, &client).await?],
        false => server_urls(&client, args.url.as_deref()).await?,
    };
    let pairing = client.server_pair().await?;
    print(&links(&urls, &pairing.code, pairing.expires_in))?;
    if args.remote || args.url.is_some() {
        return Ok(());
    }
    if let Some(hint) = ssh_hint(&endpoint.url, &urls, hostname) {
        eprint!("{hint}");
    }
    Ok(())
}

/// `serverURLs`: the `--url` given, else the server's own URLs.
pub(crate) async fn server_urls(client: &Client, url: Option<&str>) -> error::Result<Vec<String>> {
    match url {
        Some(url) => Ok(vec![url.to_owned()]),
        None => Ok(client.server_info().await?.urls),
    }
}

/// The links, and a QR code of the reachable ones, as TS prints them to stdout.
fn links(urls: &[String], code: &str, expires_in: i64) -> String {
    let links: Vec<String> = urls
        .iter()
        .map(|url| {
            // `new URL(`/auth/connect/${code}`, url).href`.
            opencode_api::js::parse_url(url)
                .and_then(|base| opencode_api::js::join_url(&base, &format!("/auth/connect/{code}")))
                .map_or_else(|_| format!("{url}/auth/connect/{code}"), String::from)
        })
        .collect();
    // Loopback URLs are useless to the scanning device, so the QR code only carries reachable addresses.
    let remote = remote_urls(urls);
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
    if !remote.is_empty() {
        let payload = serde_json::json!({ "code": code, "urls": remote }).to_string();
        lines.push(String::new());
        lines.push(
            qr::render_unicode_compact(&payload, 2)
                .split('\n')
                .map(|line| format!("  {line}"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    lines.push(String::new());
    lines.join("\n") + "\n"
}

fn remote_urls(urls: &[String]) -> Vec<&String> {
    urls.iter()
        .filter(|url| !opencode_api::js::parse_url(url).is_ok_and(|url| is_loopback(url.host_str().unwrap_or(""))))
        .collect()
}

/// The SSH port-forwarding hint for a service on a loopback address, for stderr.
fn ssh_hint(endpoint: &str, urls: &[String], hostname: Option<&str>) -> Option<String> {
    // Wildcard binds register a loopback URL so local clients can dial them; skip the hint when the
    // server already advertises a non-loopback URL or is configured to bind a wildcard host.
    if !remote_urls(urls).is_empty() || matches!(hostname, Some("0.0.0.0" | "::" | "[::]")) {
        return None;
    }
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
async fn remote_url(local: &Local, client: &Client) -> error::Result<String> {
    let attempt = async || -> Option<String> {
        let route = local.config().read().ok()?.remote?.route;
        let hostname = delegate::tunnel_hostname(&local.paths, &route).ok()??;
        let info = client.server_info().await.ok()?;
        info.urls.into_iter().find(|candidate| {
            opencode_api::js::parse_url(candidate).is_ok_and(|url| url.host_str() == Some(hostname.as_str()))
        })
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
                "Timed out waiting for the remote tunnel; run `opencode pair --remote` again to retry.\nBehind an HTTP proxy, give the background service its address with `opencode service set env HTTPS_PROXY <url>` (and `NO_PROXY` for hosts to reach directly)."
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_follow_the_server_urls() {
        let text = links(&["http://127.0.0.1:4096".into(), "http://[::1]:4096/".into()], "abc", 600);
        assert_eq!(
            text,
            "\n  Open a link to connect. Links work once and expire in 10 minutes.\n\n  http://127.0.0.1:4096/auth/connect/abc\n  http://[::1]:4096/auth/connect/abc\n\n"
        );
        assert!(links(&[], "abc", 90).contains("expire in 2 minutes.\n\n  (no server URLs)\n"));
        let remote = links(&["https://x.example/base".into()], "abc", 600);
        assert!(remote.contains("  https://x.example/auth/connect/abc\n\n  ████"));
        assert!(!links(&["http://localhost.:4096".into()], "abc", 600).contains("████"));
        assert!(links(&["https://127.example.com".into()], "abc", 600).contains("████"));
    }

    /// machine.test.ts "machine reach".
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
        assert!(links(&[url.into()], "abc", 600).contains("  https://Bücher.example/auth/connect/abc\n\n  ████"));
        assert_eq!(ssh_hint(url, &[], None), None);
    }

    #[test]
    fn ssh_hint_skips_wildcard_and_remote_services() {
        let local = ["http://127.0.0.1:4096".to_owned()];
        let local_v6 = ["http://[::1]:4096".to_owned()];
        let lan = ["http://127.0.0.1:4096".to_owned(), "http://192.168.1.20:4096".to_owned()];
        assert!(ssh_hint("http://127.0.0.1:4096", &local, None).is_some());
        assert!(ssh_hint("http://127.0.0.1:4096", &local, Some("127.0.0.1")).is_some());
        assert_eq!(ssh_hint("http://127.0.0.1:4096", &lan, None), None);
        assert_eq!(ssh_hint("http://127.0.0.1:4096", &local, Some("0.0.0.0")), None);
        assert_eq!(ssh_hint("http://[::1]:4096", &local_v6, Some("::")), None);
        assert_eq!(ssh_hint("http://[::1]:4096", &local_v6, Some("[::]")), None);
        assert_eq!(ssh_hint("http://192.168.1.20:4096", &[], None), None);
    }
}
