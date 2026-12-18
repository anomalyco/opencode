use std::cell::Cell;

use browser_pane::PickedElement;
use opencode_feature_annotations::quote::QuoteHost as _;
use opencode_feature_annotations::quote::editor::prepare_path_search;
use opencode_ui::compact_comment::{
    self, Config, Field, FieldEffect, FieldEvent, FieldKey, Mention, dispatch_path_search, insert_mention,
    key_of, mod_only,
};
use rune::{KeyEvent, Mods, TextEdit, Tx};

use super::super::{PLUGIN, comment_describe};
use super::Overlay;
use crate::App;
use crate::panels::panel_key;

impl App {
    pub fn browser_overlay_active(&self, tab_id: u64) -> bool {
        self.workspace_panes.browser.overlay.active_for(tab_id)
    }

    pub fn browser_overlay_accent(&self, tab_id: u64) -> bool {
        self.workspace_panes.browser.host.tab(tab_id).is_some_and(|t| t.inspecting)
            || self.workspace_panes.browser.overlay.commenting_for(tab_id)
    }

    /// Opens the spotlight + floating comment editor for a picked element (`overlay-machine.ts`).
    pub fn open_browser_element_comment(&mut self, element: PickedElement) {
        let tab_id = element.tab_id;
        let backend_id = element.backend_node_id;
        let needs_describe =
            element.rect[2] <= 0.0 || element.rect[3] <= 0.0 || element.selector.starts_with("node#");
        let Some(tab) = self.workspace_panes.browser.host.tab(tab_id) else {
            return;
        };
        let url = tab.url.clone();
        if url.is_empty() || url == "about:blank" {
            return;
        }
        // Hide Chromium's blue DevTools overlay so only our dimmed spotlight + focus outline shows.
        self.workspace_panes.browser.host.highlight_node(tab_id, None);
        let draft = begin_overlay_draft(self);
        self.workspace_panes.browser.overlay.state = Overlay::Commenting {
            tab_id, url, element, draft, field: Field::default(),
            editor_h: Cell::new(0.0), editor_initial_h: Cell::new(0.0),
        };
        if needs_describe && backend_id > 0 {
            comment_describe::PendingDescribe::start(self, tab_id, backend_id);
        }
    }

    /// Opens the floating `"Add page to session"` note editor (`overlay-machine.ts` `note.opened`).
    pub fn open_browser_page_note(&mut self, tab_id: u64) {
        if matches!(&self.workspace_panes.browser.overlay.state, Overlay::Noting { tab_id: id, .. } if *id == tab_id) {
            return;
        }
        let Some((url, title, inspecting)) = self.workspace_panes.browser.host.tab(tab_id).and_then(|tab| {
            (!tab.url.is_empty() && tab.url != "about:blank" && tab.load_error.is_none())
                .then(|| (tab.url.clone(), tab.title.clone(), tab.inspecting))
        }) else {
            return;
        };
        if inspecting {
            self.workspace_panes.browser.host.toggle_inspect(tab_id);
        }
        let draft = begin_overlay_draft(self);
        self.workspace_panes.browser.overlay.state = Overlay::Noting {
            tab_id, url, title, draft, field: Field::default(),
        };
    }

    pub fn close_browser_overlay(&mut self) {
        if let Overlay::Commenting { tab_id, .. } = self.workspace_panes.browser.overlay.state {
            self.workspace_panes.browser.host.highlight_node(tab_id, None);
        }
        self.workspace_panes.browser.overlay.describe.clear();
        self.workspace_panes.browser.overlay.state = Overlay::Idle;
    }

    /// Reveals the browser tab named by a composer `NoteComment` chip (`renderer.tsx:359`).
    pub fn reveal_browser_note_href(&mut self, href: &str, tx: &mut Tx) {
        let Some(tab_id) = href.split('#').next().and_then(|s| s.parse::<u64>().ok()) else {
            return;
        };
        if self.workspace_panes.browser.host.tab(tab_id).is_none() {
            return;
        }
        let key = panel_key(PLUGIN, &tab_id.to_string());
        self.open_side_tab(&key, None, false, false, tx);
        self.workspace_panes.browser.host.focus_tab(tab_id);
    }
}

/// Polls `@file` mention searches and closes overlays whose tab disappeared or switched away.
pub fn poll(app: &mut App, tx: &mut Tx) -> bool {
    let mut changed = false;
    let active_tab = match &app.workspace_panes.browser.overlay.state {
        Overlay::Idle => None,
        Overlay::Commenting { tab_id, .. } | Overlay::Noting { tab_id, .. } => Some(*tab_id),
    };
    if let Some(tab_id) = active_tab {
        let key = panel_key(PLUGIN, &tab_id.to_string());
        let gone = app.workspace_panes.browser.host.tab(tab_id).is_none() || !app.side_tab_visible(&key);
        if gone {
            app.workspace_panes.browser.overlay.state = Overlay::Idle;
            changed = true;
        }
    }
    changed |= comment_describe::PendingDescribe::poll(app);
    if let Some((attempt, items)) = app.workspace_panes.browser.overlay.mention_fetch.take() {
        step_field(
            app,
            items.map_or(FieldEvent::Failed { attempt }, |items| FieldEvent::Loaded { attempt, items }),
            tx,
        );
        changed = true;
    }
    let timed_out = app.workspace_panes.browser.overlay.field().and_then(|f| match f.mention {
        Mention::Loading { due, .. } => Some((due, f.attempt)),
        _ => None,
    });
    if let Some((due, attempt)) = timed_out {
        if tx.clock() + 1e-9 >= due {
            step_field(app, FieldEvent::Failed { attempt }, tx);
            changed = true;
        } else {
            tx.wake_at(due);
        }
    }
    changed
}

fn begin_overlay_draft(app: &mut App) -> TextEdit {
    let mut draft = TextEdit::new("");
    draft.focused = true;
    app.composer.focused = false;
    crate::plugin_host::blur_fields(app);
    draft
}

/// Tracks held `Ctrl` / `Cmd` so the compact comment action flips live between Add and Send/Steer/Queue.
pub fn modifiers(app: &mut App, mods: Mods, tx: &mut Tx) -> bool {
    let held = mod_only(mods);
    let cfg = field_config(app);
    if app.workspace_panes.browser.overlay.field().is_none_or(|f| f.alternate == (held && cfg.alternate.is_some())) {
        return false;
    }
    step_field(app, FieldEvent::Modifier { held, config: cfg }, tx);
    tx.instant();
    true
}

fn field_config(app: &App) -> Config {
    let ov = &app.workspace_panes.browser.overlay;
    let blank = ov.draft().is_none_or(|d| d.text.trim().is_empty());
    let allow_empty = matches!(ov.state, Overlay::Commenting { .. });
    let can_send = app.can_send_comment();
    Config { alternate: Some(!can_send), submitting: false, allow_empty, blank }
}

pub(super) fn step_field(app: &mut App, event: FieldEvent, tx: &mut Tx) -> bool {
    let (effects, handled) = {
        let ov = &mut app.workspace_panes.browser.overlay;
        let f = match &mut ov.state {
            Overlay::Idle => return false,
            Overlay::Commenting { field, .. } | Overlay::Noting { field, .. } => field,
        };
        compact_comment::field_step(&mut ov.seq, f, event)
    };
    for effect in effects {
        match effect {
            FieldEffect::Search { attempt, query, due } => {
                let ps = prepare_path_search(app, &query);
                if let Some(items) = dispatch_path_search(
                    ps,
                    &mut app.workspace_panes.browser.overlay.mention_fetch,
                    attempt,
                    query,
                    due,
                    tx,
                ) {
                    step_field(app, FieldEvent::Loaded { attempt, items }, tx);
                }
            }
            FieldEffect::Insert { path, token } => {
                if let Some(draft) = app.workspace_panes.browser.overlay.draft_mut() {
                    insert_mention(draft, &path, &token);
                }
            }
            FieldEffect::Submit { alternate } => submit_overlay(app, alternate, tx),
            FieldEffect::Cancel => app.close_browser_overlay(),
        }
    }
    handled
}

fn submit_overlay(app: &mut App, send: bool, tx: &mut Tx) {
    let prev = std::mem::take(&mut app.workspace_panes.browser.overlay.state);
    let (note, from) = match prev {
        Overlay::Idle => return,
        Overlay::Commenting { tab_id, url, element, draft, .. } => {
            let live = app
                .workspace_panes
                .browser
                .host
                .tab(tab_id)
                .is_some_and(|t| t.url == url);
            let src = if draft.text.trim().is_empty() { "browser-comment-editor" } else { "browser-comment-field" };
            (comment_describe::element_note(tab_id, &url, &element, live, draft.text.trim()), src)
        }
        Overlay::Noting { tab_id, url, title, draft, .. } => {
            (comment_describe::page_note(tab_id, &url, &title, draft.text.trim()), "browser-note-field")
        }
    };
    let key = app.quotes_mut().push(note);
    if send {
        if app.send_comment(key, false, Some(from), tx).is_some() {
            app.quotes_mut().remove(key);
        }
    } else if !opencode_ui::style::touch_controls() {
        app.composer.focused = true;
        app.kernel.slots.get_mut(&crate::panels::SIDE).focus.blur();
    }
}

pub(super) fn on_edit_draft(app: &mut App) -> &mut TextEdit {
    let ov = &mut app.workspace_panes.browser.overlay;
    match &mut ov.state {
        Overlay::Commenting { draft, .. } | Overlay::Noting { draft, .. } => draft,
        Overlay::Idle => &mut ov.spare,
    }
}

pub(super) fn on_input_change(app: &mut App, tx: &mut Tx) {
    let token = app.workspace_panes.browser.overlay.draft().and_then(compact_comment::token);
    let now = tx.clock();
    step_field(app, FieldEvent::Synced { token, now }, tx);
}

pub(super) fn on_input_key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let key = key_of(ev, tx);
    if key == FieldKey::Other {
        return false;
    }
    tx.instant();
    let cfg = field_config(app);
    step_field(app, FieldEvent::Key { key, config: cfg }, tx)
}

pub(super) fn on_action_press(app: &mut App, tx: &mut Tx) {
    tx.instant();
    let cfg = field_config(app);
    step_field(app, FieldEvent::Clicked { modified: mod_only(tx.mods()), config: cfg }, tx);
}

pub(super) fn on_backdrop_press(app: &mut App) {
    if app.workspace_panes.browser.overlay.draft().is_none_or(|d| d.text.trim().is_empty()) {
        app.close_browser_overlay();
    }
}
