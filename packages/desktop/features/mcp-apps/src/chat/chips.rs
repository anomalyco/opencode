//! Removable MCP App context chips above the composer's prompt.

use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use opencode_ui::focus::FocusExt as _;
use opencode_ui::palette::Pal;
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{Direction, El, TextStyle, Transition, Tx, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::parse::strip_bidi;
use super::{McpAppChat, PendingContext, remove_context};
use crate::host::McpAppsHost;
use crate::state::ViewKey;

const SMALL: TextStyle = TextStyle::new(12.0, 440.0).lh(18.0).tracking(0.05);
const CHIP_H: f32 = 26.0;
/// Longest a chip's summary runs before it fades; narrower composers shrink it further.
const SUMMARY_MAX_W: f32 = 440.0;
const SERVER_MAX_W: f32 = 120.0;

/// The chips for `(server, session)` in a row that wraps and shrinks with the composer.
pub fn composer_chips<H: McpAppsHost + 'static>(
    chat: &McpAppChat,
    p: &Pal,
    server: &ServerKey,
    session: &str,
) -> Option<El> {
    if !chat.has_any_context() {
        return None;
    }
    let list = chat.session_contexts(server, session);
    if list.is_empty() {
        return None;
    }
    let chips = list.into_iter().map(|(key, ctx)| {
        let name = strip_bidi(&ctx.mcp_server, false);
        let gone = key.clone();
        let remove = remove_button(p, &name).on_press(move |s: &mut H, tx: &mut Tx| {
            tx.follow_edge();
            remove_context(s, &gone);
        });
        chip(p, key, ctx, name, remove)
    });
    Some(
        row()
            .key("mcp-app-chips")
            .w_full()
            .px(10.0)
            .pt(10.0)
            // The slot feathers its last 4 pt.
            .pb(4.0)
            .gap(6.0)
            .flex_wrap()
            .child_exit(Transition::none())
            .children(chips),
    )
}

fn chip(p: &Pal, key: &ViewKey, ctx: &PendingContext, server: String, remove: El) -> El {
    let fill = if p.dark || opencode_ui::glass::is_active() { p.hover } else { p.layer1 };
    with_prefixed_key("mcp-app-ctx-", &key.tab_id, |k| row().key(k))
        .role("group")
        .label(format!("{}, {}", t!("rune.mcpApp.context.label", server = server.as_str()), ctx.summary))
        .help(ctx.tip.clone())
        .help_above()
        .h(CHIP_H)
        .pl(8.0)
        .pr(3.0)
        .gap(6.0)
        .center_y()
        .max_w_full()
        .shrink()
        .min_w(0.0)
        .radius(6.0)
        .fill(fill)
        .box_shadow(Pal::ring_in(p.border))
        .child(icon(&ic::CUBE, 13.0).color(p.icon_muted).shrink_by(0.0))
        .child(text(server).font(SMALL).color(p.muted).max_w(SERVER_MAX_W).truncate().shrink_by(0.0))
        .child(
            text(ctx.summary.as_str())
                .font(SMALL)
                .color(p.text)
                .dir(Direction::Auto)
                .max_w(SUMMARY_MAX_W)
                .truncate_fade()
                .shrink()
                .min_w(0.0),
        )
        .child(remove.ml(-3.0))
}

fn remove_button(p: &Pal, server: &str) -> El {
    el().key("remove")
        .role("button")
        .label(t!("rune.mcpApp.context.remove", server = server))
        .size(20.0, 20.0)
        .shrink_by(0.0)
        .center()
        .radius(4.0)
        .hover_group_focus()
        .focus_inset(p)
        .hover(p.hover)
        .press(p.pressed)
        .child(icon(&ic::XMARK_SMALL, 14.0).color(p.icon_muted).group_color(p.icon))
}
