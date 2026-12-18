//! Console workspace grouping, OpenCode account switcher header, and header popover state
//! machine for the model picker (`packages/app/src/providers/models/picker-header.tsx`,
//! `picker-sections.ts`, `providers/catalog/console.ts`, `opencode#66848`, `opencode#66849`).

use std::collections::HashSet;

use opencode_ui::focus::FocusExt as _;
use opencode_ui::palette::Pal;
use opencode_ui::popover::{self as pop, MENU, cycle};
use rune::{Align, El, EscapeBand, Key, KeyEvent, Side, Transition, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;
use rustc_hash::FxHashMap;

use super::go_meter::{self, GoUsage};
use super::{Item, PickerHost, Pickers};

/// Console integration id (`CONSOLE_INTEGRATION` in `dialog-machine.ts`).
pub const CONSOLE_INTEGRATION: &str = "opencode";
const ACCOUNT_MAX_W: f32 = 220.0;

/// Whether a model picker section heads the Console workspace's OpenCode group (`Lead`) or
/// follows inside it (`Sub`) (`picker-sections.ts:38-43`, `opencode#66848`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceRole {
    Lead,
    Sub,
}

/// One OpenCode OAuth sign-in account shown in the model picker's account menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceAccount {
    pub id: String,
    pub label: String,
}

/// Data the host supplies for the OpenCode group's header in the model picker.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkspaceHeaderInfo {
    /// The active Console connection's label, shown when it isn't an OAuth sign-in.
    pub workspace: String,
    /// OAuth sign-in accounts, the active one first; empty when an API key is active or none exist.
    pub accounts: Vec<WorkspaceAccount>,
    /// Whether the workspace has OpenCode Go (`opencode-go` in the Console group).
    pub has_go: bool,
    /// OpenCode Go allowance windows when subscribed to Go in this workspace (`opencode#66849`).
    pub go_usage: Option<GoUsage>,
}

/// The OpenCode integration's providers (`opencode`, `opencode-go` and the workspace's own).
#[derive(Clone, Debug)]
pub struct ConsoleGroup {
    pub provider_ids: HashSet<String>,
}

impl ConsoleGroup {
    pub fn has_go(&self) -> bool {
        self.provider_ids.contains("opencode-go")
    }
}

/// Finds the OpenCode integration's providers by id in `Pickers::provider_integrations`. A
/// provider's name is Console's display value (`<workspace> / OpenCode` today): it is shown as
/// sent and never read to decide anything.
pub fn console_provider_group(pk: &Pickers) -> Option<ConsoleGroup> {
    let cat = &*pk.catalog;
    let is_console = |id: &str| {
        cat.provider_integrations.get(id).map(String::as_str) == Some(CONSOLE_INTEGRATION)
    };
    if !cat.providers.contains_key(CONSOLE_INTEGRATION) || !is_console(CONSOLE_INTEGRATION) {
        return None;
    }
    let provider_ids = cat
        .providers
        .keys()
        .filter(|id| is_console(id))
        .cloned()
        .collect();
    Some(ConsoleGroup { provider_ids })
}

/// Rank of a Console workspace provider within the OpenCode group (`picker-sections.ts:47-54`):
/// `opencode` (0), then `opencode-go` (1), then the workspace's other providers (2).
pub(super) fn workspace_provider_rank(provider_id: &str) -> usize {
    match provider_id {
        "opencode" => 0,
        "opencode-go" => 1,
        _ => 2,
    }
}

/// Explicit state machine for popovers opened from the model picker's OpenCode header.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum HeaderMenu {
    #[default]
    Closed,
    Accounts {
        active: Option<usize>,
    },
    GoUsage {
        active: Option<usize>,
    },
}

pub enum HeaderMenuEvent {
    ToggleAccounts,
    ToggleGo,
    Close,
}

impl HeaderMenu {
    pub fn is_open(&self) -> bool {
        !matches!(self, Self::Closed)
    }

    pub fn close(&mut self) {
        *self = Self::Closed;
    }

    pub fn hover(&mut self, index: usize) {
        match self {
            Self::Accounts { active } | Self::GoUsage { active } => *active = Some(index),
            Self::Closed => {}
        }
    }
}

#[inline(never)]
fn dispatch_header_menu_inner(pk: &mut Pickers, event: HeaderMenuEvent, tx: &mut Tx) {
    let next = match (&pk.header_menu, event) {
        (HeaderMenu::Accounts { .. }, HeaderMenuEvent::ToggleAccounts) => HeaderMenu::Closed,
        (_, HeaderMenuEvent::ToggleAccounts) => HeaderMenu::Accounts { active: None },
        (HeaderMenu::GoUsage { .. }, HeaderMenuEvent::ToggleGo) => HeaderMenu::Closed,
        (_, HeaderMenuEvent::ToggleGo) => HeaderMenu::GoUsage { active: None },
        (_, HeaderMenuEvent::Close) => HeaderMenu::Closed,
    };
    let opened = next.is_open();
    pk.header_menu = next;
    if opened {
        pk.hover = super::hover::Hover::fresh();
    } else if !tx.by_keys() {
        // Closing after a pointer interaction returns typing focus to the model search field
        // (`select-dialog.tsx:1057-1065`).
        pk.search.focused = true;
    }
}

pub(super) fn dispatch_header_menu<S: PickerHost>(s: &mut S, event: HeaderMenuEvent, tx: &mut Tx) {
    dispatch_header_menu_inner(s.pickers_mut(), event, tx);
}

/// Accounts sorted alphabetically by `(label, id)` so rows stay put when the server moves the
/// active account first (`picker-header.tsx:74-76`).
fn sorted_accounts(accounts: &[WorkspaceAccount]) -> Vec<WorkspaceAccount> {
    let mut out = accounts.to_vec();
    out.sort_unstable_by(|a, b| {
        rune::text::compare_names(&a.label, &b.label).then_with(|| a.id.cmp(&b.id))
    });
    out
}

/// Whether the lead workspace section suppresses its own provider sub-heading line
/// (`select-dialog.tsx:1299-1305`): `opencode` and `opencode-go` sit directly under the group header.
pub(super) fn shows_sub_line(item: &Item) -> bool {
    item.workspace == Some(WorkspaceRole::Lead)
        && !matches!(item.group.as_str(), "opencode" | "opencode-go")
}

/// Height of the lead workspace header content (`20` for single line, `44` with a sub-line).
pub(super) fn lead_header_height(item: &Item) -> f32 {
    if shows_sub_line(item) { 44.0 } else { 20.0 }
}

#[inline(never)]
fn account_trigger_face(p: &Pal, active_label: &str, has_go: bool, accounts_open: bool) -> El {
    let provider_name = opencode_i18n::t!("provider.connect.opencode.name");
    let aria = opencode_i18n::t!(
        "dialog.model.account.title",
        provider = provider_name,
        account = active_label
    );
    row()
        .key("model-dialog-account")
        .role("button")
        .label(aria)
        .h(20.0)
        .max_w(ACCOUNT_MAX_W)
        .pl(4.0)
        .pr(2.0)
        .gap(4.0)
        .center_y()
        .radius(4.0)
        .shrink()
        .min_w(0.0)
        .focusable(true)
        .focus_inset(p)
        .fill(if accounts_open {
            p.hover
        } else {
            rune::Color::TRANSPARENT
        })
        .hover(p.hover)
        .press(p.pressed)
        .transition(Transition::none())
        .child(
            text(active_label.to_owned())
                .font(pop::HEADER)
                .color(p.text)
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
        .children(has_go.then(|| plan_badge(p)))
        .child(icon(&ic::CHEVRON_DOWN, 14.0).color(p.icon_muted))
}

#[inline(never)]
fn static_account_face(p: &Pal, info: &WorkspaceHeaderInfo) -> El {
    row()
        .key("model-dialog-account")
        .h(20.0)
        .max_w(ACCOUNT_MAX_W)
        .pl(4.0)
        .pr(2.0)
        .gap(4.0)
        .center_y()
        .shrink()
        .min_w(0.0)
        .child(
            text(info.workspace.clone())
                .font(pop::HEADER)
                .color(p.text)
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
        .children(info.has_go.then(|| plan_badge(p)))
}

#[inline(never)]
fn lead_header_frame(p: &Pal, account_el: El, go_el: Option<El>, item: &Item) -> El {
    let provider_name = opencode_i18n::t!("provider.connect.opencode.name");
    let top_line = row()
        .key("model-dialog-header-line")
        .w_full()
        .h(20.0)
        .gap(6.0)
        .center_y()
        .child(
            text(provider_name.to_owned())
                .font(pop::HEADER)
                .color(p.faint),
        )
        .child(account_el)
        .child(el().grow(1.0).min_w(0.0))
        .children(go_el);
    if !shows_sub_line(item) {
        return top_line;
    }
    let heading = if item.heading.is_empty() {
        item.group.as_str()
    } else {
        item.heading.as_str()
    };
    let sub_line = row()
        .key("model-dialog-header-sub")
        .w_full()
        .h(18.0)
        .gap(6.0)
        .center_y()
        .child(
            text(heading.to_owned())
                .font(pop::HEADER)
                .color(p.faint)
                .shrink()
                .truncate(),
        );
    col()
        .key("model-dialog-header-label")
        .w_full()
        .gap(6.0)
        .child(top_line)
        .child(sub_line)
}

/// The OpenCode group's header in the model picker (`WorkspaceHeader`, `picker-header.tsx`,
/// `select-dialog.tsx:1278-1325`).
pub(super) fn lead_header<S: PickerHost>(
    s: &S,
    p: &Pal,
    info: &WorkspaceHeaderInfo,
    item: &Item,
    first_row_key: Option<String>,
) -> El {
    let accounts_open = matches!(s.pickers().header_menu, HeaderMenu::Accounts { .. });
    let go_open = matches!(s.pickers().header_menu, HeaderMenu::GoUsage { .. });
    let account_el = match info.accounts.first() {
        Some(active) => {
            let mut btn = account_trigger_face(p, &active.label, info.has_go, accounts_open)
                .on_press(|s: &mut S, tx: &mut Tx| {
                    tx.instant();
                    dispatch_header_menu(s, HeaderMenuEvent::ToggleAccounts, tx);
                });
            if let Some(scroll_key) = first_row_key.clone() {
                btn = btn.on_focus_change(move |_: &mut S, focused: bool, tx: &mut Tx| {
                    if focused && tx.focus_visible() {
                        tx.scroll_into_view_in("picker-scroll", scroll_key.clone());
                    }
                    tx.live_only();
                });
            }
            if let HeaderMenu::Accounts { active: lit } = s.pickers().header_menu {
                let scrim = opencode_ui::popover::scrim::<S>(
                    s.knobs(),
                    "model-account-scrim",
                    |s: &mut S, tx: &mut Tx| {
                        dispatch_header_menu(s, HeaderMenuEvent::Close, tx);
                    },
                )
                .a11y_hidden();
                let surface = account_menu_surface::<S>(p, info, lit)
                    .escape_band(EscapeBand::POPOVER)
                    .on_escape(|s: &mut S, tx: &mut Tx| {
                        tx.instant();
                        dispatch_header_menu(s, HeaderMenuEvent::Close, tx);
                        if tx.focused() != Some("picker-search") {
                            tx.return_focus("model-dialog-account", tx.focus_visible());
                        }
                    });
                let placed = pop::place(
                    s.knobs(),
                    surface,
                    "model-dialog-account",
                    Side::Bottom,
                    Align::Start,
                    6.0,
                );
                btn = btn
                    .portal(opencode_ui::portal::POPOVERS, scrim)
                    .portal(opencode_ui::portal::POPOVERS, placed);
            }
            btn
        }
        None => static_account_face(p, info),
    };
    let now_ms = s.picker_now_ms();
    let go_el = info.go_usage.as_ref().map(|go| {
        let mut trigger = go_meter::trigger::<S>(p, go, now_ms, go_open, first_row_key);
        if let HeaderMenu::GoUsage { active: lit } = s.pickers().header_menu {
            let scrim = opencode_ui::popover::scrim::<S>(
                s.knobs(),
                "go-meter-scrim",
                |s: &mut S, tx: &mut Tx| {
                    dispatch_header_menu(s, HeaderMenuEvent::Close, tx);
                },
            )
            .a11y_hidden();
            let surface = go_meter::popover::<S>(p, go, now_ms, lit == Some(0))
                .escape_band(EscapeBand::POPOVER)
                .on_escape(|s: &mut S, tx: &mut Tx| {
                    tx.instant();
                    dispatch_header_menu(s, HeaderMenuEvent::Close, tx);
                    if tx.focused() != Some("picker-search") {
                        tx.return_focus("go-meter-trigger", tx.focus_visible());
                    }
                });
            let placed = pop::place(
                s.knobs(),
                surface,
                "go-meter-trigger",
                Side::Bottom,
                Align::End,
                6.0,
            );
            trigger = trigger
                .portal(opencode_ui::portal::POPOVERS, scrim)
                .portal(opencode_ui::portal::POPOVERS, placed);
        }
        row()
            .key("go-meter-wrap")
            .pl(8.0)
            .shrink()
            .min_w(0.0)
            .child(trigger)
    });
    lead_header_frame(p, account_el, go_el, item)
}

fn plan_badge(p: &Pal) -> El {
    row()
        .key("plan-go-wrap")
        .px(2.0)
        .child(pop::badge(p, opencode_i18n::t!("dialog.model.plan.go")))
}

#[inline(never)]
fn account_menu_body_head(p: &Pal) -> El {
    col()
        .key("account-menu-body")
        .w_full()
        .py(MENU.inset)
        .child(
            row()
                .key("account-group-label")
                .h(20.0)
                .w_full()
                .px(12.0)
                .center_y()
                .child(
                    text(opencode_i18n::t!("settings.providers.account.group").to_owned())
                        .font(pop::HEADER)
                        .color(p.faint),
                ),
        )
}

#[inline(never)]
fn account_item_opt(
    p: &Pal,
    account: &WorkspaceAccount,
    is_active: bool,
    lit: bool,
    has_go: bool,
) -> pop::Opt {
    let mut opt = pop::Opt::new(format!("account-{}", account.id), account.label.clone())
        .role("menuitemradio")
        .checked(is_active)
        .active(lit);
    if has_go && is_active {
        opt = opt.after(pop::badge(p, opencode_i18n::t!("dialog.model.plan.go")));
    }
    opt
}

#[inline(never)]
fn finish_account_menu(p: &Pal, surface: El, body: El, add_row: El, manage_row: El) -> El {
    let body = body
        .child(
            el().key("account-sep")
                .w_full()
                .py(4.0)
                .px(4.0)
                .child(pop::divider(p, "rule")),
        )
        .child(add_row)
        .child(manage_row);
    surface.min_w(180.0).px(MENU.inset).child(body)
}

fn account_menu_surface<S: PickerHost>(
    p: &Pal,
    info: &WorkspaceHeaderInfo,
    active: Option<usize>,
) -> El {
    let current_id = info.accounts.first().map(|a| a.id.as_str()).unwrap_or("");
    let sorted = sorted_accounts(&info.accounts);
    let count = sorted.len();
    let mut body = account_menu_body_head(p);
    for (idx, account) in sorted.into_iter().enumerate() {
        let is_active = account.id == current_id;
        let opt = account_item_opt(p, &account, is_active, active == Some(idx), info.has_go);
        let WorkspaceAccount { id, label } = account;
        body = body.child(pop::option::<S>(
            p,
            MENU,
            opt,
            move |s: &mut S| s.pickers_mut().header_menu.hover(idx),
            move |s: &mut S, tx: &mut Tx| {
                tx.instant();
                dispatch_header_menu(s, HeaderMenuEvent::Close, tx);
                if !is_active {
                    s.picker_activate_account(&id, &label, tx);
                }
            },
        ));
    }
    let add_row = pop::option::<S>(
        p,
        MENU,
        pop::Opt::new(
            "account-add",
            opencode_i18n::t!("settings.providers.account.add"),
        )
        .active(active == Some(count)),
        move |s: &mut S| s.pickers_mut().header_menu.hover(count),
        |s: &mut S, tx: &mut Tx| {
            tx.instant();
            s.pickers_mut().header_menu.close();
            s.picker_connect_opencode(false, tx);
        },
    );
    let manage_row = pop::option::<S>(
        p,
        MENU,
        pop::Opt::new(
            "account-manage",
            opencode_i18n::t!("dialog.model.account.manage"),
        )
        .active(active == Some(count + 1)),
        move |s: &mut S| s.pickers_mut().header_menu.hover(count + 1),
        |s: &mut S, tx: &mut Tx| {
            tx.instant();
            s.pickers_mut().header_menu.close();
            s.picker_connect_opencode(true, tx);
        },
    );
    let surface = pop::surface::<S>(
        p,
        MENU,
        "model-account-menu",
        opencode_i18n::t!("settings.providers.account.group"),
    );
    finish_account_menu(p, surface, body, add_row, manage_row)
}

#[inline(never)]
fn step_header_menu_arrow(menu: &mut HeaderMenu, accounts_len: usize, step: i64) {
    match *menu {
        HeaderMenu::Accounts { active } => {
            let count = accounts_len + 2;
            if count > 0 {
                *menu = HeaderMenu::Accounts {
                    active: Some(cycle(count, active, step)),
                };
            }
        }
        HeaderMenu::GoUsage { .. } => {
            *menu = HeaderMenu::GoUsage { active: Some(0) };
        }
        HeaderMenu::Closed => {}
    }
}

mod ops {
    use rune::Tx;

    use super::{PickerHost, Pickers, WorkspaceHeaderInfo};

    pub(super) trait WorkspaceMenuOps: 'static {
        fn pickers(&self) -> &Pickers;
        fn pickers_mut(&mut self) -> &mut Pickers;
        fn picker_workspace_header(&self) -> Option<WorkspaceHeaderInfo>;
        fn picker_view_usage(&mut self, tx: &mut Tx);
        fn picker_activate_account(&mut self, account_id: &str, label: &str, tx: &mut Tx);
        fn picker_connect_opencode(&mut self, accounts: bool, tx: &mut Tx);
    }

    const _: Option<&dyn WorkspaceMenuOps> = None;

    impl<S: PickerHost> WorkspaceMenuOps for S {
        fn pickers(&self) -> &Pickers {
            <S as PickerHost>::pickers(self)
        }

        fn pickers_mut(&mut self) -> &mut Pickers {
            <S as PickerHost>::pickers_mut(self)
        }

        fn picker_workspace_header(&self) -> Option<WorkspaceHeaderInfo> {
            <S as PickerHost>::picker_workspace_header(self)
        }

        fn picker_view_usage(&mut self, tx: &mut Tx) {
            <S as PickerHost>::picker_view_usage(self, tx);
        }

        fn picker_activate_account(&mut self, account_id: &str, label: &str, tx: &mut Tx) {
            <S as PickerHost>::picker_activate_account(self, account_id, label, tx);
        }

        fn picker_connect_opencode(&mut self, accounts: bool, tx: &mut Tx) {
            <S as PickerHost>::picker_connect_opencode(self, accounts, tx);
        }
    }
}

/// Keyboard handling while an OpenCode header menu (Account switcher or Go usage popover) is open.
/// Escape closes only this menu, never the model picker underneath (`data-owns-escape=""`).
#[inline]
pub(super) fn header_menu_key<S: PickerHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    header_menu_key_inner(s, ev, tx)
}

#[inline(never)]
fn header_menu_key_inner(s: &mut dyn ops::WorkspaceMenuOps, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !s.pickers().header_menu.is_open() {
        return false;
    }
    let is_space = matches!(&ev.key, Key::Text(t) if t == " ") && ev.mods == Default::default();
    match &ev.key {
        Key::Escape => {
            dispatch_header_menu_inner(s.pickers_mut(), HeaderMenuEvent::Close, tx);
            true
        }
        Key::Down | Key::Up if ev.mods == Default::default() => {
            let step = if ev.key == Key::Down { 1 } else { -1 };
            let accounts_len = match s.pickers().header_menu {
                HeaderMenu::Accounts { .. } => {
                    s.picker_workspace_header().map_or(0, |i| i.accounts.len())
                }
                _ => 0,
            };
            step_header_menu_arrow(&mut s.pickers_mut().header_menu, accounts_len, step);
            true
        }
        Key::Enter if ev.mods == Default::default() => activate_lit_menu_item(s, tx),
        _ if is_space => activate_lit_menu_item(s, tx),
        _ => false,
    }
}

enum AccountMenuPick {
    Activate {
        id: String,
        label: String,
        changed: bool,
    },
    Connect(bool),
    None,
}

#[inline(never)]
fn resolve_account_menu_pick(info: &WorkspaceHeaderInfo, idx: usize) -> AccountMenuPick {
    let current_id = info.accounts.first().map(|a| a.id.as_str()).unwrap_or("");
    let sorted = sorted_accounts(&info.accounts);
    let count = sorted.len();
    if let Some(picked) = sorted.get(idx) {
        AccountMenuPick::Activate {
            id: picked.id.clone(),
            label: picked.label.clone(),
            changed: picked.id != current_id,
        }
    } else if idx == count {
        AccountMenuPick::Connect(false)
    } else if idx == count + 1 {
        AccountMenuPick::Connect(true)
    } else {
        AccountMenuPick::None
    }
}

#[inline(never)]
fn activate_lit_menu_item(s: &mut dyn ops::WorkspaceMenuOps, tx: &mut Tx) -> bool {
    match s.pickers().header_menu {
        HeaderMenu::Closed => false,
        HeaderMenu::GoUsage { active } => {
            if active.is_some() {
                s.pickers_mut().header_menu.close();
                s.picker_view_usage(tx);
            }
            true
        }
        HeaderMenu::Accounts { active } => {
            let Some(idx) = active else { return true };
            let Some(info) = s.picker_workspace_header() else {
                s.pickers_mut().header_menu.close();
                return true;
            };
            match resolve_account_menu_pick(&info, idx) {
                AccountMenuPick::Activate { id, label, changed } => {
                    dispatch_header_menu_inner(s.pickers_mut(), HeaderMenuEvent::Close, tx);
                    if changed {
                        s.picker_activate_account(&id, &label, tx);
                    }
                }
                AccountMenuPick::Connect(manage) => {
                    s.pickers_mut().header_menu.close();
                    s.picker_connect_opencode(manage, tx);
                }
                AccountMenuPick::None => {}
            }
            true
        }
    }
}

/// Reorders provider groups so the OpenCode integration's providers sit together at the first
/// one's position, ordered `opencode`, `opencode-go`, then the workspace's other providers, and
/// tags `workspace` (`Lead` / `Sub`) (`picker-sections.ts`, `opencode#66848`). Headings stay
/// each provider's name as sent, as the TUI's (`packages/tui/src/component/dialog-model.tsx`).
pub(super) fn apply_workspace_grouping(pk: &Pickers, items: Vec<Item>) -> Vec<Item> {
    let Some(group) = console_provider_group(pk) else {
        return items;
    };
    let mut order: Vec<String> = Vec::new();
    let mut by_group: FxHashMap<String, Vec<Item>> = FxHashMap::default();
    for it in items {
        if let Some(bucket) = by_group.get_mut(&it.group) {
            bucket.push(it);
        } else {
            let key = it.group.clone();
            order.push(key.clone());
            by_group.insert(key, vec![it]);
        }
    }
    let mut out = Vec::new();
    let mut inserted_managed = false;
    for g in &order {
        if group.provider_ids.contains(g) {
            if inserted_managed {
                continue;
            }
            inserted_managed = true;
            let mut managed_groups: Vec<(usize, String)> = order
                .iter()
                .enumerate()
                .filter(|(_, k)| group.provider_ids.contains(*k))
                .map(|(i, k)| (i, k.clone()))
                .collect();
            managed_groups.sort_unstable_by_key(|(i, k)| (workspace_provider_rank(k), *i));
            for (idx, (_, mg)) in managed_groups.into_iter().enumerate() {
                let role = if idx == 0 {
                    WorkspaceRole::Lead
                } else {
                    WorkspaceRole::Sub
                };
                if let Some(mut rows) = by_group.remove(&mg) {
                    for row in &mut rows {
                        row.workspace = Some(role);
                    }
                    out.extend(rows);
                }
            }
        } else if let Some(rows) = by_group.remove(g) {
            out.extend(rows);
        }
    }
    out
}
