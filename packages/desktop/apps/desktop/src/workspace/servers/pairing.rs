//! Server addresses and pairing links (Desktop's `servers/connect/pairing.ts`,
//! `normalizeServerUrl`): pure URL/link parsing lives in `opencode_runtime::pairing`, while this
//! module handles HTTP redemption of a link's single-use code for the server token.

use std::fmt;
use std::time::Duration;

pub use opencode_runtime::pairing::*;
use opencode_runtime::server_machine::{SecretString, wipe_string};

/// A redeemed pairing: the address it reached and the token that signs in there.
#[derive(PartialEq, Eq)]
pub struct Pairing {
    pub url: String,
    pub password: SecretString,
}

impl fmt::Debug for Pairing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pairing")
            .field("url", &self.url)
            .field("password", &self.password)
            .finish()
    }
}

/// What redeeming a link came to.
pub enum Redeemed {
    Paired(Pairing),
    /// A server answered that the code is spent.
    Expired,
    /// No address answered.
    Unreachable,
    /// A pairing token without a direct HTTP server URL (peer-to-peer transport unavailable).
    WordCodePending,
}

/// `redeemPairingLink`: tries every address at once, 5 s each. The code is single-use, so at most
/// one succeeds; the first address (the one the user chose in Pairing) wins when it answers within
/// a second of another, as a local address stops working away from its network. Blocks: run it
/// off the app's thread. A page has no threads: it tries the addresses one after another, the
/// chosen one first.
pub async fn redeem(link: &Link) -> Redeemed {
    if link.urls.is_empty() {
        return Redeemed::WordCodePending;
    }
    #[cfg(target_arch = "wasm32")]
    return redeem_in_turn(link).await;
    #[cfg(not(target_arch = "wasm32"))]
    redeem_at_once(link)
}

#[cfg(target_arch = "wasm32")]
#[cfg_attr(target_arch = "wasm32", inline(never))]
fn step_redeem(url: &str, outcome: Result<SecretString, bool>, expired: &mut bool) -> Option<Redeemed> {
    match outcome {
        Ok(token) => Some(Redeemed::Paired(Pairing { url: url.to_owned(), password: token })),
        Err(true) => {
            *expired = true;
            None
        }
        Err(false) => None,
    }
}

#[cfg(target_arch = "wasm32")]
async fn redeem_in_turn(link: &Link) -> Redeemed {
    let mut expired = false;
    for url in link.urls.iter().take(MAX_REDEEM_URLS) {
        let outcome = connect(url, &link.code).await;
        if let Some(redeemed) = step_redeem(url, outcome, &mut expired) {
            return redeemed;
        }
    }
    if expired { Redeemed::Expired } else { Redeemed::Unreachable }
}

#[cfg(not(target_arch = "wasm32"))]
fn redeem_at_once(link: &Link) -> Redeemed {
    let (tx, rx) = std::sync::mpsc::channel::<(usize, Result<SecretString, bool>)>();
    for (i, url) in link.urls.iter().take(MAX_REDEEM_URLS).enumerate() {
        let (tx, url, code) = (tx.clone(), url.clone(), link.code.clone());
        std::thread::spawn(move || {
            tx.send((i, opencode_kit::async_task::block_on_fast(connect(&url, &code)))).ok();
        });
    }
    drop(tx);
    let mut paired: Option<(usize, SecretString)> = None;
    let mut expired = false;
    let mut first_answered: Option<bool> = None;
    let mut deadline: Option<rune::time::Instant> = None;
    loop {
        let next = match deadline {
            Some(at) => rx.recv_timeout(at.saturating_duration_since(rune::time::Instant::now())).ok(),
            None => rx.recv().ok(),
        };
        let Some((i, result)) = next else { break };
        if i == 0 {
            first_answered = Some(matches!(result, Ok(_) | Err(true)));
        }
        match result {
            Ok(token) if paired.is_none() => {
                paired = Some((i, token));
                if i == 0 {
                    break;
                }
                deadline = Some(rune::time::Instant::now() + Duration::from_secs(1));
            }
            Err(true) => expired = true,
            _ => {}
        }
        if paired.is_some() && first_answered.is_some() {
            break;
        }
    }
    let Some((i, token)) = paired else { return if expired { Redeemed::Expired } else { Redeemed::Unreachable } };
    // The token works on every address: keep the first one when it answers.
    if i != 0 && first_answered == Some(true) {
        let first_url = &link.urls[0];
        let first_ok = matches!(
            opencode_kit::async_task::block_on_fast(
                super::check_secret(first_url, None, Some(&token), Duration::from_secs(5))
            ),
            super::Health::Healthy { .. }
        );
        if first_ok {
            return Redeemed::Paired(Pairing { url: first_url.clone(), password: token });
        }
    }
    Redeemed::Paired(Pairing { url: link.urls[i].clone(), password: token })
}

/// Maximum response body accepted from `/auth/connect/<code>` (matching `opencode_kit::pairing`).
const MAX_REDEEM_URLS: usize = 16;
const MAX_REDEEM_BYTES: u64 = 64 << 10;

#[derive(serde::Deserialize)]
struct TokenResponse {
    token: Option<String>,
}

pub(super) fn is_loopback(base: &str) -> bool {
    let authority = base.trim().split("://").nth(1).unwrap_or("").split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if let Some(rest) = authority.strip_prefix('[') {
        rest.split_once(']').map_or(authority, |(h, _)| h)
    } else {
        authority.rsplit_once(':').map_or(authority, |(h, p)| if p.parse::<u16>().is_ok() { h } else { authority })
    };
    let host = host.strip_suffix('.').unwrap_or(host);
    host.eq_ignore_ascii_case("localhost")
        || (host.len() > 10 && host.as_bytes()[host.len() - 10..].eq_ignore_ascii_case(b".localhost"))
        || host.parse::<std::net::IpAddr>().is_ok_and(|ip| match ip {
            std::net::IpAddr::V4(v4) => v4.is_loopback(),
            std::net::IpAddr::V6(v6) => v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback()),
        })
}

fn is_json_content_type(content_type: &str) -> bool {
    let media = content_type.split(';').next().unwrap_or("").trim();
    media.eq_ignore_ascii_case("application/json")
        || (media.len() >= 5 && media.as_bytes()[media.len() - 5..].eq_ignore_ascii_case(b"+json"))
}

#[cfg(target_arch = "wasm32")]
type ConnectResponse = ureq::Response;
#[cfg(not(target_arch = "wasm32"))]
type ConnectResponse = ureq::http::Response<ureq::Body>;

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn build_connect_agent(url: &str) -> ureq::Agent {
    let config = net_trust::agent_config_for(url)
        .timeout_global(Some(Duration::from_secs(5)))
        .http_status_as_error(false)
        .max_redirects(0);
    net_trust::build_agent(if is_loopback(url) { config.proxy(None) } else { config }.build())
}

#[cfg(target_arch = "wasm32")]
#[cfg_attr(target_arch = "wasm32", inline(never))]
fn start_connect(url: &str, code: &str) -> ureq::SendFuture {
    build_connect_agent(url)
        .get([url, "/auth/connect/", code].concat())
        .header("Accept", "application/json")
        .call_async()
}

#[cfg(not(target_arch = "wasm32"))]
fn run_connect(url: &str, code: &str) -> Result<ConnectResponse, bool> {
    build_connect_agent(url)
        .get([url, "/auth/connect/", code].concat())
        .header("Accept", "application/json")
        .call()
        .map_err(|_| false)
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn parse_connect_response(mut resp: ConnectResponse) -> Result<SecretString, bool> {
    if resp.status().as_u16() == 401 {
        return Err(true);
    }
    if resp.status().as_u16() != 200 {
        return Err(false);
    }
    let content_type = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("");
    if !is_json_content_type(content_type) {
        return Err(false);
    }
    let mut body = net_trust::read_body_string_limited(resp.body_mut(), MAX_REDEEM_BYTES).map_err(|_| false)?;
    let parsed = serde_json::from_str::<TokenResponse>(&body)
        .ok()
        .and_then(|r| r.token)
        .filter(|t| !t.is_empty())
        .map(SecretString::new);
    wipe_string(&mut body);
    parsed.ok_or(false)
}

/// `GET /auth/connect/<code>` on `url`: the session token, or whether the server refused it (401).
/// Never follows redirects so the single-use code cannot leak to another host.
async fn connect(url: &str, code: &str) -> Result<SecretString, bool> {
    #[cfg(target_arch = "wasm32")]
    let resp = start_connect(url, code).await.map_err(|_| false)?;
    #[cfg(not(target_arch = "wasm32"))]
    let resp = run_connect(url, code)?;
    parse_connect_response(resp)
}

const LOOPBACK_PAIRING_ERROR: &str = "That server only listens on localhost, so this computer can’t reach it. Turn on Remote access in Settings → Devices on that server or run opencode pair --remote to connect from another computer.";

enum PairPlan {
    Reuse(String, Pairing),
    Redeem(Link),
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn prepare_pair(value: &str, last: Option<(String, Pairing)>) -> Result<PairPlan, super::machine::Error> {
    use super::machine::Error;
    let Some(mut link) = pairing_link(value) else {
        return Err(if legacy_pairing_link(value) {
            Error::Redeem(opencode_i18n::t!("server.connect.link.legacy").to_owned())
        } else {
            Error::LinkInvalid
        });
    };
    if !link.urls.is_empty() {
        let own_page_server = cfg!(target_arch = "wasm32")
            && super::runtime::own_server()
                .is_some_and(|own| link.urls.iter().any(|u| super::runtime::same_endpoint_base(u, &own.base)));
        if !own_page_server {
            if link.urls.iter().all(|u| is_loopback(u)) {
                return Err(Error::Redeem(LOOPBACK_PAIRING_ERROR.to_owned()));
            }
            link.urls.retain(|u| !is_loopback(u));
        }
    }
    let Some((_, p)) = last.filter(|(code, _)| *code == link.code) else {
        return Ok(PairPlan::Redeem(link));
    };
    let url = if link.urls.contains(&p.url) { p.url } else { link.urls.first().cloned().unwrap_or(p.url) };
    Ok(PairPlan::Reuse(link.code, Pairing { url, password: p.password }))
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn finish_redeem(redeemed: Redeemed, link: Link) -> Result<(String, Pairing), super::machine::Error> {
    use super::machine::Error;
    match redeemed {
        Redeemed::Paired(p) => Ok((link.code, p)),
        Redeemed::Expired => Err(Error::Redeem(opencode_i18n::t!("server.connect.link.expired").to_owned())),
        Redeemed::Unreachable => Err(Error::Redeem(opencode_i18n::t!(
            "server.connect.link.unreachable",
            url = link.urls.join(", ")
        ))),
        Redeemed::WordCodePending => Err(Error::Redeem(opencode_i18n::t!("rune.dialog.server.wordCodePending").to_owned())),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn format_p2p_error(err: &opencode_p2p::P2pError) -> String {
    match err {
        opencode_p2p::P2pError::LibraryUnavailable { .. } => {
            opencode_i18n::t!("rune.dialog.server.p2pLibraryMissing").to_owned()
        }
        opencode_p2p::P2pError::NotFound => opencode_i18n::t!("server.connect.link.expired").to_owned(),
        opencode_p2p::P2pError::CodeUnavailable(opencode_p2p::PairStatus::Used) => {
            "That code was already used. Create a new one in Settings › Link.".to_owned()
        }
        opencode_p2p::P2pError::CodeUnavailable(opencode_p2p::PairStatus::Closed) => {
            "That code was cancelled or expired. Create a new one in Settings › Link.".to_owned()
        }
        opencode_p2p::P2pError::InvalidCode(_) => opencode_i18n::t!("server.connect.link.invalid").to_owned(),
        other => format!("Peer-to-peer pairing failed: {other}"),
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// Legacy flag-off servers also issue 22-char base64url codes without publishing to the P2P relay,
/// and LAN-only networks may not reach the relay. Fall back to HTTP `/auth/connect` when
/// `libblood_p2p` is unavailable, the relay could not be reached before lookup resolved, or
/// `pair_lookup` returned `not_found` (never on `used`, `closed`, bad signature, bad MAC, or
/// post-lookup connection/handshake failures).
fn p2p_error_allows_http_fallback(err: &opencode_p2p::P2pError) -> bool {
    matches!(
        err,
        opencode_p2p::P2pError::LibraryUnavailable { .. }
            | opencode_p2p::P2pError::NotFound
            | opencode_p2p::P2pError::RelayUnavailable(_)
    )
}

#[cfg(not(target_arch = "wasm32"))]
enum P2pPairOutcome {
    Done(super::machine::Event),
    FallbackHttp,
}

#[cfg(not(target_arch = "wasm32"))]
async fn try_pair_p2p(attempt: u64, link: &Link) -> P2pPairOutcome {
    use super::machine::{Error, Event, Http};
    if !is_pair_token(&link.code) {
        return P2pPairOutcome::FallbackHttp;
    }
    let has_http_urls = !link.urls.is_empty();
    if !opencode_p2p::is_library_available() {
        return if has_http_urls {
            P2pPairOutcome::FallbackHttp
        } else {
            P2pPairOutcome::Done(Event::SubmitFailed {
                attempt,
                error: Error::Redeem(opencode_i18n::t!("rune.dialog.server.p2pLibraryMissing").to_owned()),
            })
        };
    }
    let seed = match super::p2p_identity::load_or_create_seed() {
        Ok(s) => s,
        Err(msg) => {
            return P2pPairOutcome::Done(Event::SubmitFailed { attempt, error: Error::Redeem(msg) });
        }
    };
    let relays = if link.relays.is_empty() {
        super::p2p_identity::default_relays()
    } else {
        link.relays.clone()
    };
    let hostname = super::p2p_identity::local_hostname();
    let platform = super::p2p_identity::local_platform();
    let code = link.code.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    if let Err(err) = std::thread::Builder::new()
        .name("opencode-p2p-pair".to_owned())
        .spawn(move || {
            let res = opencode_p2p::pair_with_token(&code, &relays, &seed, "client", &hostname, platform);
            let _ = tx.send(res);
        })
    {
        return P2pPairOutcome::Done(Event::SubmitFailed {
            attempt,
            error: Error::Redeem(format!("Failed to start pairing thread: {err}")),
        });
    }
    let enrolled = match rx.recv() {
        Ok(Ok(e)) => e,
        Ok(Err(err)) => {
            if has_http_urls && p2p_error_allows_http_fallback(&err) {
                return P2pPairOutcome::FallbackHttp;
            }
            return P2pPairOutcome::Done(Event::SubmitFailed {
                attempt,
                error: Error::Redeem(format_p2p_error(&err)),
            });
        }
        Err(_) => {
            return P2pPairOutcome::Done(Event::SubmitFailed {
                attempt,
                error: Error::ConnectionFailed,
            });
        }
    };

    let p2p_srv = opencode_kit::client::Server::p2p(opencode_kit::client::P2pServerConfig::new(
        enrolled.server_peer_id,
        enrolled.relay_urls.clone(),
        seed,
    ));
    let probe = opencode_kit::servers::probe::probe_server_conn(
        &p2p_srv,
        Duration::from_secs(15),
        opencode_kit::servers::probe::PROBE_RETRIES,
        opencode_kit::servers::probe::PROBE_RETRY_DELAY,
    )
    .await;
    // The single-use pairing code is already spent once enrollment succeeds, so save the server
    // even if the initial `/api/info` probe fails (falling back to `server_name`, link name, or
    // `Server::label()`'s short key).
    let probe_hostname = match probe {
        opencode_kit::servers::ProbeResult::Healthy { hostname, .. } => hostname,
        opencode_kit::servers::ProbeResult::Unauthorized
        | opencode_kit::servers::ProbeResult::Unreachable => None,
    };
    let server_name = enrolled
        .server_name
        .or(probe_hostname)
        .or_else(|| link.name.clone());
    P2pPairOutcome::Done(Event::SubmitSucceeded {
        attempt,
        http: Http {
            url: format!("p2p://{}", enrolled.server_peer_id_hex),
            username: None,
            password: None,
            relays: Some(enrolled.relay_urls),
            p2p_device_id: Some(enrolled.device_id),
            server_name,
        },
    })
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn finish_pair(
    attempt: u64,
    code: String,
    paired: Pairing,
    health: super::Health,
) -> (super::machine::Event, Option<(String, Pairing)>) {
    use super::machine::{Error, Event, Http};
    let error = match health {
        super::Health::Healthy { hostname } => {
            return (
                Event::SubmitSucceeded {
                    attempt,
                    http: Http {
                        url: paired.url,
                        username: None,
                        password: Some(paired.password),
                        relays: None,
                        p2p_device_id: None,
                        server_name: hostname,
                    },
                },
                None,
            );
        }
        super::Health::Unauthorized => Error::Unauthorized,
        super::Health::Unreachable => Error::ConnectionFailed,
    };
    (Event::SubmitFailed { attempt, error }, Some((code, paired)))
}

/// `controller.ts`'s `pair`: prefers native `blood-p2p` for 22-character pairing tokens, else redeems an HTTP
/// connect link (or reuses the token of the code it redeemed last) and checks the server.
pub(super) async fn pair(
    attempt: u64,
    value: &str,
    route: super::machine::PairRoute,
    last: Option<(String, Pairing)>,
) -> (super::machine::Event, Option<(String, Pairing)>) {
    use super::machine::Event;
    use super::machine::PairRoute;
    let (preferred, direct) = match route {
        PairRoute::Automatic(preferred) => (preferred, None),
        PairRoute::Direct(url) => (None, Some(url)),
    };
    #[cfg(not(target_arch = "wasm32"))]
    let keep_http_origin = preferred
        .as_deref()
        .is_some_and(|u| u.starts_with("http://") || u.starts_with("https://"));
    #[cfg(not(target_arch = "wasm32"))]
    if direct.is_none()
        && let Some(link) = pairing_link(value)
        && is_pair_token(&link.code)
        && !(keep_http_origin && link.urls.iter().any(|u| !is_loopback(u)))
    {
        match try_pair_p2p(attempt, &link).await {
            P2pPairOutcome::Done(ev) => return (ev, None),
            P2pPairOutcome::FallbackHttp => {}
        }
    }
    let plan = if let Some(url) = direct {
        // Explicit HTTP endpoints include local tunnels. Ignore all addresses in the pasted
        // link and never reuse a token redeemed at a different endpoint.
        match last.filter(|(c, p)| c == value && p.url == url) {
            Some((code, paired)) => PairPlan::Reuse(code, paired),
            None => PairPlan::Redeem(Link { code: value.to_owned(), urls: vec![url], relays: Vec::new(), name: None }),
        }
    } else {
        match prepare_pair(value, last) {
            Ok(p) => p,
            Err(error) => return (Event::SubmitFailed { attempt, error }, None),
        }
    };
    let (code, paired) = match plan {
        PairPlan::Reuse(code, paired) => (code, paired),
        PairPlan::Redeem(link) => {
            let redeemed = redeem(&link).await;
            match finish_redeem(redeemed, link) {
                Ok(p) => p,
                Err(error) => return (Event::SubmitFailed { attempt, error }, None),
            }
        }
    };
    if let Some(url) = preferred.filter(|u| *u != paired.url)
        && let health @ super::Health::Healthy { .. } =
            super::check_secret(&url, None, Some(&paired.password), Duration::from_secs(30)).await
    {
        return finish_pair(attempt, code, Pairing { url, password: paired.password }, health);
    }
    let health = super::check_secret(&paired.url, None, Some(&paired.password), Duration::from_secs(30)).await;
    finish_pair(attempt, code, paired, health)
}
