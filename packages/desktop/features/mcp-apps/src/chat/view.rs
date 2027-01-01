//! Composer context chips and `ui/message` confirmation modal for MCP Apps.

use opencode_i18n::{plural, t};
use opencode_kit::servers::ServerKey;
use opencode_ui::dialog::TITLE;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::scroller::scroller;
use opencode_ui::virtual_key::with_stack_key_parts;
use opencode_ui::widgets::{BODY, DialogKind, DialogSize, Fit, button, dialog_card, dialog_window, sized_modal};
use rune::{Cx, Direction, El, TextStyle, Tx, col, el, icon, row, spacer, text};
use rune_kit::ButtonVariant;
use rune_theme_opencode::icons as ic;

use super::parse::{strip_bidi, truncate_chars};
use super::{CANCEL_KEY, ConsentState, McpAppChat, approve, decline, remove_context};
use crate::host::McpAppsHost;

const TOOLTIP_MAX_CHARS: usize = 1000;
const META_STYLE: TextStyle = TextStyle::new(11.0, 440.0).lh(16.0);

/// Renders removable composer context chips for `(server, session)`.
pub fn composer_chips<H: McpAppsHost + 'static>(
    chat: &McpAppChat,
    p: &Pal,
    server: &ServerKey,
    session: &str,
) -> Vec<El> {
    if !chat.has_any_context() {
        return Vec::new();
    }
    chat.session_contexts(server, session)
        .into_iter()
        .map(|(key, ctx)| {
            let server_label = strip_bidi(&ctx.mcp_server, false);
            let label = t!("rune.mcpApp.context.label", server = server_label.as_str());
            let tip = truncate_chars(&strip_bidi(&ctx.body, true), TOOLTIP_MAX_CHARS);
            let card = session_view::composer::attachments::context_card(
                p,
                &ctx.summary,
                icon(&ic::GLOBE, 12.0).color(p.muted),
                label,
            )
            .help(tip)
            .help_above();
            let gone = key.clone();
            let remove = session_view::composer::attachments::remove_button(
                p,
                &ctx.summary,
                160.0,
                move |s: &mut H| remove_context(s, &gone),
            );
            with_stack_key_parts(&["mcp-app-ctx-", &key.tab_id], |k| el().key(k))
                .hover_group()
                .child(card)
                .child(remove)
        })
        .collect()
}

/// Renders the `ui/message` confirmation modal when a request is awaiting consent.
pub fn render_dialog<H: McpAppsHost + 'static>(host: &H, p: &Pal, cx: &Cx<H>, zoom: f32) -> Vec<El> {
    let Some(chat) = host.try_mcp_app_chat_untracked() else { return Vec::new() };
    let ConsentState::Asking { current, .. } = &chat.consent else { return Vec::new() };
    let attempt = current.attempt;
    let server_name = strip_bidi(&current.mcp_server, false);
    let title = t!("rune.mcpApp.message.title", server = server_name.as_str());
    let description = if host.is_active_session(&current.key.server, &current.key.session) {
        t!("rune.mcpApp.message.description").to_owned()
    } else {
        let label = host
            .session_title(&current.key.server, &current.key.session)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| current.key.session.clone());
        t!("rune.mcpApp.message.descriptionOther", session = label.as_str())
    };
    let preview = (!current.text.is_empty()).then(|| strip_bidi(&current.text, true));
    let image_note = (!current.images.is_empty()).then(|| {
        let total_kb = current.images.iter().map(|i| i.bytes.len()).sum::<usize>().div_ceil(1024);
        format!("{} ({total_kb} KB)", plural!("rune.mcpApp.message.images", current.images.len()))
    });
    let ctx_list = chat.session_contexts(&current.key.server, &current.key.session);
    let ctx_note = (!ctx_list.is_empty()).then(|| {
        let count_label = plural!("rune.mcpApp.message.includesContext", ctx_list.len());
        if ctx_list.len() == 1 { format!("{count_label}: {}", ctx_list[0].1.summary) } else { count_label }
    });

    let k = &kit(p);
    // Cancel is focused by default so a stray Enter cannot send an app-supplied prompt.
    let cancel = button(t!("common.cancel"), ButtonVariant::Neutral)
        .on_press(move |s: &mut H, tx: &mut Tx| decline(s, attempt, tx))
        .build(k)
        .key(CANCEL_KEY)
        .autofocus();
    let allow = button(t!("rune.mcpApp.message.allowSession"), ButtonVariant::Neutral)
        .on_press(move |s: &mut H, tx: &mut Tx| approve(s, attempt, true, tx))
        .build(k)
        .key("mcp-app-msg-allow-session");
    let send = button(t!("rune.mcpApp.message.send"), ButtonVariant::Contrast)
        .on_press(move |s: &mut H, tx: &mut Tx| approve(s, attempt, false, tx))
        .build(k)
        .key("mcp-app-msg-send");

    let body_box = preview.map(|body| {
        let content = text(body)
            .key("mcp-app-msg-text")
            .font(BODY)
            .color(p.text)
            .dir(Direction::Auto)
            .wrap_anywhere()
            .w_full();
        let viewport = col().w_full().max_h(180.0).min_h(0.0);
        el()
            .key("mcp-app-msg-box")
            .w_full()
            .radius(6.0)
            .px(10.0)
            .py(8.0)
            .fill(p.text.alpha(0.06))
            .child(scroller("mcp-app-msg-scroll").build::<H>(p, viewport, content))
    });

    let card = dialog_card(p, DialogKind::Form)
        .key("mcp-app-msg-card")
        .role("dialog")
        .label(title.clone())
        .clip_soft(0.0)
        .modal_tx(true, move |s: &mut H, tx: &mut Tx| decline(s, attempt, tx))
        .child(
            col()
                .key("mcp-app-msg-body")
                .w_full()
                .padding(16.0)
                .gap(8.0)
                .child(text(title).font(TITLE).color(p.text).wrap().w_full())
                .child(text(description).font(BODY).color(p.muted).wrap().w_full())
                .children(body_box)
                .children(image_note.map(|n| text(n).font(META_STYLE).color(p.muted).wrap().w_full()))
                .children(ctx_note.map(|n| text(n).font(META_STYLE).color(p.muted).wrap().w_full())),
        )
        .child(
            row()
                .key("mcp-app-msg-footer")
                .w_full()
                .padding(16.0)
                .gap(8.0)
                .child(spacer())
                .child(cancel)
                .child(allow)
                .child(send),
        );
    sized_modal("mcp-app-msg", p, DialogSize::Normal, Fit::Content, dialog_window(cx, zoom), card)
}
