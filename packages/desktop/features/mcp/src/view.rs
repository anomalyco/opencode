//! The MCPs dialog (`providers/connect/mcp-dialog.tsx`): the compact command palette's frame,
//! sized via [`DialogSize::Large`] with its search field leading, each server's status dot, name
//! and switch (or Sign in), and a failed server's error view with Copy details, Disable and Try
//! again.

use std::borrow::Cow;
use std::rc::Rc;

use opencode_kit::integration::{McpServer, McpStatus};
use opencode_kit::servers::ServerKey;
use opencode_ui::dialog::{self as dlg, DialogSize};
use opencode_ui::palette::{Pal, kit};
use opencode_ui::popup::{self, Item, Menu, PopupHost};
use opencode_ui::scroller::{Bar, scroller};
use opencode_ui::style::UI;
use opencode_ui::virtual_key::with_prefixed_key;
use opencode_ui::widgets::{self, DialogKind, Fit};
use rune::{Align, Color, Cx, El, Key, KeyEvent, TextStyle, Transition, Tx, col, row, spacer, text};
use rune_kit::{ButtonVariant, Switch};
use rune_theme_opencode::icons as ic;

use crate::ui::{self, BODY, LABEL, TITLE, button, status_dot};
use crate::{Detail, Dialog, Mcp, McpHost};

const ERROR: TextStyle = TextStyle::new(12.0, 440.0).mono().lh(18.0);
/// `.mcp-status-action`: a small ghost-muted button at 11 on 16.
const ACTION: TextStyle = TextStyle::new(11.0, 440.0).lh(16.0).tracking(0.05);

/// The dialog's servers as listed: by name, a search narrowing them by name or status.
pub fn rows(host: &dyn McpHost) -> Vec<McpServer> {
    matching_refs(host.mcp()).into_iter().cloned().collect()
}

/// The dialog's matching servers in listed order without cloning each [`McpServer`].
fn matching_refs(mcp: &Mcp) -> Vec<&McpServer> {
    let Some(open) = &mcp.open else { return Vec::new() };
    let query = lower(open.search.text.trim());
    let mut list: Vec<&McpServer> = mcp
        .servers_on(&open.server, &open.dir)
        .unwrap_or_default()
        .iter()
        .filter(|m| query.is_empty() || subsequence(&query, &lower(&m.name)) || subsequence(&query, m.status.name()))
        .collect();
    list.sort_by(|a, b| rune::text::compare_names(&a.name, &b.name));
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
    let mcp = host.mcp();
    let Some(open) = &mcp.open else { return false };
    if !matches!(open.detail, Detail::Closed) || open.search.is_composing() {
        return false;
    }
    if let Some(step) = opencode_ui::popover::nav_step_tx(ev, false, tx) {
        let next = {
            let matches = matching_refs(mcp);
            if matches.is_empty() {
                return false;
            }
            let at = open.active.as_deref().and_then(|a| matches.iter().position(|m| m.name.as_str() == a));
            matches[opencode_ui::popover::cycle(matches.len(), at, step)].name.clone()
        };
        if let Some(open) = host.mcp_mut().open.as_mut() {
            open.active = Some(next);
        }
        tx.instant();
        return true;
    }
    match ev.key {
        Key::Enter => {
            let name = open
                .active
                .clone()
                .or_else(|| matching_refs(mcp).first().map(|m| m.name.clone()));
            let Some(name) = name else { return false };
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
/// The MCP sign-out confirmation modal layer (`DialogSize::Normal`, centered).
pub fn sign_out_layer<H: McpHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    let Some(target) = &s.mcp().sign_out else { return Vec::new() };
    let card = sign_out_detail(s, p, &target.server, &target.dir, &target.name)
        .modal_tx(true, |s: &mut H, tx| { crate::close_sign_out(s, tx); tx.animated(); });
    widgets::sized_modal("mcp-sign-out", p, DialogSize::Normal, Fit::Content, ui::dialog_window(s, cx), card)
}

pub fn dialog<H: McpHost + PopupHost + 'static>(s: &H, p: &Pal, win: [f32; 2], hover_none: bool) -> Vec<El> {
    let Some(open) = &s.mcp().open else { return Vec::new() };
    let body = match &open.detail {
        Detail::Open { name, error, copied, .. } => detail(s, p, &open.server, &open.dir, name, error, copied.as_deref() == Some(error.as_str())),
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
    let mcp = s.mcp();
    let servers = matching_refs(mcp);
    let total = mcp.servers_on(&open.server, &open.dir).map_or(0, <[McpServer]>::len);
    let active = open.active.as_deref().or_else(|| servers.first().map(|m| m.name.as_str()));
    let search_input = dlg::combobox_field(
        dlg::compact_search_field_colored(&open.search, p, "mcp-search", placeholder, p.faint).label_static(placeholder),
        active.map(|n| format!("mcp-row-{n}")),
    );
    let search_input = if servers.is_empty() { search_input.described_by("mcp-empty") } else { search_input }
        .on_edit_opt(|s: &mut H| s.mcp_mut().search_mut())
        .on_input_change(|s: &mut H, tx: &mut Tx| crate::clear_active(s, tx))
        .on_input_key(|s: &mut H, ev, tx| crate::key(s, ev, tx));
    let count = servers.len();
    let row_els: Vec<El> = servers
        .iter()
        .enumerate()
        .map(|(i, &m)| server_row(s, p, &open.server, &open.dir, m, active == Some(m.name.as_str()), tall).position_in_set(i + 1, count))
        .collect();
    let results = build_list_results(p, total, row_els);
    // `SearchList`'s `MenuScroll` (`mcp-dialog.tsx:231`, `search-list.tsx:319`).
    let scroll = scroller("mcp-scroll").bar(Bar::MenuScroll).build::<H>(p, col().w_full().shrink().min_h(0.0), results);
    build_list_frame(p, search_input, scroll)
}

fn server_row<H: McpHost + PopupHost + 'static>(s: &H, p: &Pal, server: &ServerKey, dir: &str, m: &McpServer, active: bool, tall: bool) -> El {
    let name: Rc<str> = Rc::from(m.name.as_str());
    let hover = Rc::clone(&name);
    server_row_shell(p, m, active, tall, trailing_on(s, p, server, dir, m))
        .on_hover_change(move |s: &mut H, inside, tx: &mut Tx| crate::set_active_on_hover(s, &hover, inside, tx))
        .on_press(move |s: &mut H, tx: &mut Tx| select(s, &name, tx))
}

/// Pre-read inputs for [`trailing_with`], keeping callers free of a [`McpHost`] bound.
#[derive(Clone, Copy)]
pub struct TrailingArgs<'a> {
    pub server: &'a ServerKey,
    pub dir: &'a str,
    pub mcp: &'a McpServer,
    pub busy: bool,
    pub has_credentials: bool,
}

/// Plain function-pointer callbacks invoked by [`trailing_with`]'s controls.
pub struct TrailingActions<H> {
    pub on_view_error: fn(&mut H, &ServerKey, &str, &str, &mut Tx),
    pub on_toggle: fn(&mut H, &ServerKey, &str, &str, bool, &mut Tx),
    pub on_sign_out: fn(&mut H, &ServerKey, &str, &str, &mut Tx),
}

/// Opens a failed server's error view from a row control.
pub fn open_error_from_row(host: &mut dyn McpHost, server: &ServerKey, dir: &str, name: &str, tx: &mut Tx) {
    crate::open_error_from_row(host, server, dir, name, tx);
}

/// Connects, disconnects, or starts sign-in for a server from a row control.
pub fn toggle_from_ui(host: &mut dyn McpHost, server: &ServerKey, dir: &str, name: &str, enabled: bool, tx: &mut Tx) {
    crate::toggle_from_ui(host, server, dir, name, enabled, tx);
}

/// The switch or Sign in a server row ends with, and View error before it when it failed; the
/// Settings page's rows end the same.
pub fn trailing<H: McpHost + PopupHost + 'static>(s: &H, p: &Pal, dir: &str, m: &McpServer) -> El {
    let server = s.active_server();
    trailing_on(s, p, &server, dir, m)
}

fn trailing_on<H: McpHost + PopupHost + 'static>(s: &H, p: &Pal, server: &ServerKey, dir: &str, m: &McpServer) -> El {
    let busy = s.mcp().is_busy_on(server, dir, &m.name);
    let pending = busy || m.status == McpStatus::Pending;
    trailing_with(
        s,
        p,
        TrailingArgs {
            server,
            dir,
            mcp: m,
            busy,
            has_credentials: !pending && has_credentials(s, server, dir, m),
        },
        TrailingActions {
            on_view_error: open_error_cb::<H>,
            on_toggle: toggle_cb::<H>,
            on_sign_out: prompt_sign_out_cb::<H>,
        },
    )
}

fn open_error_cb<H: McpHost>(s: &mut H, server: &ServerKey, dir: &str, name: &str, tx: &mut Tx) {
    crate::open_error_from_row(s, server, dir, name, tx);
}

fn toggle_cb<H: McpHost>(s: &mut H, server: &ServerKey, dir: &str, name: &str, enabled: bool, tx: &mut Tx) {
    crate::toggle_from_ui(s, server, dir, name, enabled, tx);
}

fn prompt_sign_out_cb<H: McpHost>(s: &mut H, server: &ServerKey, dir: &str, name: &str, tx: &mut Tx) {
    crate::prompt_sign_out(s, server.clone(), dir, name, tx);
}

/// Host-trait-free [`trailing`], taking pre-read row state and plain callbacks so split callers
/// avoid referencing [`McpHost`] or pulling MCP dialog and toggle state machines into shared code.
pub fn trailing_with<H: PopupHost + 'static>(
    s: &H,
    p: &Pal,
    args: TrailingArgs<'_>,
    actions: TrailingActions<H>,
) -> El {
    let TrailingArgs { server, dir, mcp: m, busy, has_credentials } = args;
    let TrailingActions { on_view_error, on_toggle, on_sign_out } = actions;
    let pending = busy || m.status == McpStatus::Pending;
    let view_error = matches!(m.status, McpStatus::Failed(_)).then(|| {
        let (srv, name, dir2) = (server.clone(), m.name.clone(), dir.to_owned());
        action_shell(p, "mcp-view-error", opencode_i18n::t!("dialog.mcp.error.view"), &opencode_i18n::t!("dialog.mcp.error.viewLabel", name = m.name), false)
            .on_press(move |s: &mut H, tx: &mut Tx| on_view_error(s, &srv, &dir2, &name, tx))
    });
    let menu = (!pending && has_credentials).then(|| options_menu::<H>(s, p, server, dir, &m.name, on_sign_out));
    if matches!(m.status, McpStatus::NeedsAuth(_)) && m.integration.is_some() {
        let label = if busy { opencode_i18n::t!("dialog.mcp.signingIn") } else { opencode_i18n::t!("dialog.mcp.signIn") };
        let mut sign_in_btn = action_shell(p, "mcp-sign-in", label, &opencode_i18n::t!("dialog.mcp.signIn.open", name = m.name), busy);
        if !busy {
            let (srv, dir, name) = (server.clone(), dir.to_owned(), m.name.clone());
            sign_in_btn = sign_in_btn.on_press(move |s: &mut H, tx: &mut Tx| on_toggle(s, &srv, &dir, &name, true, tx));
        }
        // `.mcp-status-action:last-child`: the label lines up with the switches above and below it.
        return build_trailing(view_error, menu, sign_in_btn.mr(-5.0));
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
        .on_toggle_tx(move |s: &mut H, tx: &mut Tx| on_toggle(s, &srv, &dir, &name, !on, tx))
        .build(&kit(p))
        .key("mcp-switch");
    build_trailing(view_error, menu, row().key("mcp-switch-root").pl(8.0).center_y().child(switch))
}

fn has_credentials(s: &dyn McpHost, server: &ServerKey, dir: &str, m: &McpServer) -> bool {
    m.integration
        .as_deref()
        .and_then(|id| s.integration_on(server, dir, id))
        .is_some_and(|integration| integration.connections.iter().any(|c| c.credential))
}

/// The row's `⋯` menu offering Sign out.
fn options_menu<H: PopupHost + 'static>(
    s: &H,
    p: &Pal,
    server: &ServerKey,
    dir: &str,
    name: &str,
    on_sign_out: fn(&mut H, &ServerKey, &str, &str, &mut Tx),
) -> El {
    let label = opencode_i18n::t!("dialog.mcp.options", name = name);
    let (srv, dir, owned_name) = (server.clone(), dir.to_owned(), name.to_owned());
    with_prefixed_key("mcp-options-", name, |a| {
        let open = s.popup().open_at(a);
        popup::dots_menu_button::<H>(p, a, label, 20.0, open, move |s: &mut H, tx: &mut Tx| {
            open_options_with(s, &srv, &dir, &owned_name, tx, on_sign_out);
        })
    })
}

/// Opens server `name`'s `⋯` menu under its row's button.
pub fn open_options<H: McpHost + PopupHost + 'static>(s: &mut H, server: &ServerKey, dir: &str, name: &str, tx: &mut Tx) {
    open_options_with(s, server, dir, name, tx, prompt_sign_out_cb::<H>);
}

fn open_options_with<H: PopupHost + 'static>(
    s: &mut H,
    server: &ServerKey,
    dir: &str,
    name: &str,
    tx: &mut Tx,
    on_sign_out: fn(&mut H, &ServerKey, &str, &str, &mut Tx),
) {
    let menu = Menu::new(opencode_i18n::t!("common.moreOptions"))
        .align(Align::End)
        .gap(6.0)
        .item(Item::new("sign-out", opencode_i18n::t!("dialog.mcp.signOut")).danger(true));
    let (srv, dir, name) = (server.clone(), dir.to_owned(), name.to_owned());
    popup::open(s, menu, format!("mcp-options-{name}"), tx, move |s: &mut H, picked, tx| {
        if picked == Some("sign-out") {
            on_sign_out(s, &srv, &dir, &name, tx);
        }
    });
}

fn detail<H: McpHost + 'static>(s: &H, p: &Pal, server: &ServerKey, dir: &str, name: &str, error: &str, copied: bool) -> El {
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
    let retry_btn = button(opencode_i18n::t!("common.retry"), ButtonVariant::Neutral)
        .disabled(busy)
        .on_press(move |s: &mut H, tx: &mut Tx| crate::toggle_from_ui(s, &s2, &d2, &n2, true, tx))
        .build(&kit(p));
    build_detail_layout(
        p,
        name,
        error,
        DetailButtons { back, close, copy_btn, disable_btn, retry_btn },
        &|viewport, content| scroller("mcp-error-scroll").build::<H>(p, viewport, content),
    )
}

fn sign_out_detail<H: McpHost + 'static>(s: &H, p: &Pal, server: &ServerKey, dir: &str, name: &str) -> El {
    let busy = crate::detail_busy(s, server, dir, name);
    let cancel = button(opencode_i18n::t!("common.cancel"), ButtonVariant::Ghost)
        .on_press(|s: &mut H, tx: &mut Tx| { crate::close_sign_out(s, tx); tx.animated(); })
        .build(&kit(p))
        .autofocus();
    let (srv, dir, confirm_name) = (server.clone(), dir.to_owned(), name.to_owned());
    let confirm = button(opencode_i18n::t!("dialog.mcp.signOut"), ButtonVariant::Danger)
        .disabled(busy)
        .on_press(move |s: &mut H, tx: &mut Tx| crate::confirm_sign_out_from_ui(s, &srv, &dir, &confirm_name, tx))
        .build(&kit(p));
    let title = opencode_i18n::t!("dialog.mcp.signOut.title", name = name);
    widgets::dialog_card(p, DialogKind::Form)
        .key("mcp-sign-out-confirm")
        .role("alertdialog")
        .label(title.clone())
        .described_by("mcp-sign-out-desc")
        .child(
            col()
                .w_full()
                .padding(16.0)
                .gap(4.0)
                .child(text(title).font(TITLE).color(p.text).wrap().w_full())
                .child(text(opencode_i18n::t!("dialog.mcp.signOut.description", name = name)).key("mcp-sign-out-desc").font(BODY).color(p.muted).wrap().w_full()),
        )
        .child(row().w_full().padding(16.0).gap(8.0).child(spacer()).child(cancel).child(confirm))
}

struct DetailButtons {
    back: El,
    close: El,
    copy_btn: El,
    disable_btn: El,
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
    dlg::compact_results_col("mcp-results").role("listbox").label_static(opencode_i18n::t!("dialog.mcp.search.placeholder")).children(rows)
}

fn server_row_shell(p: &Pal, m: &McpServer, active: bool, tall: bool, trailing: El) -> El {
    let r = with_prefixed_key("mcp-row-", &m.name, |k| row().key(k))
        .role("option")
        .label(format!("{}, {}", m.name, m.status.name()))
        .focus_selected(active)
        .w_full();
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
                .child(text(m.name.as_str()).font(LABEL).color(if m.status == McpStatus::Disabled { p.muted } else { p.text }).shrink().truncate()),
        )
        .child(trailing)
}

fn build_trailing(view_error: Option<El>, menu: Option<El>, control: El) -> El {
    row().key("mcp-trailing").gap(8.0).center_y().children(view_error).children(menu).child(control)
}

/// `.mcp-status-action`: a quiet small ghost-muted button in a switch's weight.
fn action_shell(p: &Pal, key: &str, label: &str, a11y: &str, busy: bool) -> El {
    let e = row()
        .key(key)
        .role("button")
        .label(a11y.to_owned())
        .h(20.0)
        .px(5.0)
        .center()
        .radius(4.0)
        .child(text(label).font(ACTION).color(p.muted));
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
                .child(row().gap(8.0).center_y().child(buttons.back).child(text(name).font(TITLE).color(p.text).wrap_anywhere().grow(1.0).shrink()))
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
                        .child(text(error).font(ERROR).color(p.text).wrap_anywhere().selectable(true).selection_style(p.field_selection)),
                ))
                .child(actions),
        )
}
