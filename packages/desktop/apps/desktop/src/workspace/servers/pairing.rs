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
    /// A four-word code without a direct HTTP server URL (peer discovery not yet connected).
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
    for url in &link.urls {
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
    for (i, url) in link.urls.iter().enumerate() {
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
        let first_ok = opencode_kit::async_task::block_on_fast(
            super::check_secret(first_url, None, Some(&token), Duration::from_secs(5))
        ) == super::Health::Healthy;
        if first_ok {
            return Redeemed::Paired(Pairing { url: first_url.clone(), password: token });
        }
    }
    Redeemed::Paired(Pairing { url: link.urls[i].clone(), password: token })
}

/// Maximum response body accepted from `/auth/connect/<code>` (matching `opencode_kit::pairing`).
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
        || (host.len() > 10 && host[host.len() - 10..].eq_ignore_ascii_case(".localhost"))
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

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn finish_pair(
    attempt: u64,
    code: String,
    paired: Pairing,
    health: super::Health,
) -> (super::machine::Event, Option<(String, Pairing)>) {
    use super::machine::{Error, Event, Http};
    let error = match health {
        super::Health::Healthy => {
            return (
                Event::SubmitSucceeded { attempt, http: Http { url: paired.url, username: None, password: Some(paired.password) } },
                None,
            );
        }
        super::Health::Unauthorized => Error::Unauthorized,
        super::Health::Unreachable => Error::ConnectionFailed,
    };
    (Event::SubmitFailed { attempt, error }, Some((code, paired)))
}

/// `controller.ts`'s `pair`: redeems the link (or reuses the token of the code it redeemed last),
/// then checks the server, the edited address first.
pub(super) async fn pair(
    attempt: u64,
    value: &str,
    preferred: Option<String>,
    last: Option<(String, Pairing)>,
) -> (super::machine::Event, Option<(String, Pairing)>) {
    use super::machine::Event;
    let plan = match prepare_pair(value, last) {
        Ok(p) => p,
        Err(error) => return (Event::SubmitFailed { attempt, error }, None),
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
        && super::check_secret(&url, None, Some(&paired.password), Duration::from_secs(30)).await == super::Health::Healthy
    {
        return finish_pair(attempt, code, Pairing { url, password: paired.password }, super::Health::Healthy);
    }
    let health = super::check_secret(&paired.url, None, Some(&paired.password), Duration::from_secs(30)).await;
    finish_pair(attempt, code, paired, health)
}
