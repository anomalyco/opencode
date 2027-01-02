//! Pair a device with the active server.

use std::net::Ipv4Addr;

use opencode_api::generated::{PairingCode, ServerInfo};
use opencode_tui_ui::dialog::{DialogCx, layout};
use opencode_tui_ui::keymap::Slash;

use crate::prelude::*;

pub fn install(tui: &Rc<Tui>) {
    let command = TuiCommand::new("server.pair", bind!(tui, |tui, _, _| show(&tui)))
        .bind(Bind::Off)
        .title("Pair device")
        .group("System")
        .palette()
        .slash(Slash::new("link").aliases(["pair", "web"]));
    tui.keymap.install("pair", [KeymapLayer::global(vec![command]), KeymapLayer::default().bindings(["server.pair"])]);
}

pub fn show(tui: &Tui) {
    // Read once: a build in a new theme draws the same code again.
    let loaded: Loaded = Rc::default();
    let shown: Shown = Rc::default();
    let (result, target) = (loaded.clone(), shown.clone());
    tui.dialogs.replace(
        move |cx| {
            cx.dialogs.set_centered(true);
            let body = View::new(&cx.app);
            fill(cx, &body, result.borrow().as_ref());
            *target.borrow_mut() = Some((Rc::downgrade(cx), body.clone()));
            layout(cx, &header(cx, HeaderProps::new("Pair")), &body, None)
        },
        None,
        DialogOptions::new(DialogSize::Large),
    );
    load(tui, loaded, shown);
}

/// The pairing once read, or why it could not be.
type Loaded = Rc<RefCell<Option<Result<Pairing, String>>>>;
type Shown = Rc<RefCell<Option<(Weak<DialogCx>, View)>>>;

pub struct Pairing {
    pub code: String,
    pub links: Vec<String>,
    pub qr_payload: Option<String>,
    pub localhost: Option<String>,
    pub minutes: i64,
    pub loopback: bool,
    pub devices: bool,
}

const DEFAULT_RELAY_URL: &str = "wss://p2p.anoma.ly/ws";

fn custom_relays(relays: &[String]) -> Option<Vec<&str>> {
    let cleaned: Vec<&str> = relays.iter().map(|r| r.trim()).filter(|r| !r.is_empty()).collect();
    if cleaned.is_empty() || (cleaned.len() == 1 && cleaned[0].trim_end_matches('/') == DEFAULT_RELAY_URL) {
        return None;
    }
    Some(cleaned)
}

fn is_loopback(hostname: &str) -> bool {
    let normalized = hostname.strip_suffix('.').unwrap_or(hostname);
    matches!(normalized, "localhost" | "::1" | "[::1]")
        || normalized.ends_with(".localhost")
        || normalized.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
}

pub fn pairing(server: &ServerInfo, pairing: &PairingCode) -> Pairing {
    let devices_info = server.experimental.as_ref().and_then(|exp| exp.devices.as_ref());
    let devices = devices_info.and_then(|d| d.p2p_pairing) == Some(true);
    let relays = if devices { devices_info.and_then(|d| d.relays.as_deref()).and_then(custom_relays) } else { None };
    let link = |base: &url::Url| {
        opencode_api::js::join_url(base, &format!("/auth/connect/{}", pairing.code))
            .map(String::from)
            .unwrap_or_default()
    };
    let urls: Vec<url::Url> = server.urls.iter().filter_map(|url| opencode_api::js::parse_url(url).ok()).collect();
    let localhost = server
        .urls
        .first()
        .and_then(|url| opencode_api::js::parse_url(url).ok())
        .and_then(|mut local| opencode_api::js::set_host(&mut local, Some("localhost")).ok().map(|()| local))
        .map(|local| link(&local));
    let links: Vec<String> = urls.iter().map(link).collect();
    let qr_payload = if devices {
        let remote: Vec<&String> = server
            .urls
            .iter()
            .filter(|url| !opencode_api::js::parse_url(url).is_ok_and(|url| is_loopback(url.host_str().unwrap_or(""))))
            .collect();
        let qr_urls: Vec<&String> = if remote.is_empty() { server.urls.iter().collect() } else { remote };
        let mut map = serde_json::Map::new();
        map.insert("code".into(), serde_json::json!(pairing.code));
        if !qr_urls.is_empty() {
            map.insert("urls".into(), serde_json::json!(qr_urls));
        }
        if let Some(relays) = relays {
            map.insert("relays".into(), serde_json::json!(relays));
        }
        Some(serde_json::Value::Object(map).to_string())
    } else {
        urls.iter().find(|url| !is_loopback(url.host_str().unwrap_or(""))).map(link)
    };
    Pairing {
        code: pairing.code.clone(),
        links,
        qr_payload,
        localhost,
        minutes: (pairing.expires_in as f64 / 60.0).round() as i64,
        loopback: urls.iter().any(|url| matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))),
        devices,
    }
}

fn load(tui: &Tui, loaded: Loaded, shown: Shown) {
    let client = tui.data.client().clone();
    tui.app.spawn(
        async move {
            let (server, code) = futures_util::future::join(client.server_info(), client.server_pair()).await;
            Ok::<_, opencode_api::error::Error>(pairing(&server?, &code?))
        },
        move |_, result| {
            *loaded.borrow_mut() = Some(result.map_err(|error| error.tui_message()));
            let Some((cx, body)) = shown.borrow().clone() else { return };
            let Some(cx) = cx.upgrade() else { return };
            fill(&cx, &body, loaded.borrow().as_ref());
            cx.app.request_redraw();
        },
    );
}

fn fill(cx: &DialogCx, body: &View, loaded: Option<&Result<Pairing, String>>) {
    let theme = &cx.theme;
    body.clear();
    match loaded {
        None => {
            body.add(&Text::new(&cx.app, "Loading server information…").fg(theme.text.muted));
        }
        Some(Ok(value)) => {
            body.add(&content(cx, value));
        }
        Some(Err(error)) => {
            body.add(
                &Text::new(&cx.app, "Could not load server information").fg(theme.text.feedback.error.base).bold(),
            );
            body.add(&Text::new(&cx.app, error.clone()).fg(theme.text.muted));
            body.add(&Text::new(&cx.app, "Close and reopen Pair to try again.").fg(theme.text.muted));
        }
    }
}

fn content(cx: &DialogCx, value: &Pairing) -> View {
    let app = &cx.app;
    let theme = &cx.theme;
    let (width, height) = app.size();
    let horizontal = width >= 96;
    let link = |url: &str| {
        let text = Text::new(app, vec![url.to_owned().fg(theme.text.base).link(url)]);
        crate::features::links::open_on_click(app, &text, url.to_owned());
        text
    };

    let side = View::new(app).shrink(0.0).gap(1);
    if horizontal {
        side.width(29);
    } else {
        side.width(Length::Percent(100.0));
    }
    side.add(
        &Text::new(app, format!("Open a link to connect. Links work once and expire in {} minutes.", value.minutes))
            .fg(theme.text.muted)
            .wrap(WrapMode::Word),
    );
    if !value.devices
        && let Some(url) = &value.localhost
    {
        side.add(&View::new(app).child(&Text::new(app, "This device").fg(theme.text.muted)).child(&link(url)));
    }
    let links = View::new(app).child(&Text::new(app, "Links").fg(theme.text.muted));
    for url in &value.links {
        links.add(&link(url));
    }
    side.add(&links);
    if !value.devices && value.loopback {
        side.add(
            &Text::new(app, "Run `opencode service set hostname 0.0.0.0` to access the service remotely.")
                .fg(theme.text.muted)
                .wrap(WrapMode::Word),
        );
    }

    let code = View::new(app).shrink(0.0).gap(1);
    if horizontal {
        code.grow(1.0).align_items(Align::End);
    } else {
        code.width(Length::Percent(100.0)).align_items(Align::Center);
    }
    if let Some(payload) = &value.qr_payload {
        code.add(&Text::new(app, opencode_tui_ui::qr::render_unicode_compact(payload, 1)).fg(theme.text.base));
    }
    if value.devices {
        code.add(&Text::new(app, value.code.clone()).fg(theme.text.base).bold());
    }

    let row = View::new(app).gap(2).child(&side).child(&code);
    if horizontal {
        row.row().align_items(Align::Start);
    } else {
        row.align_items(Align::Center);
    }
    if height >= 36 {
        return row;
    }
    let scroll =
        cx.scroll_box().scrollbars(false).height((8.max(i32::from(height) - i32::from(height) / 4 - 6)) as u32);
    scroll.add(&row);
    cx.keep_scroll(&scroll);
    View::new(app).child(&scroll)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_pairing_uses_reachable_urls_or_loopback_fallback() {
        let code = serde_json::from_value(serde_json::json!({
            "experimental": { "id": "pair_1" },
            "code": "ABEiM0RVZneImaq7zN3u_w",
            "expires_in": 300,
        }))
        .unwrap();

        let loopback_only = serde_json::from_value(serde_json::json!({
            "version": "1",
            "pid": 1,
            "urls": ["http://127.0.0.1:4096"],
            "paths": { "tmp": "/tmp" },
            "experimental": { "devices": { "p2pPairing": true } },
        }))
        .unwrap();
        let loopback = pairing(&loopback_only, &code);
        assert!(loopback.devices);
        assert_eq!(loopback.code, "ABEiM0RVZneImaq7zN3u_w");
        assert_eq!(
            loopback.qr_payload.as_deref(),
            Some(r#"{"code":"ABEiM0RVZneImaq7zN3u_w","urls":["http://127.0.0.1:4096"]}"#)
        );

        let mixed = serde_json::from_value(serde_json::json!({
            "version": "1",
            "pid": 1,
            "urls": ["http://127.0.0.1:4096", "http://192.168.1.20:4096"],
            "paths": { "tmp": "/tmp" },
            "experimental": { "devices": { "p2pPairing": true } },
        }))
        .unwrap();
        let lan = pairing(&mixed, &code);
        assert!(lan.devices);
        assert_eq!(
            lan.qr_payload.as_deref(),
            Some(r#"{"code":"ABEiM0RVZneImaq7zN3u_w","urls":["http://192.168.1.20:4096"]}"#)
        );

        let no_p2p = serde_json::from_value(serde_json::json!({
            "version": "1",
            "pid": 1,
            "urls": ["http://127.0.0.1:4096"],
            "paths": { "tmp": "/tmp" },
            "experimental": { "devices": { "p2pPairing": false } },
        }))
        .unwrap();
        let legacy = pairing(&no_p2p, &code);
        assert!(!legacy.devices);
        assert_eq!(legacy.qr_payload, None);

        let no_p2p_mixed = serde_json::from_value(serde_json::json!({
            "version": "1",
            "pid": 1,
            "urls": ["http://127.0.0.1:4096", "http://192.168.1.20:4096"],
            "paths": { "tmp": "/tmp" },
            "experimental": { "devices": { "p2pPairing": false, "relays": ["wss://relay.example.com/ws"] } },
        }))
        .unwrap();
        assert_eq!(
            pairing(&no_p2p_mixed, &code).qr_payload.as_deref(),
            Some("http://192.168.1.20:4096/auth/connect/ABEiM0RVZneImaq7zN3u_w")
        );

        let empty_p2p = serde_json::from_value(serde_json::json!({
            "version": "1",
            "pid": 1,
            "urls": [],
            "paths": { "tmp": "/tmp" },
            "experimental": { "devices": { "p2pPairing": true } },
        }))
        .unwrap();
        assert_eq!(pairing(&empty_p2p, &code).qr_payload.as_deref(), Some(r#"{"code":"ABEiM0RVZneImaq7zN3u_w"}"#));

        let default_relay = serde_json::from_value(serde_json::json!({
            "version": "1",
            "pid": 1,
            "urls": ["http://127.0.0.1:4096"],
            "paths": { "tmp": "/tmp" },
            "experimental": { "devices": { "p2pPairing": true, "relays": ["wss://p2p.anoma.ly/ws/"] } },
        }))
        .unwrap();
        assert_eq!(
            pairing(&default_relay, &code).qr_payload.as_deref(),
            Some(r#"{"code":"ABEiM0RVZneImaq7zN3u_w","urls":["http://127.0.0.1:4096"]}"#)
        );

        let custom_relay = serde_json::from_value(serde_json::json!({
            "version": "1",
            "pid": 1,
            "urls": ["http://127.0.0.1:4096"],
            "paths": { "tmp": "/tmp" },
            "experimental": { "devices": { "p2pPairing": true, "relays": ["wss://relay.example.com/ws"] } },
        }))
        .unwrap();
        assert_eq!(
            pairing(&custom_relay, &code).qr_payload,
            Some(
                serde_json::json!({
                    "code": "ABEiM0RVZneImaq7zN3u_w",
                    "urls": ["http://127.0.0.1:4096"],
                    "relays": ["wss://relay.example.com/ws"],
                })
                .to_string()
            )
        );
    }
}
