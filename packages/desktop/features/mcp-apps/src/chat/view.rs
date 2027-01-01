//! The `ui/message` consent card for MCP Apps. The card stands in
//! the composer's place like the permission dock, or in a dialog when that composer isn't shown.

use opencode_i18n::{plural, t};
use opencode_ui::focus::FocusExt as _;
use opencode_ui::palette::Pal;
use opencode_ui::scroller::scroller;
use opencode_ui::virtual_key::{with_u64_key};
use opencode_ui::widgets::{BODY, DialogKind, DialogSize, Fit, dialog_card, dialog_window, sized_modal};
use rune::{Cx, Direction, El, Key, KeyEvent, SurfaceFit, TextStyle, Transition, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;
use session_view::dock::{Variant, button};

use super::consent::PendingMessage;
use super::parse::{MessageImage, strip_bidi, truncate_chars};
use super::{CANCEL_KEY, ConsentState, PendingContext, approve, decline, handle_key, is_docked};
use crate::host::McpAppsHost;
use crate::state::ViewKey;

const TITLE: TextStyle = TextStyle::new(13.0, 560.0).lh(20.0).tracking(-0.04);
const SMALL: TextStyle = TextStyle::new(12.0, 440.0).lh(18.0).tracking(0.05);
const SMALL_MED: TextStyle = TextStyle::new(12.0, 530.0).lh(18.0).tracking(0.05);
const COUNTER: TextStyle = TextStyle::new(12.0, 440.0).lh(20.0).features("\"tnum\"");

const ACTION: TextStyle = TextStyle::new(13.0, 530.0).lh(20.0).tracking(-0.04);
const SERVER_MAX: f32 = 120.0;
const TEXT_MAX_H: f32 = 160.0;
const THUMB_H: f32 = 48.0;
const MAX_CONTEXT_ROWS: usize = 3;

/// The consent card that stands in the open session's composer while its request waits.
pub fn render_dock<H: McpAppsHost + 'static>(host: &H, p: &Pal, fade: Transition) -> Option<Vec<El>> {
    if !is_docked(host) {
        return None;
    }
    let (card, _, _) = consent_card::<H>(host, p, 12.0)?;
    Some(vec![
        card.key("mcp-app-msg-card")
            .role("region")
            .labelled_by("mcp-app-msg-title")
            .transition(fade)
            .on_key_preview(|s: &mut H, ev: &KeyEvent, tx: &mut Tx| {
                if ev.key == Key::Escape && ev.mods == rune::Mods::default() {
                    return tx.key_repeat() || handle_key(s, ev, tx);
                }
                false
            }),
    ])
}

/// The same card in a dialog, for a request whose session's composer isn't on screen.
pub fn render_dialog<H: McpAppsHost + 'static>(host: &H, p: &Pal, cx: &Cx<H>, zoom: f32) -> Vec<El> {
    if is_docked(host) {
        return Vec::new();
    }
    let Some((body, attempt, title)) = consent_card::<H>(host, p, 16.0) else { return Vec::new() };
    let card = dialog_card(p, DialogKind::Form)
        .key("mcp-app-msg-card")
        .role("dialog")
        .label(title)
        .clip_soft(0.0)
        .modal_tx(true, move |s: &mut H, tx: &mut Tx| decline(s, attempt, tx))
        .child(body.key("mcp-app-msg-body"));
    sized_modal("mcp-app-msg", p, DialogSize::Normal, Fit::Content, dialog_window(cx, zoom), card)
}

fn consent_card<H: McpAppsHost + 'static>(host: &H, p: &Pal, pad: f32) -> Option<(El, u64, String)> {
    let chat = host.try_mcp_app_chat_untracked()?;
    let ConsentState::Asking { current, queued } = &chat.consent else { return None };
    let attempt = current.attempt;
    let server = strip_bidi(&current.mcp_server, false);
    let title = t!("rune.mcpApp.message.title", server = server.as_str());
    let description = if host.is_active_session(&current.key.server, &current.key.session) {
        t!("rune.mcpApp.message.description").to_owned()
    } else {
        let label = host
            .session_title(&current.key.server, &current.key.session)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| current.key.session.clone());
        t!("rune.mcpApp.message.descriptionOther", session = truncate_chars(&strip_bidi(&label, false), 80).as_str())
    };
    let preview = (!current.text.is_empty()).then(|| {
        let content = text(strip_bidi(&current.text, true))
            .key("mcp-app-msg-text")
            .font(BODY)
            .color(p.text)
            .dir(Direction::Auto)
            .wrap_anywhere()
            .w_full();
        let viewport = col().w_full().max_h(TEXT_MAX_H).min_h(0.0).scroll_edge_fade(12.0);
        let padded = col().w_full().px(10.0).py(8.0).child(content);
        scroller("mcp-app-msg-scroll").always_visible().build::<H>(p, viewport, padded)
    });
    let contexts = chat.session_contexts(&current.key.server, &current.key.session);
    let well = well(p, current, preview, &contexts);

    // Cancel is focused by default so a stray Enter cannot send an app-supplied prompt.
    let cancel = button(p, CANCEL_KEY, t!("common.cancel"), Variant::Neutral, None, true)
        .autofocus()
        .on_press(move |s: &mut H, tx: &mut Tx| decline(s, attempt, tx));
    let allow = quiet_button(p, "mcp-app-msg-allow-session", t!("rune.mcpApp.message.allowSession"))
        .help(t!("rune.mcpApp.message.allowSessionHint", server = server.as_str()))
        .help_above()
        .on_press(move |s: &mut H, tx: &mut Tx| approve(s, attempt, true, tx));
    let send = button(p, "mcp-app-msg-send", t!("rune.mcpApp.message.send"), Variant::Submit, None, true)
        .on_press(move |s: &mut H, tx: &mut Tx| approve(s, attempt, false, tx));

    let card = col()
        .w_full()
        .padding(pad)
        .gap(10.0)
        .child(header(p, &title, description, queued.len() + 1))
        .child(well)
        .child(footer(allow, cancel, send));
    Some((card, attempt, title))
}

fn header(p: &Pal, title: &str, description: String, total: usize) -> El {
    let words = row()
        .grow(1.0)
        .min_w(0.0)
        .flex_wrap()
        .gaps(0.0, 8.0)
        .child(text(title).key("mcp-app-msg-title").font(TITLE).color(p.text).wrap_anywhere().shrink().min_w(0.0))
        .child(text(description).key("mcp-app-msg-desc").font(BODY).color(p.muted).wrap_anywhere().shrink().min_w(0.0));
    row()
        .key("mcp-app-msg-header")
        .w_full()
        .px(2.0)
        .gap(8.0)
        .items_start()
        .child(el().size(16.0, 20.0).center().shrink_by(0.0).child(icon(&ic::CUBE, 16.0).color(p.icon_muted)))
        .child(words)
        .children((total > 1).then(|| {
            text(t!("rune.permission.queue", current = 1, total = total))
                .key("mcp-app-msg-count")
                .font(COUNTER)
                .color(p.muted)
        }))
}

/// Everything the message carries, in one recessed box: its words, images, and context.
fn well(p: &Pal, msg: &PendingMessage, preview: Option<El>, contexts: &[(&ViewKey, &PendingContext)]) -> El {
    let has_text = preview.is_some();
    let images = (!msg.images.is_empty()).then(|| {
        row()
            .key("mcp-app-msg-images")
            .w_full()
            .px(10.0)
            .pt(if has_text { 0.0 } else { 8.0 })
            .pb(8.0)
            .gaps(8.0, 16.0)
            .flex_wrap()
            .children(msg.images.iter().enumerate().map(|(i, img)| {
                with_u64_key("mcp-app-msg-image-", i as u64, |k| image(p, msg, i, img).key(k))
            }))
    });
    let context = (!contexts.is_empty()).then(|| {
        let list = col()
            .key("mcp-app-msg-context")
            .w_full()
            .px(10.0)
            .py(6.0)
            .gap(2.0)
            .children(contexts.iter().take(MAX_CONTEXT_ROWS).enumerate().map(|(i, (_, ctx))| {
                let more = if i + 1 == MAX_CONTEXT_ROWS { contexts.len() - MAX_CONTEXT_ROWS } else { 0 };
                with_u64_key("context-", i as u64, |k| context_row(p, msg, ctx, more).key(k))
            }));
        col().w_full().child(rune::hairline(p.border).w_full()).child(list)
    });
    col()
        .key("mcp-app-msg-box")
        .w_full()
        .radius(6.0)
        .fill(if opencode_ui::glass::is_active() { p.code_bg } else { p.bg_base })
        .box_shadow(Pal::ring_in(p.border))
        .children(preview)
        .children(images)
        .children(context)
}

fn context_row(p: &Pal, msg: &PendingMessage, ctx: &PendingContext, more: usize) -> El {
    let label = if ctx.mcp_server == msg.mcp_server {
        t!("rune.mcpApp.message.context").to_owned()
    } else {
        strip_bidi(&ctx.mcp_server, false)
    };
    row()
        .w_full()
        .gap(8.0)
        .center_y()
        .help(ctx.tip.clone())
        .help_above()
        .child(text(label).font(SMALL_MED).color(p.muted).max_w(SERVER_MAX).truncate().shrink_by(0.0))
        .child(text(ctx.summary.as_str()).font(SMALL).color(p.muted).dir(Direction::Auto).truncate().shrink().min_w(0.0))
        .children((more > 0).then(|| {
            text(plural!("rune.mcpApp.message.includesContext", more)).font(SMALL).color(p.faint).shrink_by(0.0)
        }))
}

fn image(p: &Pal, msg: &PendingMessage, i: usize, img: &MessageImage) -> El {
    let name = format!("image-{}.{}", i + 1, img.ext);
    let kb = format!("{} KB", img.bytes.len().div_ceil(1024));
    let thumb = msg.thumbs.get(i).and_then(Option::as_ref).filter(|t| t.image.error().is_none());
    let (face, meta) = match thumb {
        Some(t) => {
            let [w, h] = t.size;
            let width = (THUMB_H * w as f32 / h.max(1) as f32).clamp(32.0, 120.0).round();
            let face = el()
                .key("thumb")
                .role("img")
                .label(name.clone())
                .size(width, THUMB_H)
                .radius(4.0)
                .fill(p.layer2)
                .pixels_fit(t.image.pixels(), SurfaceFit::Fill)
                .child(el().absolute(0.0, 0.0).size(width, THUMB_H).radius(4.0).box_shadow(Pal::ring_in(p.border)).inert().a11y_hidden());
            (face, format!("{w}×{h} · {kb}"))
        }
        None => {
            let face = el()
                .key("thumb")
                .size(36.0, 36.0)
                .center()
                .radius(4.0)
                .fill(p.layer2)
                .child(icon(&ic::OUTLINE_PHOTO, 14.0).color(p.icon_muted));
            (face, kb)
        }
    };
    row().gap(10.0).center_y().child(face).child(
        col()
            .child(text(name).font(SMALL_MED).color(p.text).dir(Direction::Ltr))
            .child(text(meta).font(SMALL).color(p.muted).dir(Direction::Ltr)),
    )
}

/// The lasting choice sits apart on the leading side; the one-time answers keep the permission
/// dock's order on the trailing side.
fn footer(allow: El, cancel: El, send: El) -> El {
    // `grow` zeroes the basis; restore the buttons' own width so they wrap instead of overflowing.
    let width = |label: &str| rune::text::measure(label, &[], ACTION, None).0.ceil() + 24.0;
    let basis = width(t!("common.cancel")) + 8.0 + width(t!("rune.mcpApp.message.send"));
    row()
        .key("mcp-app-msg-footer")
        .w_full()
        .flex_wrap()
        .justify_between()
        .gap(8.0)
        .center_y()
        .child(allow.ml(-6.0))
        .child(row().key("mcp-app-msg-actions").grow(1.0).flex_basis(basis).justify_end().gap(8.0).child(cancel).child(send))
}

/// A dock-sized ghost button whose label rests muted.
fn quiet_button(p: &Pal, key: &'static str, label: &'static str) -> El {
    row()
        .key(key)
        .role("button")
        .label_static(label)
        .h(28.0)
        .px(8.0)
        .center_y()
        .radius(6.0)
        .hover_group_focus()
        .focus_default(p)
        .hover(p.hover)
        .press(p.pressed)
        .child(text(label).font(ACTION).color(p.muted).group_color(p.text))
}
