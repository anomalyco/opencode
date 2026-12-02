//! Pair a device with the active server.

use std::cell::Cell;

use opencode_api::generated::{PairingCode, ServerInfo};
use opencode_ui::dialog::{DIALOG_INSET, DialogCx, layout};
use opencode_ui::keymap::Slash;
use opencode_ui::pairing_link::{pairing_qr_link, reachable_urls};
use opentui::keymap::Disposer;

use crate::prelude::*;

const LINKS_COL_WIDTH: u16 = 29;

pub fn install(tui: &Rc<Tui>) {
    let command = TuiCommand::new("server.pair", bind!(tui, |tui, _, _| show(&tui)))
        .bind(Bind::Off)
        .title("Pair device")
        .group("System")
        .palette()
        .slash(Slash::new("pair").aliases(["web"]));
    tui.keymap.install("pair", [KeymapLayer::global(vec![command]), KeymapLayer::default().bindings(["server.pair"])]);
}

pub fn show(tui: &Tui) {
    // Read once: a build in a new theme draws the same code again.
    let loaded: Loaded = Rc::default();
    let shown: Shown = Rc::default();
    let scroll: ScrollRef = Rc::default();
    let (result, target, current_scroll) = (loaded.clone(), shown.clone(), scroll.clone());
    tui.dialogs.replace(
        move |cx| {
            cx.dialogs.set_centered(true);
            let body = View::new(&cx.app);
            fill(cx, &body, result.borrow().as_ref(), &current_scroll);
            *target.borrow_mut() = Some((Rc::downgrade(cx), body.clone(), current_scroll.clone()));
            register_scroll_keys(cx, &current_scroll);

            let resizes = cx.app.clone();
            let weak_cx = Rc::downgrade(cx);
            let resize_body = body.clone();
            let resize_loaded = result.clone();
            let resize_scroll = current_scroll.clone();
            let size = Cell::new(cx.app.size());
            let resize = cx.app.on_resize(move |_, width, height| {
                if size.replace((width, height)) == (width, height) {
                    return;
                }
                if let Some(cx) = weak_cx.upgrade() {
                    fill(&cx, &resize_body, resize_loaded.borrow().as_ref(), &resize_scroll);
                }
            });
            cx.on_close(Disposer::new(move || {
                resizes.remove_handler(resize);
            }));

            layout(cx, &header(cx, HeaderProps::new("Pair")), &body, None)
        },
        None,
        DialogOptions::new(DialogSize::Large),
    );
    load(tui, loaded, shown);
}

/// The pairing once read, or why it could not be.
type Loaded = Rc<RefCell<Option<Result<Pairing, String>>>>;
type ScrollRef = Rc<RefCell<Option<ScrollBox>>>;
type Shown = Rc<RefCell<Option<(Weak<DialogCx>, View, ScrollRef)>>>;

pub struct Pairing {
    pub links: Vec<String>,
    pub localhost: Option<String>,
    pub minutes: i64,
    pub reachable: bool,
    pub qr: Option<String>,
}

pub fn pairing(server: &ServerInfo, pairing: &PairingCode) -> Pairing {
    let link = |base: &url::Url| {
        opencode_api::js::join_url(base, &format!("/auth/connect/{}", pairing.code))
            .map(String::from)
            .unwrap_or_default()
    };
    let parsed: Vec<url::Url> = server.urls.iter().filter_map(|url| opencode_api::js::parse_url(url).ok()).collect();
    let valid_urls: Vec<String> = parsed.iter().map(|url| url.as_str().to_owned()).collect();
    let localhost = server
        .urls
        .first()
        .and_then(|url| opencode_api::js::parse_url(url).ok())
        .and_then(|mut local| opencode_api::js::set_host(&mut local, Some("localhost")).ok().map(|()| local))
        .map(|local| link(&local));
    let qr = pairing_qr_link(&pairing.code, &valid_urls, server.hostname.as_deref())
        .map(|url| opencode_ui::qr::render_unicode_compact(&url, 1));
    Pairing {
        links: parsed.iter().map(link).collect(),
        localhost,
        minutes: (pairing.expires_in as f64 / 60.0).round() as i64,
        reachable: !reachable_urls(&valid_urls).is_empty(),
        qr,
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
            *loaded.borrow_mut() = Some(result.map_err(|error| error.to_string()));
            let Some((cx, body, scroll)) = shown.borrow().clone() else { return };
            let Some(cx) = cx.upgrade() else { return };
            fill(&cx, &body, loaded.borrow().as_ref(), &scroll);
            cx.app.request_redraw();
        },
    );
}

fn register_scroll_keys(cx: &DialogCx, scroll: &ScrollRef) {
    let by = |rows: f64| {
        let scroll = scroll.clone();
        move |_: Option<&str>, _: Option<&KeyEvent>| {
            if let Some(scroll) = scroll.borrow().as_ref() {
                scroll.scroll_by(0.0, rows);
            }
        }
    };
    let page = |sign: f64| {
        let app = cx.app.clone();
        let scroll = scroll.clone();
        move |_: Option<&str>, _: Option<&KeyEvent>| {
            if let Some(scroll) = scroll.borrow().as_ref() {
                let rows = f64::from(8.max(i32::from(app.size().1) - 6));
                scroll.scroll_by(0.0, sign * rows);
            }
        }
    };
    let (top, bottom) = (scroll.clone(), scroll.clone());
    let mut commands = Vec::new();
    for bind in ["up", "k"] {
        commands.push(TuiCommand::inline(bind, by(-1.0)).title("Scroll up").group("Dialog"));
    }
    for bind in ["down", "j"] {
        commands.push(TuiCommand::inline(bind, by(1.0)).title("Scroll down").group("Dialog"));
    }
    commands.extend([
        TuiCommand::inline("pageup", page(-1.0)).title("Previous page").group("Dialog"),
        TuiCommand::inline("pagedown", page(1.0)).title("Next page").group("Dialog"),
        TuiCommand::inline("home", move |_, _| {
            if let Some(scroll) = top.borrow().as_ref() {
                scroll.scroll_to(0.0, 0.0);
            }
        })
        .title("Scroll to top")
        .group("Dialog"),
        TuiCommand::inline("end", move |_, _| {
            if let Some(scroll) = bottom.borrow().as_ref() {
                scroll.scroll_to(0.0, f64::MAX);
            }
        })
        .title("Scroll to bottom")
        .group("Dialog"),
    ]);
    cx.layer(KeymapLayer::new(commands));
}

fn fill(cx: &DialogCx, body: &View, loaded: Option<&Result<Pairing, String>>, scroll_ref: &ScrollRef) {
    let theme = &cx.theme;
    *scroll_ref.borrow_mut() = None;
    body.clear();
    match loaded {
        None => {
            body.add(&Text::new(&cx.app, "Loading server information…").fg(theme.text.muted));
        }
        Some(Ok(value)) => {
            body.add(&content(cx, value, scroll_ref));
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

fn content(cx: &DialogCx, value: &Pairing, scroll_ref: &ScrollRef) -> View {
    let app = &cx.app;
    let theme = &cx.theme;
    let (width, height) = app.size();
    // QR rows cannot wrap, and the code grows with every address it carries, so it sits beside the links only where it
    // fits there, and is replaced by a hint where it fits nowhere.
    let qr_width = value.qr.as_deref().and_then(|qr| qr.lines().next()).map_or(0, |row| row.chars().count());
    let body_width =
        DialogSize::Large.width().min(u32::from(width).saturating_sub(2)).saturating_sub(DIALOG_INSET * 2) as usize;
    let horizontal = qr_width > 0 && width >= 96 && usize::from(LINKS_COL_WIDTH) + 2 + qr_width <= body_width;
    let link = |url: &str| {
        let text = Text::new(app, vec![url.to_owned().fg(theme.text.base).link(url)]);
        crate::features::links::open_on_click(app, &text, url.to_owned());
        text
    };

    let side = View::new(app).shrink(0.0).gap(1);
    if horizontal {
        side.width(u32::from(LINKS_COL_WIDTH));
    } else {
        side.width(Length::Percent(100.0));
    }
    side.add(
        &Text::new(app, format!("Open a link to connect. Links work once and expire in {} minutes.", value.minutes))
            .fg(theme.text.muted)
            .wrap(WrapMode::Word),
    );
    if let Some(url) = &value.localhost {
        side.add(&View::new(app).child(&Text::new(app, "This device").fg(theme.text.muted)).child(&link(url)));
    }
    let links = View::new(app).child(&Text::new(app, "Links").fg(theme.text.muted));
    for url in &value.links {
        links.add(&link(url));
    }
    side.add(&links);
    if !value.reachable {
        side.add(
            &Text::new(
                app,
                "Run `opencode pair --remote` or enable Remote access in Desktop Settings to pair from anywhere, or `opencode service set hostname 0.0.0.0` to pair on this network.",
            )
            .fg(theme.text.muted)
            .wrap(WrapMode::Word),
        );
    }
    if value.reachable && value.qr.is_none() {
        side.add(
            &Text::new(app, "The addresses are too long for a QR code; open a link instead.")
                .fg(theme.text.muted)
                .wrap(WrapMode::Word),
        );
    }

    let row = View::new(app).gap(2).child(&side);
    if horizontal {
        row.row().align_items(Align::Start);
    } else {
        row.align_items(Align::Center);
    }
    if let Some(qr) = &value.qr {
        let code = View::new(app).shrink(0.0);
        if horizontal {
            code.grow(1.0).align_items(Align::End);
        } else {
            code.width(Length::Percent(100.0)).align_items(Align::Center);
        }
        if qr_width <= body_width {
            code.add(&Text::new(app, qr.clone()).fg(theme.text.base));
        } else {
            code.add(
                &Text::new(app, "Widen the terminal to show the QR code.").fg(theme.text.muted).wrap(WrapMode::Word),
            );
        }
        row.add(&code);
    }
    let scroll = cx.scroll_box().scrollbars(false).max_height(8.max(i32::from(height) - 6) as u32);
    scroll.content_view().min_height(0);
    scroll.add(&row);
    cx.keep_scroll(&scroll);
    *scroll_ref.borrow_mut() = Some(scroll.clone());
    View::new(app).child(&scroll)
}
