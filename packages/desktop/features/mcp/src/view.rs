//! The MCPs dialog (`providers/connect/mcp-dialog.tsx`): the compact command palette's frame,
//! sized via [`DialogSize::Large`] with its search field leading, each server's status dot, name
//! and switch (or Sign in), and a failed server's error view with Copy details, Disable and Try
//! again.

use std::borrow::Cow;

use opencode_kit::integration::{McpServer, McpStatus, MethodKind};
use opencode_kit::servers::ServerKey;
use opencode_ui::dialog::{self as dlg, DialogSize};
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::popup::{self, Item, Menu, PopupHost};
use opencode_ui::scroller::{Bar, scroller};
use opencode_ui::style::UI;
use rune::{Align, Color, Cx, El, Key, KeyEvent, TextStyle, Transition, Tx, col, icon, row, spacer, text};
use rune_kit::{ButtonVariant, Switch};
use rune_theme_opencode::icons as ic;

use crate::ui::{self, BODY, LABEL, TITLE, button, status_dot};
use crate::{Detail, Dialog, McpHost};

const ERROR: TextStyle = TextStyle::new(12.0, 440.0).mono().lh(18.0);
/// `.mcp-status-action`: a small ghost-muted button at 11 on 16.
const ACTION: TextStyle = TextStyle::new(11.0, 440.0).lh(16.0).tracking(0.05);

/// The dialog's servers as listed: by name, a search narrowing them by name or status.
pub fn rows(host: &dyn McpHost) -> Vec<McpServer> {
    let mcp = host.mcp();
    let Some(open) = &mcp.open else { return Vec::new() };
    let query = lower(open.search.text.trim());
    let mut list: Vec<McpServer> = mcp.servers_on(&open.server, &open.dir).unwrap_or_default().to_vec();
    list.sort_by(|a, b| rune::text::compare_names(&a.name, &b.name));
    list.retain(|m| query.is_empty() || subsequence(&query, &lower(&m.name)) || subsequence(&query, m.status.name()));
    list
}

/// `s.to_lowercase()`, borrowed when `s` is already lowercase ASCII (most server names) and
/// ASCII-folded without the Unicode tables when it is ASCII.
fn lower(s: &str) -> Cow<'_, str> {
    if !s.is_ascii() {
        Cow::Owned(s.to_lowercase())
    } else if s.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(s.to_ascii_lowercase())
    } else {
        Cow::Borrowed(s)
    }
}

/// fuzzysort's loosest match: every character of the query, in order.
fn subsequence(query: &str, hay: &str) -> bool {
    let mut chars = hay.chars();
    query.chars().all(|q| chars.any(|h| h == q))
}

/// The list's arrows and ↵: a failed server's row opens its error, any other's flips it.
pub fn list_key(host: &mut dyn McpHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let names: Vec<String> = rows(host).into_iter().map(|m| m.name).collect();
    let Some(open) = host.mcp_mut().open.as_mut() else { return false };
    if !matches!(open.detail, Detail::Closed) || open.search.is_composing() {
        return false;
    }
    if let Some(step) = opencode_ui::popover::nav_step_tx(ev, false, tx) {
        if names.is_empty() {
            return false;
        }
        let at = open.active.as_ref().and_then(|a| names.iter().position(|n| n == a));
        open.active = Some(names[opencode_ui::popover::cycle(names.len(), at, step)].clone());
        tx.instant();
        return true;
    }
    match ev.key {
        Key::Enter => {
            let Some(name) = open.active.clone().or_else(|| names.first().cloned()) else { return false };
            select(host, &name, tx);
            true
        }
        _ => false,
    }
}

/// Activates server `name` in the open dialog: opens its error view when failed, else toggles it.
pub fn select(host: &mut dyn McpHost, name: &str, tx: &mut Tx) {
    tx.instant();
    let Some((server, dir)) = host.mcp().open.as_ref().map(|o| (o.server.clone(), o.dir.clone())) else { return };
    let status = host.mcp().servers_on(&server, &dir).and_then(|l| l.iter().find(|m| m.name == name)).map(|m| m.status.clone());
    match status {
        Some(McpStatus::Failed(_)) => crate::open_detail(host, name),
        st => crate::toggle_server_on(host, server, &dir, name, st != Some(McpStatus::Connected)),
    }
}

/// The MCPs dialog modal layer (`DialogSize::Large` fit).
pub fn layer<H: McpHost + PopupHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    if s.mcp().open.is_none() {
        return Vec::new();
    }
    let win = ui::dialog_window(s, cx);
    dialog(s, p, win, cx.hover_none())
}

/// Builds the MCPs dialog modal sized for `win`.
pub fn dialog<H: McpHost + PopupHost + 'static>(s: &H, p: &Pal, win: [f32; 2], hover_none: bool) -> Vec<El> {
    let Some(open) = &s.mcp().open else { return Vec::new() };
    let body = match &open.detail {
        Detail::Open { name, error, copied, .. } => detail(s, p, &open.server, &open.dir, name, error, copied.as_deref() == Some(error.as_str())),
        Detail::ConfirmSignOut { name } => sign_out_detail(s, p, &open.server, &open.dir, name),
        // `max-width: 639px`: each row stands at least 44 tall, 8 in above and below (`search-list.css:291-297`).
        _ => list(s, p, open, win[0] < 640.0 || hover_none),
    };
    let size = DialogSize::Large;
    let card = dlg::compact_list_surface(p, "mcp-dialog", opencode_i18n::t!("dialog.mcp.title"))
        .w(size.width(win[0]))
        .max_h(size.height(win[1]))
        .child(body)
        .modal_tx(true, |s: &mut H, tx| { crate::close_dialog(s, tx); tx.animated(); });
    ui::modal("mcp", p, card, Some(size.top(win[1])))
}

fn list<H: McpHost + PopupHost + 'static>(s: &H, p: &Pal, open: &Dialog, tall: bool) -> El {
    let placeholder = opencode_i18n::t!("dialog.mcp.search.placeholder");
    let search_input = dlg::compact_search_field_colored(&open.search, p, "mcp-search", placeholder, p.faint)
        .label_static(placeholder)
        .on_edit_opt(|s: &mut H| s.mcp_mut().search_mut())
        .on_input_change(|s: &mut H, tx: &mut Tx| crate::clear_active(s, tx))
        .on_input_key(|s: &mut H, ev, tx| crate::key(s, ev, tx));
    let servers = rows(s);
    let total = s.mcp().servers_on(&open.server, &open.dir).map_or(0, <[McpServer]>::len);
    let active = open.active.clone().or_else(|| servers.first().map(|m| m.name.clone()));
    let row_els: Vec<El> = servers
        .iter()
        .map(|m| server_row(s, p, &open.server, &open.dir, m, active.as_deref() == Some(m.name.as_str()), tall))
        .collect();
    let results = build_list_results(p, total, row_els);
    // `SearchList`'s `MenuScroll` (`mcp-dialog.tsx:231`, `search-list.tsx:319`).
    let scroll = scroller("mcp-scroll").bar(Bar::MenuScroll).build::<H>(p, col().w_full().shrink().min_h(0.0), results);
    build_list_frame(p, search_input, scroll)
}

fn server_row<H: McpHost + PopupHost + 'static>(s: &H, p: &Pal, server: &ServerKey, dir: &str, m: &McpServer, active: bool, tall: bool) -> El {
    let (name, hover) = (m.name.clone(), m.name.clone());
    server_row_shell(p, m, active, tall, trailing_on(s, p, server, dir, m))
        .on_hover_change(move |s: &mut H, inside, tx: &mut Tx| crate::set_active_on_hover(s, &hover, inside, tx))
        .on_press(move |s: &mut H, tx: &mut Tx| select(s, &name, tx))
}

/// The switch or Sign in a server row ends with, and View error before it when it failed; the
/// Settings page's rows end the same.
pub fn trailing<H: McpHost + PopupHost + 'static>(s: &H, p: &Pal, dir: &str, m: &McpServer) -> El {
    let server = s.active_server();
    trailing_on(s, p, &server, dir, m)
}

fn trailing_on<H: McpHost + PopupHost + 'static>(s: &H, p: &Pal, server: &ServerKey, dir: &str, m: &McpServer) -> El {
    let busy = s.mcp().is_busy_on(server, dir, &m.name);
    let view_error = matches!(m.status, McpStatus::Failed(_)).then(|| {
        let (srv, name, dir2) = (server.clone(), m.name.clone(), dir.to_owned());
        action_shell(p, "mcp-view-error", opencode_i18n::t!("dialog.mcp.error.view"), &opencode_i18n::t!("dialog.mcp.error.viewLabel", name = m.name), false)
            .on_press(move |s: &mut H, tx: &mut Tx| crate::open_error_from_row(s, &srv, &dir2, &name, tx))
    });
    let (oauth, has_credentials) = account_state(s, server, dir, m);
    let pending = busy || m.status == McpStatus::Pending;
    let mut controls = Vec::new();
    let reauthenticate = oauth && !matches!(m.status, McpStatus::NeedsAuth(_));
    if !pending && (reauthenticate || has_credentials) {
        controls.push(options_menu::<H>(s, p, server, dir, &m.name, reauthenticate, has_credentials));
    }
    if matches!(m.status, McpStatus::NeedsAuth(_)) && m.integration.is_some() {
        let (srv, dir, name) = (server.clone(), dir.to_owned(), m.name.clone());
        let label = if busy { opencode_i18n::t!("dialog.mcp.signingIn") } else { opencode_i18n::t!("dialog.mcp.signIn") };
        let mut sign_in_btn = action_shell(p, "mcp-sign-in", label, &opencode_i18n::t!("dialog.mcp.signIn.open", name = m.name), busy);
        if !busy {
            sign_in_btn = sign_in_btn.on_press(move |s: &mut H, tx: &mut Tx| crate::toggle_from_ui(s, &srv, &dir, &name, true, tx));
        }
        // `.mcp-status-action:last-child`: the label lines up with the switches above and below it.
        controls.push(sign_in_btn.mr(-5.0));
        return build_trailing(view_error, controls);
    }
    let on = m.status != McpStatus::Disabled;
    let (srv, dir, name) = (server.clone(), dir.to_owned(), m.name.clone());
    // The switch's label holds only the name in an `sr-only` span, so it lays out empty, yet it
    // is still a flex item 8 pt before the control (`switch.css` gap), and the switch stands 32
    // wide (`mcp-dialog.tsx`, `extensions.tsx`).
    let switch = Switch::new(on)
        .web()
        .label(m.name.clone())
        .hide_label()
        .disabled(pending)
        .on_toggle_tx(move |s: &mut H, tx: &mut Tx| crate::toggle_from_ui(s, &srv, &dir, &name, !on, tx))
        .build(&kit(p))
        .key("mcp-switch");
    controls.push(row().key("mcp-switch-root").pl(8.0).center_y().child(switch));
    build_trailing(view_error, controls)
}

/// Whether `m` signs in with OAuth, and whether it holds stored credentials.
fn account_state(s: &dyn McpHost, server: &ServerKey, dir: &str, m: &McpServer) -> (bool, bool) {
    let Some(integration) = m.integration.as_deref().and_then(|id| s.integration_on(server, dir, id)) else { return (false, false) };
    (integration.methods.iter().any(|method| method.kind == MethodKind::Oauth), integration.connections.iter().any(|c| c.credential))
}

/// The row's ⋯ menu: Sign in again and Sign out, kept off the row so the switch stays its one control.
fn options_menu<H: McpHost + PopupHost + 'static>(s: &H, p: &Pal, server: &ServerKey, dir: &str, name: &str, reauthenticate: bool, sign_out: bool) -> El {
    let anchor = format!("mcp-options-{name}");
    let open = s.popup().open_at(&anchor);
    let face = row()
        .key(anchor.clone())
        .role("button")
        .label(opencode_i18n::t!("dialog.mcp.options", name = name))
        .size(20.0, 20.0)
        .center()
        .radius(4.0)
        .focus_default(p)
        .fill(if open { p.pressed } else { Color::TRANSPARENT })
        .hover(if open { p.pressed } else { p.hover })
        .press(p.pressed)
        .child(icon(&ic::OUTLINE_DOTS, 14.0).color(p.icon_muted));
    let (srv, dir, name) = (server.clone(), dir.to_owned(), name.to_owned());
    popup::menu_button::<H>(face, anchor, move |s: &mut H, tx: &mut Tx| open_options(s, &srv, &dir, &name, reauthenticate, sign_out, tx))
}

/// Opens server `name`'s ⋯ menu under its row's button.
pub fn open_options<H: McpHost + PopupHost + 'static>(s: &mut H, server: &ServerKey, dir: &str, name: &str, reauthenticate: bool, sign_out: bool, tx: &mut Tx) {
    let mut menu = Menu::new(opencode_i18n::t!("common.moreOptions")).align(Align::End).gap(6.0);
    if reauthenticate {
        menu = menu.item(Item::new("reauthenticate", opencode_i18n::t!("dialog.mcp.reauthenticate")));
    }
    if sign_out {
        menu = menu.item(Item::new("sign-out", opencode_i18n::t!("dialog.mcp.signOut.item")).danger(true));
    }
    let (srv, dir, name) = (server.clone(), dir.to_owned(), name.to_owned());
    popup::open(s, menu, format!("mcp-options-{name}"), tx, move |s: &mut H, picked, tx| match picked {
        Some("reauthenticate") => crate::reauthenticate_from_ui(s, &srv, &dir, &name, tx),
        Some("sign-out") => crate::prompt_sign_out_from_ui(s, &srv, &dir, &name, tx),
        _ => {}
    });
}

fn detail<H: McpHost + PopupHost + 'static>(s: &H, p: &Pal, server: &ServerKey, dir: &str, name: &str, error: &str, copied: bool) -> El {
    let busy = crate::detail_busy(s, server, dir, name);
    let back = dlg::dialog_back_button(p, "mcp-back").on_press(|s: &mut H, tx: &mut Tx| crate::close_detail_from_ui(s, tx));
    let close = dlg::dialog_close_button(p, "mcp-close").mt(-2.0).mr(-2.0).on_press(|s: &mut H, tx: &mut Tx| { crate::close_dialog(s, tx); tx.animated(); });
    let details = opencode_i18n::t!("dialog.mcp.error.details", name = name, error = error);
    let (s1, d1, n1, s2, d2, n2) = (server.clone(), dir.to_owned(), name.to_owned(), server.clone(), dir.to_owned(), name.to_owned());
    let error_text = error.to_owned();
    let copy_btn = button(
        if copied { opencode_i18n::t!("common.copied") } else { opencode_i18n::t!("dialog.mcp.error.copy") },
        ButtonVariant::GhostMuted,
    )
    .icon(if copied { &ic::CHECK } else { &ic::COPY })
    .on_press(move |s: &mut H, tx: &mut Tx| crate::copy_error(s, &details, error_text.clone(), tx))
    .build(&kit(p));
    let disable_btn = button(opencode_i18n::t!("dialog.mcp.error.disable"), ButtonVariant::Ghost)
        .disabled(busy)
        .on_press(move |s: &mut H, tx: &mut Tx| crate::toggle_from_ui(s, &s1, &d1, &n1, false, tx))
        .build(&kit(p));
    let reauth_btn = s.mcp().servers_on(server, dir).and_then(|l| l.iter().find(|m| m.name == name)).filter(|m| account_state(s, server, dir, m).0).map(|_| {
        let (srv, dir, name) = (server.clone(), dir.to_owned(), name.to_owned());
        button(opencode_i18n::t!("dialog.mcp.reauthenticate"), ButtonVariant::Ghost)
            .disabled(busy)
            .on_press(move |s: &mut H, tx: &mut Tx| crate::reauthenticate_from_ui(s, &srv, &dir, &name, tx))
            .build(&kit(p))
    });
    let retry_btn = button(opencode_i18n::t!("common.retry"), ButtonVariant::Neutral)
        .disabled(busy)
        .on_press(move |s: &mut H, tx: &mut Tx| crate::toggle_from_ui(s, &s2, &d2, &n2, true, tx))
        .build(&kit(p));
    build_detail_layout(
        p,
        name,
        error,
        DetailButtons { back, close, copy_btn, disable_btn, reauth_btn, retry_btn },
        &|viewport, content| scroller("mcp-error-scroll").build::<H>(p, viewport, content),
    )
}

fn sign_out_detail<H: McpHost + PopupHost + 'static>(s: &H, p: &Pal, server: &ServerKey, dir: &str, name: &str) -> El {
    let busy = crate::detail_busy(s, server, dir, name);
    let cancel = button(opencode_i18n::t!("common.cancel"), ButtonVariant::Ghost)
        .on_press(|s: &mut H, tx: &mut Tx| crate::close_detail_from_ui(s, tx))
        .build(&kit(p));
    let (srv, dir, confirm_name) = (server.clone(), dir.to_owned(), name.to_owned());
    let confirm = button(opencode_i18n::t!("dialog.mcp.signOut"), ButtonVariant::Danger)
        .disabled(busy)
        .on_press(move |s: &mut H, tx: &mut Tx| crate::confirm_sign_out_from_ui(s, &srv, &dir, &confirm_name, tx))
        .build(&kit(p));
    col()
        .key("mcp-sign-out-confirm")
        .role("alertdialog")
        .label(opencode_i18n::t!("dialog.mcp.signOut.title", name = name))
        .w_full()
        .padding(16.0)
        .gap(12.0)
        .child(text(opencode_i18n::t!("dialog.mcp.signOut.title", name = name)).font(TITLE).color(p.text).wrap())
        .child(text(opencode_i18n::t!("dialog.mcp.signOut.description", name = name)).font(BODY).color(p.muted).wrap())
        .child(row().w_full().gap(8.0).child(spacer()).child(cancel).child(confirm))
}

struct DetailButtons {
    back: El,
    close: El,
    copy_btn: El,
    disable_btn: El,
    reauth_btn: Option<El>,
    retry_btn: El,
}

fn build_list_frame(p: &Pal, search_input: El, scroll: El) -> El {
    let search_field = dlg::compact_search_row("mcp-search-field", dlg::COMPACT_SEARCH_ROW, dlg::compact_search_icon(p), search_input, None).w_full();
    // `.command-palette-compact` (`commands/dialog.css:145-158`): 6 above, 6 to the 1 pt
    // `scaleY(0.5)` hairline, 2 below.
    let search = col()
        .key("mcp-search-row")
        .w_full()
        .pt(6.0)
        .px(6.0)
        .pb(2.0)
        .gap(6.0)
        .child(search_field)
        .child(rune::hairline(p.border).key("mcp-divider").mx(-6.0));
    col().key("mcp-list").w_full().min_h(0.0).shrink().child(search).child(scroll)
}

fn build_list_results(p: &Pal, total_servers: usize, rows: Vec<El>) -> El {
    // `search-list.tsx:335-380`, `search-list.css:105-108, 180-189`: empty hides results padding;
    // populated rows use `.command-palette-compact` (`padding: 0 6px 6px`, `gap: 2px`).
    if rows.is_empty() {
        let words = if total_servers > 0 { opencode_i18n::t!("dialog.mcp.search.empty") } else { opencode_i18n::t!("dialog.mcp.empty") };
        return row().key("mcp-empty").w_full().min_h(dlg::COMPACT_EMPTY_H).center().child(text(words).font(UI).color(p.muted));
    }
    dlg::compact_results_col("mcp-results").children(rows)
}

fn server_row_shell(p: &Pal, m: &McpServer, active: bool, tall: bool, trailing: El) -> El {
    let r = row().key(format!("mcp-row-{}", m.name)).role("option").label(m.name.clone()).w_full();
    let r = if tall { r.min_h(44.0).py(8.0) } else { r.h(28.0) };
    r.px(6.0)
        .gap(16.0)
        .center_y()
        .radius(6.0)
        .fill(if active { p.hover } else { Color::TRANSPARENT })
        .transition(Transition::none())
        .child(
            row()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(6.0)
                .center_y()
                .child(status_dot(p, m.status.name()))
                .child(text(m.name.clone()).font(LABEL).color(if m.status == McpStatus::Disabled { p.muted } else { p.text }).shrink().truncate()),
        )
        .child(trailing)
}

fn build_trailing(view_error: Option<El>, controls: Vec<El>) -> El {
    row().key("mcp-trailing").gap(8.0).center_y().children(view_error).children(controls)
}

/// `.mcp-status-action`: a quiet small ghost-muted button in a switch's weight.
fn action_shell(p: &Pal, key: &str, label: &str, a11y: &str, busy: bool) -> El {
    let e = row()
        .key(key.to_owned())
        .role("button")
        .label(a11y.to_owned())
        .h(20.0)
        .px(5.0)
        .center()
        .radius(4.0)
        .child(text(label.to_owned()).font(ACTION).color(p.muted));
    if busy { e.opacity(0.5) } else { e.hover(p.hover).press(p.pressed) }
}

#[inline(never)]
fn build_detail_layout(p: &Pal, name: &str, error: &str, buttons: DetailButtons, build_scroll: &dyn Fn(El, El) -> El) -> El {
    let header = row()
        .key("mcp-error-header")
        .w_full()
        .pt(16.0)
        .px(16.0)
        .pb(12.0)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .gap(4.0)
                .child(row().gap(8.0).center_y().child(buttons.back).child(text(name.to_owned()).font(TITLE).color(p.text).wrap_anywhere().grow(1.0).shrink()))
                .child(text(opencode_i18n::t!("dialog.mcp.error.status")).font(BODY).color(p.muted)),
        )
        .child(buttons.close);
    let actions = row()
        .key("mcp-error-actions")
        .w_full()
        .gap(8.0)
        .child(buttons.copy_btn)
        .child(spacer())
        .child(buttons.disable_btn)
        .children(buttons.reauth_btn)
        .child(buttons.retry_btn);
    col()
        .key("mcp-error")
        .w_full()
        .shrink()
        .min_h(0.0)
        .child(header)
        .child(
            col()
                .key("mcp-error-details")
                .w_full()
                .shrink()
                .min_h(0.0)
                .px(16.0)
                .pb(16.0)
                .gap(12.0)
                .child(build_scroll(
                    // A long server stack stays in its block, so Copy / Disable / Retry never leave the card.
                    col()
                        .w_full()
                        .max_h(240.0)
                        .shrink()
                        .min_h(0.0)
                        .radius(6.0)
                        .fill(p.layer3)
                        .clip_rounded(6.0),
                    col()
                        .w_full()
                        .py(8.0)
                        .px(12.0)
                        .child(text(error.to_owned()).font(ERROR).color(p.text).wrap_anywhere().selectable(true).selection_style(p.field_selection)),
                ))
                .child(actions),
        )
}
