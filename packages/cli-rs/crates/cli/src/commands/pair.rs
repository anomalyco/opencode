//! One-time pairing links. Remote pairing enables the tunnel before requesting its URL.

use std::time::Duration;

use opencode_api::client::Client;
use opencode_local::service_config::Info;
use opencode_service::delegate;
use opencode_service::ts_command::TsCommand;
use opencode_ui::pairing_link::{pairing_qr_link, reachable_urls};
use opencode_ui::qr;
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
        if !consent(&local, &config, args.yes)? {
            return Ok(());
        }
        // Changing the setting restarts the service, and the ensure below starts it again with the tunnel.
        let child = delegate::enable_remote(&TsCommand::from_env())?;
        match delegate::exit_code(crate::signals::wait_child("enable remote access", child, false)?) {
            0 => {}
            code => return Err(Exit(u8::try_from(code).unwrap_or(1)).into()),
        }
    }
    block_on(pair(&local, args))?
}

async fn pair(local: &Local, args: &PairArgs) -> error::Result<()> {
    let found = local.ensure().await?;
    let endpoint = found.service.endpoint;
    let client = endpoint.client(local.transport())?;
    let (urls, hostname) = match args.remote {
        true => remote_target(local, &client).await?,
        false => match args.url.as_deref() {
            Some(url) => (vec![url.to_owned()], None),
            None => {
                let info = client.server_info().await?;
                (info.urls, info.hostname)
            }
        },
    };
    let pairing = client.server_pair().await?;
    print(&links(&urls, &pairing.code, pairing.expires_in, hostname.as_deref()))?;
    if args.remote || args.url.is_some() {
        return Ok(());
    }
    if let Some(hint) = ssh_hint(&endpoint.url) {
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
fn links(urls: &[String], code: &str, expires_in: i64, name: Option<&str>) -> String {
    let links: Vec<String> = urls
        .iter()
        .map(|url| {
            // `new URL(`/auth/connect/${code}`, url).href`.
            opencode_api::js::parse_url(url)
                .and_then(|base| opencode_api::js::join_url(&base, &format!("/auth/connect/{code}")))
                .map_or_else(|_| format!("{url}/auth/connect/{code}"), String::from)
        })
        .collect();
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
    lines.extend(qr_lines(code, urls, name));
    lines.push(String::new());
    lines.join("\n") + "\n"
}

fn qr_lines(code: &str, urls: &[String], name: Option<&str>) -> Vec<String> {
    if reachable_urls(urls).is_empty() {
        return Vec::new();
    }
    let Some(link) = pairing_qr_link(code, urls, name) else {
        return vec![String::new(), "  The addresses are too long for a QR code; open a link instead.".into()];
    };
    vec![
        String::new(),
        qr::render_unicode_compact(&link, 2).split('\n').map(|line| format!("  {line}")).collect::<Vec<_>>().join("\n"),
    ]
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
async fn remote_target(local: &Local, client: &Client) -> error::Result<(Vec<String>, Option<String>)> {
    let attempt = async || -> Option<(Vec<String>, Option<String>)> {
        let route = local.config().read().ok()?.remote?.route;
        let hostname = delegate::tunnel_hostname(&local.paths, &route).ok()??;
        let info = client.server_info().await.ok()?;
        let server_hostname = info.hostname;
        let url = info.urls.into_iter().find(|candidate| {
            opencode_api::js::parse_url(candidate).is_ok_and(|url| url.host_str() == Some(hostname.as_str()))
        })?;
        Some((vec![url], server_hostname))
    };
    let poll = async {
        loop {
            if let Some(target) = attempt().await {
                return target;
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
        let text = links(&["http://127.0.0.1:4096".into(), "http://[::1]:4096/".into()], "abc", 600, None);
        assert_eq!(
            text,
            "\n  Open a link to connect. Links work once and expire in 10 minutes.\n\n  http://127.0.0.1:4096/auth/connect/abc\n  http://[::1]:4096/auth/connect/abc\n\n"
        );
        assert!(links(&[], "abc", 90, None).contains("expire in 2 minutes.\n\n  (no server URLs)\n"));
        let remote = links(&["https://x.example/base".into()], "abc", 600, Some("Workstation"));
        assert!(remote.contains("  https://x.example/auth/connect/abc\n\n  ████"));
        assert!(!links(&["http://localhost.:4096".into()], "abc", 600, None).contains("████"));
        assert!(links(&["https://127.example.com".into()], "abc", 600, None).contains("████"));
        let long = format!("http://{}.example:4096", "a".repeat(400));
        assert!(
            links(&[long], "abc", 600, None)
                .contains("  The addresses are too long for a QR code; open a link instead.\n")
        );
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
            assert_eq!(opencode_ui::pairing_link::is_loopback_host(hostname), expected, "{hostname}");
        }
    }

    #[test]
    fn server_urls_with_non_ascii_hosts_do_not_panic() {
        let url = "https://Bücher.example";
        assert!(matches!(opencode_api::js::parse_url(url), Err(opencode_api::js::UrlError::NonAsciiHost(_))));
        assert!(links(&[url.into()], "abc", 600, None).contains("  https://Bücher.example/auth/connect/abc\n"));
        assert_eq!(ssh_hint(url), None);
    }
}
