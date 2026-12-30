//! The connect dialog on screen (`providers/connect/dialog.tsx`, `#63829`, `#64882`, `#64927`):
//! a large surface matching palette width (`680 × 600`) on the base fill with 12 pt corners;
//! every step fits its content up to the large height, and the top edge stays where that height
//! puts it. The list is the search dialog's (`search-list.css` `.search-dialog`): a bare search
//! under a compact header, a hairline across.

use opencode_ui::dialog::{self as ui_dialog, DialogSize};
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Pal, kit};
use rune::{Color, Cx, El, Key, KeyEvent, TextStyle, Transition, Tx, col, el, icon, row, spacer, text};
use rune_kit::TextInput;
use rune_theme_opencode::icons as ic;

use opencode_kit::integration::{Connection, Integration, MethodKind};

use crate::catalog;
use crate::dialog::{self, BackTarget, Event, Frame};
use crate::machine::{self as conn, Retry, Screen, Signin, State as Conn};
use crate::ui::{self, BODY, BODY_MED, Fit};
use crate::{AuthHost, ConnectHost, Open};

/// The search dialog's title and description (`#64882`): 13 on a 20 line.
const TITLE: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);
const DESCRIPTION: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);

/// The integrations the list offers, in the TUI's groups: connected first (popular order, then
/// alphabetical), then the remaining popular ones in their order, then the rest by name. MCP
/// sign-ins live in the MCPs dialog (`providers/connect/dialog.tsx:288,316`, `opencode#66897`).
/// Go is listed only with a saved Go key, before OpenCode (`providers/connect/dialog.tsx`, `#65466`).
// `packages/app/src/providers/catalog/order.ts` (`opencode#66736`).
const POPULAR: [&str; 10] = ["opencode-go", "opencode", "google-ai-plan", "openai", "anthropic", "claude-agent", "github-copilot", "google", "openrouter", "vercel"];

/// Claude Agent is its own provider, but people look for a Claude plan under Anthropic, so the
/// lists of providers to connect show it there (`providers/catalog/order.ts` `listedUnder`,
/// `opencode#70138`).
const LISTED_UNDER: [(&str, &str); 1] = [("claude-agent", "anthropic")];

pub(crate) fn listed_under(id: &str) -> Option<&'static str> {
    LISTED_UNDER.iter().find(|(child, _)| *child == id).map(|(_, parent)| *parent)
}

/// Extra search terms for providers people look up by a related product name, without changing
/// the displayed label.
const SEARCH_TERMS: [(&str, &[&str]); 2] = [
    ("opencode", &["console", "go", "zen", "plus", "account"]),
    ("google-ai-plan", &["antigravity", "agy", "gemini"]),
];

fn search_terms(id: &str) -> &'static [&'static str] {
    SEARCH_TERMS.iter().find(|(provider, _)| *provider == id).map_or(&[], |(_, terms)| *terms)
}

fn popular_rank(id: &str) -> usize {
    POPULAR.iter().position(|&p| p == id).unwrap_or(POPULAR.len())
}

/// Muted note beside an unconnected row: OpenCode Go's tagline (`#65466`) and, in Anthropic's
/// group, what Claude Agent signs in with (`providerNote`, `opencode#70138`).
fn provider_note(id: &str) -> Option<&'static str> {
    match id {
        "opencode-go" => Some(opencode_i18n::t!("dialog.provider.opencodeGo.tagline")),
        "claude-agent" => Some(opencode_i18n::t!("dialog.provider.claudeAgent.note")),
        _ => None,
    }
}

pub struct Row {
    pub id: String,
    pub name: String,
    pub account: Option<String>,
    pub needs_sign_in: bool,
    /// Environment variables only: nothing to connect from here.
    pub disabled: bool,
}

fn row_of(i: &Integration, name: String, connections: &[&Connection]) -> Row {
    Row {
        id: i.id.clone(),
        name,
        account: connections.first().map(|c| c.label.clone()),
        // The integration's own status covers a sign-in nobody has made yet, which has no connection.
        needs_sign_in: connections.first().is_some_and(|c| c.status.is_some()) || i.status.is_some(),
        disabled: i.connect_methods().is_empty() && i.accounts().is_empty(),
    }
}

pub fn groups(host: &dyn ConnectHost) -> Vec<(&'static str, Vec<Row>)> {
    let open = host.connect().dialog();
    let query = open.map_or("", |o| o.search.text.trim());
    let fold = ui::search_fold();
    let list = catalog::dialog_integrations(host).unwrap_or_default();
    let listed: Vec<&Integration> = list
        .iter()
        .map(|i| &**i)
        .filter(|i| i.source.as_deref() != Some("mcp"))
        // OpenCode Go connects through OpenCode: listed only for someone who saved a Go key (`#65466`).
        .filter(|i| i.id != "opencode-go" || i.connections.iter().any(|c| c.credential))
        .collect();
    // A provider's row stands for the providers listed under it too, which come first once the
    // row is opened (`ProviderPicker` `members`, `opencode#70138`).
    let members = |id: &str| -> Vec<&Integration> {
        let under = listed.iter().filter(|i| listed_under(&i.id) == Some(id));
        under.chain(listed.iter().filter(|i| i.id == id)).copied().collect()
    };
    if let Some(group) = open.and_then(|o| o.dialog.group.as_deref()) {
        let rows = members(group)
            .into_iter()
            .map(|i| {
                // Inside its group a provider's own row is named for how it signs in: the header carries its name.
                let name = if i.id == group { i.connect_methods().iter().map(|m| m.title()).collect::<Vec<_>>().join(", ") } else { i.name.clone() };
                row_of(i, name, &i.connections.iter().collect::<Vec<_>>())
            })
            .collect();
        return vec![("", rows)];
    }
    let rows: Vec<(Row, bool)> = listed
        .iter()
        .filter(|i| !listed_under(&i.id).is_some_and(|parent| listed.iter().any(|l| l.id == parent)))
        .filter_map(|i| {
            let of = members(&i.id);
            let direct = query.is_empty() || of.iter().any(|m| fold.contains(&format!("{} {}", m.id, m.name), query));
            let via_term = !direct && of.iter().any(|m| search_terms(&m.id).iter().any(|term| fold.contains(term, query)));
            (direct || via_term).then(|| (row_of(i, i.name.clone(), &of.iter().flat_map(|m| m.connections.iter()).collect::<Vec<_>>()), via_term))
        })
        .collect();
    let (mut connected_rows, rest): (Vec<_>, Vec<_>) = rows.into_iter().partition(|(r, _)| r.account.is_some());
    // Direct name/ID matches stay ahead of extra search-term matches; within each, popular
    // providers keep their Popular order and the rest are alphabetical (opencode#66897).
    connected_rows.sort_by(|(a, a_term), (b, b_term)| {
        a_term
            .cmp(b_term)
            .then_with(|| popular_rank(&a.id).cmp(&popular_rank(&b.id)))
            .then_with(|| rune::text::compare_names(&a.name, &b.name))
    });
    let (mut popular, mut services): (Vec<_>, Vec<_>) = rest.into_iter().partition(|(r, _)| POPULAR.contains(&r.id.as_str()));
    popular.sort_by_key(|(r, via_term)| (*via_term, popular_rank(&r.id)));
    services.sort_by(|(a, a_term), (b, b_term)| a_term.cmp(b_term).then_with(|| rune::text::compare_names(&a.name, &b.name)));
    let strip = |items: Vec<(Row, bool)>| -> Vec<Row> { items.into_iter().map(|(r, _)| r).collect() };
    [
        (opencode_i18n::t!("dialog.provider.connected"), strip(connected_rows)),
        (opencode_i18n::t!("dialog.provider.group.popular"), strip(popular)),
        (opencode_i18n::t!("dialog.provider.group.services"), strip(services)),
    ]
    .into_iter()
    .filter(|(_, r)| !r.is_empty())
    .collect()
}

/// The rows the arrows move through: every one but those connected from the environment only.
fn rows(host: &dyn ConnectHost) -> Vec<String> {
    groups(host).into_iter().flat_map(|(_, r)| r).filter(|r| !r.disabled).map(|r| r.id).collect()
}

/// The highlight starts over with the list: a group opens on its first row, which Enter picks, and
/// every provider on none (`ProviderPicker`'s effect, `opencode#70138`).
pub(crate) fn enter_group(host: &mut dyn ConnectHost) {
    let Some(grouped) = host.connect().dialog().filter(|o| o.dialog.provider.is_none()).map(|o| o.dialog.group.is_some()) else { return };
    let first = if grouped { rows(host).into_iter().next() } else { None };
    if let Some(open) = host.connect_mut().dialog_mut() {
        open.active = first;
    }
}

/// ↑ ↓ and ↵ in the list.
pub fn picker_key(host: &mut dyn ConnectHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let ids = rows(host);
    let Some(open) = host.connect_mut().dialog_mut() else { return false };
    if open.search.is_composing() {
        return false;
    }
    if let Some(step) = opencode_ui::popover::nav_step_tx(ev, false, tx) {
        if ids.is_empty() {
            return false;
        }
        let at = open.active.as_ref().and_then(|a| ids.iter().position(|i| i == a));
        let n = ids.len();
        let next = match (at, step > 0) {
            (None, true) => 0,
            (None, false) => n - 1,
            (Some(i), true) => (i + 1) % n,
            (Some(i), false) => (i + n - 1) % n,
        };
        open.active = Some(ids[next].clone());
        tx.instant();
        tx.scroll_into_view_in("connect-list", format!("provider-{}", ids[next]));
        return true;
    }
    match ev.key {
        Key::Enter => {
            let Some(id) = open.active.clone() else { return false };
            pick(host, &id, tx);
            true
        }
        _ => false,
    }
}

/// The dialog's name: the list's, or the step's title.
pub fn title(host: &dyn ConnectHost) -> String {
    let Some(open) = host.connect().dialog() else { return String::new() };
    let Some(p) = &open.dialog.provider else {
        return match open.dialog.group.as_deref() {
            Some(group) => opencode_i18n::t!("provider.connect.title", provider = step_name(host, group)),
            None => opencode_i18n::t!("dialog.provider.title").into(),
        };
    };
    let name = step_name(host, &p.id);
    match dialog::body(&open.dialog) {
        dialog::Body::Models => opencode_i18n::t!("provider.connect.models.title", provider = name),
        _ => opencode_i18n::t!("provider.connect.title", provider = name),
    }
}

fn pick(host: &mut dyn ConnectHost, id: &str, tx: &mut Tx) {
    tx.instant();
    crate::select(host, id, tx);
}

fn close_on_backdrop(host: &mut dyn ConnectHost, authorizing: bool, tx: &mut Tx) {
    if crate::steps::close_menu(host, tx.by_keys(), tx) {
        return;
    }
    if !authorizing {
        crate::close(host, tx);
        tx.animated();
    }
}

fn navigate(host: &mut dyn ConnectHost, target: BackTarget, tx: &mut Tx) {
    tx.instant();
    crate::connect_event(host, Event::Navigate(target), tx);
}

fn clear_active(host: &mut dyn ConnectHost, tx: &mut Tx) {
    tx.instant();
    if let Some(o) = host.connect_mut().dialog_mut() {
        o.active = None;
    }
}

fn set_active(host: &mut dyn ConnectHost, id: &str, active: bool, tx: &mut Tx) {
    if active && let Some(o) = host.connect_mut().dialog_mut() {
        tx.instant();
        o.active = Some(id.to_owned());
    }
}

fn step_name(host: &dyn ConnectHost, id: &str) -> String {
    if id == dialog::CONSOLE {
        opencode_i18n::t!("provider.connect.opencode.name").into()
    } else {
        crate::provider_name(host, id)
    }
}

fn remote_label(host: &dyn ConnectHost, p: &Pal, id: &str) -> Option<El> {
    if id != dialog::CONSOLE {
        return None;
    }
    let AuthHost::Remote(name) = &host.connect().dialog()?.auth_host else { return None };
    let label = opencode_i18n::t!("provider.connect.remote.label", server = name);
    Some(
        row()
            .key("connect-remote")
            .max_w(160.0)
            .shrink()
            .mr(12.0)
            .center_y()
            .gap(6.0)
            .help(opencode_i18n::t!("provider.connect.remote.description"))
            .child(icon(&ic::SERVER, 14.0).color(p.icon_muted))
            .child(text(label).font(TITLE).color(p.muted).truncate()),
    )
}

/// The Connect provider dialog modal layer (`DialogSize::Large`, content fit).
pub fn layer<H: ConnectHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    if !s.connect().is_open() {
        return Vec::new();
    }
    let win = ui::dialog_window(s, cx);
    dialog(s, p, win)
}

/// Builds the Connect provider dialog modal sized for `win`.
pub fn dialog<H: ConnectHost + 'static>(s: &H, p: &Pal, win: [f32; 2]) -> Vec<El> {
    let Some(open) = s.connect().dialog() else { return Vec::new() };
    let frame = dialog::frame(&open.dialog);
    let authorizing = open.dialog.provider.as_ref().and_then(|p| p.step.connect()).is_some_and(crate::machine::authorizing);
    let label = title(s);
    let surface = ui_dialog::compact_list_surface(p, "connect-dialog", label.clone());
    let surface = if frame == Frame::Models {
        let id = open.dialog.provider.as_ref().map(|pr| pr.id.clone()).unwrap_or_default();
        let pname = step_name(s, &id);
        surface.child(crate::steps::models::view(s, open, p, &id, &pname, remote_label(s, p, &id)))
    } else {
        let head = header(s, open, p, frame);
        let content = match frame {
            Frame::Picker => picker(s, open, p),
            _ => build_focus_host(label, crate::steps::body(s, p, frame)),
        };
        surface.child(head).child(content)
    }
    // A stray press beside it mustn't drop a sign-in the user is finishing in the browser.
    .modal_tx(true, move |s: &mut H, tx| close_on_backdrop(s, authorizing, tx));
    // Console's start/API-key steps and all browser sign-in steps use `DialogSize::Tall`: 480 pt
    // wide while sharing `DialogSize::Large`'s fixed top edge so the dialog doesn't jump vertically
    // between steps. Keep their `Busy` and `Failed` states at `Tall` too so starting or failing
    // sign-in doesn't jump 480 -> 680 -> 480 pt. The picker and other steps stay `Large` (`#64882`).
    let compact_flow = open.dialog.provider.as_ref().is_some_and(|pr| {
        if pr.id == dialog::CONSOLE {
            return true;
        }
        let Some(c) = pr.step.connect() else { return false };
        match c {
            Conn::Failed(_, _, Retry::Poll(s) | Retry::Refresh(s)) => matches!(s, Signin::Browser { .. }),
            _ => conn::method(c).is_some_and(|m| m.kind == MethodKind::Oauth),
        }
    });
    let size = match dialog::body(&open.dialog) {
        dialog::Body::ConsoleStart { .. } | dialog::Body::Browser { .. } | dialog::Body::ConsoleKey { .. } => DialogSize::Tall,
        dialog::Body::Screen(Screen::Busy | Screen::Failed) if compact_flow => DialogSize::Tall,
        _ => DialogSize::Large,
    };
    ui::sized_modal("connect", p, size, Fit::Content, win, surface)
}

#[inline(never)]
fn build_focus_host(label: String, body: El) -> El {
    col()
        .key("connect-focus-host")
        .focusable(true)
        .tab_index(-1)
        .no_focus_ring()
        .role("group")
        .label(label)
        .w_full()
        .shrink()
        .min_h(0.0)
        .child(body)
}

fn close_button<H: ConnectHost + 'static>(p: &Pal) -> El {
    ui_dialog::dialog_close_button(p, "connect-close").on_press(|s: &mut H, tx: &mut Tx| { crate::close(s, tx); tx.animated(); })
}

fn crumb<H: ConnectHost + 'static>(content: El, key: &'static str, name: String, target: Option<BackTarget>) -> El {
    let el = content.key(key);
    match target {
        None => el,
        Some(target) => el.role("button").label(name).on_press(move |s: &mut H, tx: &mut Tx| navigate(s, target, tx)),
    }
}

#[inline(never)]
fn named_crumb_face(p: &Pal, id: &str, name: &str, last: bool) -> El {
    let label = if last { text(name.to_owned()).font(BODY_MED).color(p.text) } else { text(name.to_owned()).font(TITLE).color(p.faint) };
    row().shrink().min_w(0.0).gap(6.0).center_y().child(ui::provider_mark(id, p.icon)).child(label.truncate())
}

fn header<H: ConnectHost + 'static>(s: &H, open: &Open, p: &Pal, frame: Frame) -> El {
    let close = close_button::<H>(p);
    let root = opencode_i18n::t!("provider.connect.breadcrumb.root");
    let root_crumb = |target| crumb::<H>(text(root).font(TITLE).color(p.faint), "connect-crumb-root", root.into(), target);
    // The last crumb is where the dialog is; the ones before it lead back (`dialog.tsx` crumbs).
    let named = |id: &str, key: &'static str, last: bool, target| {
        let name = step_name(s, id);
        crumb::<H>(named_crumb_face(p, id, &name, last), key, name, target)
    };
    let group = open.dialog.group.as_deref();
    match frame {
        Frame::Models => el(),
        // `.search-dialog`: 10 pt above and at the end, 14 before, 6 below.
        Frame::Picker => match group {
            // A group's header is the path to it (`crumbs`, `opencode#70138`).
            Some(id) => build_provider_header(p, vec![root_crumb(Some(BackTarget::Picker)), named(id, "connect-crumb-group", true, None)], None, close),
            None => build_picker_header(p, close),
        },
        Frame::Provider | Frame::Accounts => {
            let Some(provider) = open.dialog.provider.as_ref() else { return row() };
            // The provider's own sign-in is picked from its group, so its crumb names the group and leads back to it.
            let own = group.is_some_and(|id| *id == provider.id);
            let target = dialog::back_target(&open.dialog).filter(|t| match t {
                BackTarget::Picker => false,
                BackTarget::Group => own,
                _ => true,
            });
            let mut crumbs = vec![root_crumb((!open.dialog.standalone).then_some(BackTarget::Picker))];
            crumbs.extend(group.filter(|_| !own).map(|id| named(id, "connect-crumb-group", false, Some(BackTarget::Group))));
            crumbs.push(named(&provider.id, "connect-crumb-provider", true, target));
            build_provider_header(p, crumbs, remote_label(s, p, &provider.id), close)
        }
    }
}

#[inline(never)]
fn build_header_row(lead: El, remote: Option<El>, close: El) -> El {
    // `.search-dialog` (`#64882`): 14 pt above, 16 at the sides, 8 below.
    row().key("connect-header").w_full().pt(14.0).px(16.0).pb(8.0).child(lead).children(remote).child(close.mr(-2.0))
}

#[inline(never)]
fn build_picker_header(p: &Pal, close: El) -> El {
    let copy = col().grow(1.0).shrink().gap(2.0)
        .child(text(opencode_i18n::t!("dialog.provider.title")).font(TITLE).color(p.text))
        .child(text(opencode_i18n::t!("dialog.provider.description")).font(DESCRIPTION).color(p.muted));
    build_header_row(copy, None, close)
}

#[inline(never)]
fn build_provider_header(p: &Pal, crumbs: Vec<El>, remote: Option<El>, close: El) -> El {
    let mut nav = row()
        .role("navigation").label_static(opencode_i18n::t!("provider.connect.breadcrumb.label"))
        .grow(1.0).shrink().min_w(0.0).gap(4.0).center_y();
    for (at, crumb) in crumbs.into_iter().enumerate() {
        if at > 0 {
            nav = nav.child(icon(&ic::CHEVRON_RIGHT, 16.0).mirror_in_rtl().color(p.icon_muted));
        }
        nav = nav.child(crumb);
    }
    build_header_row(nav, remote, close)
}
/// The searchable list (`ProviderPicker`).
fn picker<H: ConnectHost + 'static>(s: &H, open: &Open, p: &Pal) -> El {
    let field = TextInput::new(&open.search)
        .placeholder(opencode_i18n::t!("common.search.placeholder"))
        .label(opencode_i18n::t!("dialog.provider.search.placeholder"))
        .spellcheck(s.spellcheck())
        .leading_icon(&ic::MAGNIFYING_GLASS)
        .width(None)
        .height(32.0)
        .plain()
        .selection_style(p.field_selection)
        .on_edit_opt(|s: &mut H| s.connect_mut().search_mut())
        .on_change(|s: &mut H, tx: &mut Tx| clear_active(s, tx))
        .on_key(|s: &mut H, ev, tx| crate::key(s, ev, tx))
        .build(&kit(p))
        .key("connect-search");
    let groups = groups(s);
    let sections: Vec<El> = groups
        .into_iter()
        .map(|(title, rows)| {
            let row_els: Vec<El> = rows
                .iter()
                .map(|r| provider_row::<H>(p, r, open.active.as_deref() == Some(r.id.as_str())))
                .collect();
            build_group_section(p, title, row_els)
        })
        .collect();
    // A group has no search field, so the list itself takes the keys (`ProviderPicker`, `opencode#70138`).
    if open.dialog.group.is_some() {
        return build_focus_host(title(s), build_picker_frame(p, None, sections));
    }
    build_picker_frame(p, Some(field), sections)
}

#[inline(never)]
fn build_group_section(p: &Pal, title: &'static str, rows: Vec<El>) -> El {
    col()
        .key(format!("connect-group-{title}"))
        .w_full()
        .gap(2.0)
        .children((!title.is_empty()).then(|| el().px(8.0).pt(10.0).pb(2.0).child(text(title).font(ui_dialog::COMPACT_SECTION_STYLE).color(p.faint))))
        .children(rows)
}

#[inline(never)]
fn build_picker_frame(p: &Pal, field: Option<El>, sections: Vec<El>) -> El {
    // The hairline reaches across the body's 8 pt padding (`dialog.tsx:266,328`: `px-2 pb-2`, `after:!-mx-2`).
    let search = field.map(|field| {
        col()
            .key("connect-search-row")
            .w_full()
            .gap(6.0)
            .child(field)
            .child(rune::hairline(p.border).key("connect-search-rule").mx(-8.0))
    });
    let mut list = col().key("connect-groups").w_full().gap(2.0).pb(32.0);
    if sections.is_empty() {
        list = list.child(row().key("connect-empty").w_full().h(96.0).center().child(text(opencode_i18n::t!("dialog.provider.empty")).font(BODY).color(p.muted)));
    } else {
        list = list.children(sections);
    }
    col()
        .key("connect-picker")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .px(8.0)
        .pb(8.0)
        .gap(2.0)
        .children(search)
        // No bar, as Desktop hides it (`[scrollbar-width:none]`, `providers/connect/dialog.tsx:338`).
        .child(opencode_ui::scroller::scroller("connect-list").hidden(col().w_full().shrink().min_h(0.0).clip_fade(0.0, 0.0, 0.0, 40.0), list))
}

fn provider_row<H: ConnectHost + 'static>(p: &Pal, r: &Row, active: bool) -> El {
    let base = build_provider_row_shell(p, r, active);
    if r.disabled {
        return base;
    }
    let (id, hover_id, focus_id) = (r.id.clone(), r.id.clone(), r.id.clone());
    base.on_hover_change(move |s: &mut H, inside, tx: &mut Tx| set_active(s, &hover_id, inside, tx))
        .on_focus_change(move |s: &mut H, focused, tx: &mut Tx| set_active(s, &focus_id, focused, tx))
        .on_press(move |s: &mut H, tx: &mut Tx| pick(s, &id, tx))
}

#[inline(never)]
fn build_provider_row_shell(p: &Pal, r: &Row, active: bool) -> El {
    let ink = if r.disabled { p.faint } else { p.text };
    let mut e = row()
        .key(format!("provider-{}", r.id))
        .role("button")
        .label(r.name.clone())
        .w_full()
        .min_h(32.0)
        .py(6.0)
        .pl(8.0)
        .pr(6.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .focus_inset(p)
        .fill(if active { p.hover } else { Color::TRANSPARENT })
        .transition(Transition::none())
        .child(ui::provider_mark(&r.id, p.icon).opacity(if r.disabled { 0.5 } else { 1.0 }))
        .child(text(r.name.clone()).font(BODY).color(ink).shrink().min_w(0.0).truncate());
    if r.disabled {
        return e.child(text(opencode_i18n::t!("dialog.provider.environmentOnly")).font(BODY).color(p.faint).shrink().truncate());
    }
    if let Some(account) = &r.account {
        e = e.child(ui::badge(p, account.clone()).shrink().min_w(0.0));
    } else if let Some(note) = provider_note(&r.id) {
        e = e.child(text(note).key("provider-note").font(BODY).color(p.muted).shrink().min_w(0.0).truncate());
    }
    if r.needs_sign_in {
        e = e
            .child(spacer())
            .child(text(opencode_i18n::t!("dialog.provider.needsSignIn")).key("provider-status").font(BODY).color(p.warning).pr(4.0));
    }
    e
}
