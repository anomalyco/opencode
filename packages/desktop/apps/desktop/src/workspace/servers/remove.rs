//! Remove server's confirmation. Official removes a server from its row menu at once
//! (`packages/app/src/servers/registry/row-menu.tsx`); design asks first here (Victor, #gooey,
//! Dec 10), so the menus' Remove… opens this dialog, and only its Remove takes the server out.

use opencode_i18n::t;
use opencode_ui::dialog::TITLE;
use opencode_ui::widgets::{BODY, DialogKind, DialogSize, Fit, button, danger_surface, dialog_card, dialog_window, sized_modal};
use rune::{Cx, El, Tx, col, row, spacer, text};
use rune_kit::ButtonVariant;

use crate::App;
use crate::palette::{Pal, kit};

pub const OVERLAY_ID: &str = "dialog.server_remove";

#[derive(Default)]
pub enum State {
    #[default]
    Closed,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    Loading,
    Confirming { url: String, label: String },
}

pub enum Event {
    Asked { url: String, label: String },
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    Cancelled,
    Confirmed,
}

enum Effect {
    Opened,
    Closed,
    Remove(String),
}

pub(crate) static REMOVE: opencode_kernel::Slot<State> = opencode_kernel::Slot::new();

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(crate) fn is_open_direct(s: &App) -> bool {
    !matches!(s.kernel.slots.get(&REMOVE), State::Closed)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
fn is_open_direct_untracked(s: &App) -> bool {
    s.kernel.slots.try_untracked(&REMOVE).is_some_and(|st| !matches!(st, State::Closed))
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(crate) fn is_confirming(s: &App) -> bool {
    matches!(s.kernel.slots.get(&REMOVE), State::Confirming { .. })
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(crate) fn is_confirming_untracked(s: &App) -> bool {
    s.kernel.slots.try_untracked(&REMOVE).is_some_and(|st| matches!(st, State::Confirming { .. }))
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn set_loading(s: &mut App) {
    if !is_confirming_untracked(s) {
        *s.kernel.slots.get_mut(&REMOVE) = State::Loading;
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn clear_loading(s: &mut App) {
    if matches!(s.kernel.slots.try_untracked(&REMOVE), Some(State::Loading)) {
        *s.kernel.slots.get_mut(&REMOVE) = State::Closed;
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn saved_server_matches(url: &str, key: &opencode_kit::servers::ServerKey, label: &str) -> bool {
    super::key_for_url(url) == *key && super::find(url, super::Server::label).as_deref() == Some(label)
}

fn step(state: &mut State, event: Event) -> Vec<Effect> {
    match (std::mem::take(state), event) {
        (State::Closed, Event::Asked { url, label }) => {
            *state = State::Confirming { url, label };
            vec![Effect::Opened]
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        (State::Loading, Event::Asked { url, label }) => {
            *state = State::Confirming { url, label };
            vec![]
        }
        (State::Confirming { .. }, Event::Asked { url, label }) => {
            *state = State::Confirming { url, label };
            vec![]
        }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (State::Confirming { .. }, Event::Cancelled) => vec![Effect::Closed],
        (State::Confirming { url, .. }, Event::Confirmed) => vec![Effect::Closed, Effect::Remove(url)],
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (State::Closed, Event::Cancelled | Event::Confirmed) => vec![],
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        (State::Closed, Event::Confirmed) => vec![],
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        (State::Loading, Event::Confirmed) => {
            *state = State::Loading;
            vec![]
        }
    }
}

pub fn dispatch(s: &mut App, event: Event, tx: &mut Tx) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    match event {
        Event::Asked { url, label } => {
            let key = super::key_for_url(&url);
            crate::connect::split::servers::ask_remove(s, url, label, key, tx);
        }
        Event::Confirmed => {
            if is_confirming_untracked(s) {
                crate::connect::split::servers::confirm_remove(s, tx);
            }
        }
    }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { dispatch_impl(s, event, tx); }
}

pub(crate) fn dispatch_impl(s: &mut App, event: Event, tx: &mut Tx) {
    let effects = step(s.kernel.slots.get_mut(&REMOVE), event);
    for effect in effects {
        tx.instant();
        match effect {
            Effect::Opened => {
                let return_focus = tx.focused().map(str::to_owned);
                opencode_kernel::AppOverlays::on_overlay_opened(s, OVERLAY_ID, return_focus);
            }
            Effect::Closed => opencode_kernel::AppOverlays::on_overlay_closed(s, OVERLAY_ID),
            Effect::Remove(url) => {
                let key = super::key_for_url(&url);
                super::remove_offering(s, &url);
                s.remove_server_tabs_everywhere(&key, tx);
                super::dialog::sync(s, tx);
            }
        }
    }
}

impl App {
    /// Closes orphaned tabs for deleted/replaced server `key` in this window and every other open
    /// live window (including main windows when triggered from the popped-out Settings window).
    pub(crate) fn remove_server_tabs_everywhere(&mut self, key: &opencode_kit::servers::ServerKey, tx: &mut Tx) {
        self.remove_server_tabs(key, tx);
        crate::launch::saved_list::forget(key);
        crate::windows::sync_server_removed(&self.window.id, key);
    }

    /// Closes every open tab belonging to removed or replaced server `key`, leaves any route or
    /// preview on `key` for the next visible tab (or Home), and switches checkout to the first
    /// visible server (mirroring `App::leave_hidden_server` in `shell/tabs/actions.rs`).
    pub(crate) fn remove_server_tabs(&mut self, key: &opencode_kit::servers::ServerKey, tx: &mut Tx) {
        crate::surfaces::split::cancel_for_server(self, key);
        if self.previewed_tab().and_then(|uid| self.tab(uid)).is_some_and(|t| t.server == *key) {
            self.clear_preview(tx);
        }
        let on_removed_draft = match &*self.route {
            crate::Route::Draft(id) => self.tabs.iter().any(|t| t.is_draft() && t.id == *id && t.server == *key),
            _ => false,
        };
        let on_removed = on_removed_draft
            || matches!(&*self.route, crate::Route::Session { server, .. } if server == key);
        let removed_indices: Vec<usize> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| t.server == *key)
            .map(|(i, _)| i)
            .collect();
        let removed_uids: Vec<String> = removed_indices.iter().map(|&i| self.tabs[i].uid()).collect();
        if self
            .gestures
            .home_return_tab
            .as_deref()
            .is_some_and(|uid| removed_uids.iter().any(|r| r == uid))
        {
            *self.gestures.home_return_tab = None;
        }
        let mut closed_sessions = Vec::new();
        let mut removed_drafts = Vec::new();
        for i in removed_indices.into_iter().rev() {
            let tab = self.tabs.remove(i);
            match tab.kind {
                crate::tabs::TabKind::Session => closed_sessions.push(tab.into_server_id()),
                crate::tabs::TabKind::Draft => {
                    self.kernel.slots.get_mut(&crate::restore::RESTORE).clear_draft_memory(&tab.id);
                    self.kernel
                        .slots
                        .get_mut(&crate::add_menu::ADD_MENU)
                        .park(tab.id.clone(), session_view::composer::mode::Mode::Normal);
                    removed_drafts.push(tab.into_id());
                }
            }
        }
        if on_removed_draft {
            self.drop_shown_draft();
        }
        if !removed_uids.is_empty() || on_removed {
            self.sync_history();
            self.nav.forget(|p| match &p.route {
                crate::Route::Session { server, .. } => server == key,
                crate::Route::Draft(id) => removed_drafts.iter().any(|d| d == id),
                crate::Route::Home | crate::Route::Automations => false,
            });
        }
        if on_removed {
            let next = self
                .gestures
                .home_return_tab
                .as_deref()
                .and_then(|uid| self.tabs.iter().find(|t| t.uid() == uid && self.tab_visible(t)).map(crate::tabs::Tab::uid))
                .or_else(|| self.tabs.iter().rev().find(|t| self.tab_visible(t)).map(crate::tabs::Tab::uid));
            match next {
                Some(uid) => self.select_tab(&uid, tx),
                None => self.go_home(tx),
            }
        }
        for (server, id) in closed_sessions {
            crate::shell::memory_reclaim::on_tab_closed(self, &server, &id, on_removed, tx);
            let still_open = self.tabs.iter().any(|t| !t.is_draft() && t.server == server && t.id == id)
                || matches!(&*self.route, crate::Route::Session { server: rsrv, id: rid } if *rsrv == server && rid == &id);
            if !still_open {
                self.hibernate_browser_tabs_for_session(&server, &id);
            }
        }
        if !removed_uids.is_empty() {
            self.save_tabs();
        }
        let _ = super::snap::prune_closed_for_server(self, key);
        let next_visible = crate::servers::registry::visible(self)
            .iter()
            .map(crate::servers::registry::Entry::key)
            .find(|k| k != key);
        if let Some(ref next_key) = next_visible {
            if self
                .kernel
                .slots
                .try_untracked(&crate::settings::SETTINGS_PAGES)
                .is_some_and(|sp| sp.server.key == *key)
            {
                self.kernel.slots.get_mut(&crate::settings::SETTINGS_PAGES).server.key = next_key.clone();
            }
            if crate::projects::home::server(self) == *key {
                crate::projects::home::focus(self, next_key);
            }
            if *crate::servers::runtime::active(self) == *key {
                crate::servers::runtime::switch(self, next_key);
            }
        }
        let old_base = if self.checkout.slot.active == *key {
            self.checkout.slot.meta.base.clone()
        } else {
            self.checkout
                .slot
                .parked
                .iter()
                .find(|(k, ..)| k == key)
                .map(|(_, meta, _)| meta.base.clone())
                .or_else(|| {
                    super::runtime::listed()
                        .into_iter()
                        .find(|l| l.key == *key)
                        .map(|l| l.server.base)
                })
                .or_else(|| {
                    (!key.is_sidecar()
                        && (key.as_str().starts_with("http://")
                            || key.as_str().starts_with("https://")
                            || key.as_str().starts_with("p2p://")))
                        .then(|| key.as_str().to_owned())
                })
                .unwrap_or_default()
        };
        if rune::Tracked::untracked(&self.location).has_server(key)
            && self.location.forget_server(key)
        {
            opencode_kernel::AppOverlays::on_overlay_closed(self, crate::view::move_recovery::OVERLAY_ID);
            crate::view::move_recovery::on_move_closed(self, Some(tx));
        }
        if rune::Tracked::untracked(&self.sidebar_inbox.branches).has_server(key) {
            self.sidebar_inbox.branches.forget_server(key);
        }
        for (_, _, half) in &mut self.checkout.slot.parked {
            if rune::Tracked::untracked(&half.branches).has_server(key) {
                half.branches.forget_server(key);
            }
        }
        self.forget_server_state(key, &old_base, true, tx);
    }
}

/// Remove… on a saved server's menu: asks before `url` goes.
pub fn ask(s: &mut App, url: &str, tx: &mut Tx) {
    let Some(label) = super::find(url, super::Server::label) else { return };
    dispatch(s, Event::Asked { url: url.to_owned(), label }, tx);
}

pub fn cancel(s: &mut App, tx: &mut Tx) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let was_open = is_open_direct_untracked(s);
        if was_open { *s.kernel.slots.get_mut(&REMOVE) = State::Closed; }
        let cleared = crate::connect::split::servers::cancel_remove(s);
        if cleared || was_open {
            tx.instant();
            opencode_kernel::AppOverlays::on_overlay_closed(s, OVERLAY_ID);
        }
    }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { dispatch_impl(s, Event::Cancelled, tx); }
}

pub fn view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { crate::connect::split::servers::render_remove_view(s, p, cx) }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { view_impl(s, p, cx) }
}

pub(crate) fn view_impl(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let State::Confirming { label, .. } = s.kernel.slots.get(&REMOVE) else { return vec![] };
    let k = &kit(p);
    let title = t!("rune.server.remove.title", server = label);
    let keep = button(t!("common.cancel"), ButtonVariant::Ghost)
        .on_press(|s: &mut App, tx: &mut Tx| {
            cancel(s, tx);
            tx.animated();
        })
        .build(k)
        .key("server-remove-cancel")
        .autofocus();
    let remove = button(t!("dialog.provider.accounts.remove"), ButtonVariant::Danger)
        .on_press(|s: &mut App, tx: &mut Tx| {
            dispatch(s, Event::Confirmed, tx);
            tx.animated();
        })
        .build(k)
        .key("server-remove-confirm");
    let card = dialog_card(p, DialogKind::Form)
        .key("server-remove-card")
        .role("alertdialog")
        .label(title.clone())
        .described_by("server-remove-desc")
        .clip_soft(0.0)
        .modal_tx(true, |s: &mut App, tx: &mut Tx| {
            cancel(s, tx);
            tx.animated();
        })
        .child(
            col()
                .key("server-remove-header")
                .w_full()
                .padding(16.0)
                .gap(4.0)
                .child(text(title).font(TITLE).color(p.text).wrap().w_full())
                .child(text(t!("rune.server.remove.description")).key("server-remove-desc").font(BODY).color(p.muted).wrap().w_full()),
        )
        .child(row().key("server-remove-footer").w_full().padding(16.0).gap(8.0).child(spacer()).child(keep).child(danger_surface(p, remove)));
    sized_modal("server-remove-dialog", p, DialogSize::Normal, Fit::Content, dialog_window(cx, s.effective_zoom()), card)
}
