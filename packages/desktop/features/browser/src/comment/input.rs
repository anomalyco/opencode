use std::cell::Cell;

use browser_pane::PickedElement;
use opencode_ui::compact_comment::{
    self, Config, Field, FieldEffect, FieldEvent, FieldKey, Mention, PathSearch, insert_mention,
    key_of, mod_only, request_path_search,
};
use rune::{KeyEvent, Mods, TextEdit, Tx, WakeKey};

use super::super::comment_describe;
use super::super::host::{BrowserSurfaceHost, browser_panel_key};
use super::{BrowserOverlay, Overlay};

/// Unique even ASCII `WakeKey` (`b"brc_mnt0"`, LSB `0`) for browser-comment `@` mention timeout wakes.
const BROWSER_COMMENT_MENTION_WAKE_KEY: WakeKey = WakeKey::new(0x6272_635f_6d6e_7430);

fn disarm_mention_wake(ov: &BrowserOverlay, tx: &mut Tx) {
    if ov.mention_wake.take().is_some() {
        tx.cancel_wake(BROWSER_COMMENT_MENTION_WAKE_KEY);
    }
}

fn arm_mention_wake(ov: &BrowserOverlay, due: f64, tx: &mut Tx) {
    let clock = tx.clock();
    if !clock.is_finite() || !due.is_finite() {
        disarm_mention_wake(ov, tx);
        return;
    }
    if ov.mention_wake.get().is_some_and(|prev| prev > clock && prev.to_bits() == due.to_bits()) {
        return;
    }
    ov.mention_wake.set(Some(due));
    tx.wake_at_key(BROWSER_COMMENT_MENTION_WAKE_KEY, due);
}

pub fn browser_overlay_active(app: &dyn BrowserSurfaceHost, tab_id: u64) -> bool {
    app.browser().overlay.active_for(tab_id)
}

pub fn browser_overlay_accent(app: &dyn BrowserSurfaceHost, tab_id: u64) -> bool {
    app.browser().host.tab(tab_id).is_some_and(|t| t.inspecting)
        || app.browser().overlay.commenting_for(tab_id)
}

/// Opens the spotlight + floating comment editor for a picked element (`overlay-machine.ts`).
pub fn open_browser_element_comment(app: &mut dyn BrowserSurfaceHost, element: PickedElement) {
    let tab_id = element.tab_id;
    let backend_id = element.backend_node_id;
    let needs_describe =
        element.rect[2] <= 0.0 || element.rect[3] <= 0.0 || element.selector.starts_with("node#");
    let Some(url) = app.browser().host.tab(tab_id).map(|tab| tab.url.clone()) else {
        return;
    };
    if url.is_empty() || url == "about:blank" {
        return;
    }
    // Hide Chromium's blue DevTools overlay so only our dimmed spotlight + focus outline shows.
    app.browser_mut().host.highlight_node(tab_id, None);
    let draft = begin_overlay_draft(app);
    app.browser_mut().overlay.state = Overlay::Commenting {
        tab_id,
        url,
        element,
        draft,
        field: Field::default(),
        editor_h: Cell::new(0.0),
        editor_initial_h: Cell::new(0.0),
    };
    if needs_describe && backend_id > 0 {
        comment_describe::PendingDescribe::start(app, tab_id, backend_id);
    }
}

/// Opens the floating `"Add page to session"` note editor (`overlay-machine.ts` `note.opened`).
pub fn open_browser_page_note(app: &mut dyn BrowserSurfaceHost, tab_id: u64) {
    if matches!(&app.browser().overlay.state, Overlay::Noting { tab_id: id, .. } if *id == tab_id) {
        return;
    }
    let Some((url, title, inspecting)) = app.browser().host.tab(tab_id).and_then(|tab| {
        (!tab.url.is_empty() && tab.url != "about:blank" && tab.load_error.is_none())
            .then(|| (tab.url.clone(), tab.title.clone(), tab.inspecting))
    }) else {
        return;
    };
    if inspecting {
        app.browser_mut().host.toggle_inspect(tab_id);
    }
    let draft = begin_overlay_draft(app);
    app.browser_mut().overlay.state = Overlay::Noting {
        tab_id,
        url,
        title,
        draft,
        field: Field::default(),
    };
}

/// Closes the active browser comment or note overlay without a transaction.
///
/// Callers outside this module omit `Tx`, so any armed `BROWSER_COMMENT_MENTION_WAKE_KEY` is
/// cancelled on the next [`poll`] or replaced by the next `wake_at_key`, or drains once as a no-op
/// on [`Overlay::Idle`].
pub fn close_browser_overlay(app: &mut dyn BrowserSurfaceHost) {
    let b = app.browser_mut();
    if let Overlay::Commenting { tab_id, .. } = b.overlay.state {
        b.host.highlight_node(tab_id, None);
    }
    b.overlay.describe.clear();
    b.overlay.state = Overlay::Idle;
}

pub(super) fn close_browser_overlay_tx(app: &mut dyn BrowserSurfaceHost, tx: &mut Tx) {
    close_browser_overlay(app);
    disarm_mention_wake(&app.browser_untracked().overlay, tx);
}

/// Reveals the browser tab named by a composer `NoteComment` chip (`renderer.tsx:359`).
pub fn reveal_browser_note_href(app: &mut dyn BrowserSurfaceHost, href: &str, tx: &mut Tx) {
    let Some(tab_id) = href.split('#').next().and_then(|s| s.parse::<u64>().ok()) else {
        return;
    };
    if app.browser().host.tab(tab_id).is_none() {
        return;
    }
    let key = browser_panel_key(tab_id);
    app.open_side_tab(&key, None, false, false, tx);
    app.browser_mut().host.focus_tab(tab_id);
}

/// Polls `@file` mention searches and closes overlays whose tab disappeared or switched away.
pub fn poll(app: &mut dyn BrowserSurfaceHost, tx: &mut Tx) -> bool {
    let mut changed = false;
    // Runs in `stage::REACT_PANELS` outside tracked view regions; read untracked and drain via
    // `AsyncLatest::take(&self)` so idle polls never bump `Tracked<BrowserPane>`.
    let active_tab = match &app.browser_untracked().overlay.state {
        Overlay::Idle => None,
        Overlay::Commenting { tab_id, .. } | Overlay::Noting { tab_id, .. } => Some(*tab_id),
    };
    if let Some(tab_id) = active_tab {
        let gone = app.browser_untracked().host.tab(tab_id).is_none()
            || !app.is_browser_side_tab_visible(tab_id);
        if gone {
            app.browser_mut().overlay.state = Overlay::Idle;
            changed = true;
        }
    }
    changed |= comment_describe::PendingDescribe::poll(app);
    if let Some((attempt, items)) = app.browser_untracked().overlay.mention_fetch.take() {
        step_field(
            app,
            items.map_or(FieldEvent::Failed { attempt }, |items| FieldEvent::Loaded {
                attempt,
                items,
            }),
            tx,
        );
        changed = true;
    }
    let timed_out = app.browser_untracked().overlay.field().and_then(|f| match f.mention {
        Mention::Loading { due, .. } => Some((due, f.attempt)),
        _ => None,
    });
    if let Some((due, attempt)) = timed_out {
        if tx.clock() + 1e-9 >= due {
            step_field(app, FieldEvent::Failed { attempt }, tx);
            changed = true;
        } else {
            arm_mention_wake(&app.browser_untracked().overlay, due, tx);
        }
    } else {
        disarm_mention_wake(&app.browser_untracked().overlay, tx);
    }
    changed
}

fn begin_overlay_draft(app: &mut dyn BrowserSurfaceHost) -> TextEdit {
    let mut draft = TextEdit::new("");
    draft.focused = true;
    app.blur_composer_and_plugin_fields();
    draft
}

/// Tracks held `Ctrl` / `Cmd` so the compact comment action flips live between Add and Send/Steer/Queue.
pub fn modifiers(app: &mut dyn BrowserSurfaceHost, mods: Mods, tx: &mut Tx) -> bool {
    let held = mod_only(mods);
    let cfg = field_config(app);
    if app
        .browser()
        .overlay
        .field()
        .is_none_or(|f| f.alternate == (held && cfg.alternate.is_some()))
    {
        return false;
    }
    step_field(app, FieldEvent::Modifier { held, config: cfg }, tx);
    tx.instant();
    true
}

fn field_config(app: &dyn BrowserSurfaceHost) -> Config {
    let ov = &app.browser().overlay;
    let blank = ov.draft().is_none_or(|d| d.text.trim().is_empty());
    let allow_empty = matches!(ov.state, Overlay::Commenting { .. });
    let can_send = app.can_send_comment();
    Config { alternate: Some(!can_send), submitting: false, allow_empty, blank }
}

pub(super) fn step_field(app: &mut dyn BrowserSurfaceHost, event: FieldEvent, tx: &mut Tx) -> bool {
    let (effects, handled) = {
        let ov = &mut app.browser_mut().overlay;
        let f = match &mut ov.state {
            Overlay::Idle => {
                disarm_mention_wake(ov, tx);
                return false;
            }
            Overlay::Commenting { field, .. } | Overlay::Noting { field, .. } => field,
        };
        let res = compact_comment::field_step(&mut ov.seq, f, event);
        if !matches!(f.mention, Mention::Loading { .. }) {
            disarm_mention_wake(ov, tx);
        }
        res
    };
    for effect in effects {
        match effect {
            FieldEffect::Search { attempt, query, due } => {
                match app.prepare_comment_path_search(&query) {
                    PathSearch::Immediate(items) => {
                        disarm_mention_wake(&app.browser_untracked().overlay, tx);
                        step_field(app, FieldEvent::Loaded { attempt, items }, tx);
                    }
                    PathSearch::Live { server, directory } => {
                        let ov = &mut app.browser_mut().overlay;
                        request_path_search(&mut ov.mention_fetch, server, directory, attempt, query);
                        arm_mention_wake(ov, due, tx);
                    }
                }
            }
            FieldEffect::Insert { path, token } => {
                if let Some(draft) = app.browser_mut().overlay.draft_mut() {
                    insert_mention(draft, &path, &token);
                }
            }
            FieldEffect::Submit { alternate } => submit_overlay(app, alternate, tx),
            FieldEffect::Cancel => close_browser_overlay_tx(app, tx),
        }
    }
    handled
}

fn submit_overlay(app: &mut dyn BrowserSurfaceHost, send: bool, tx: &mut Tx) {
    let ov = &mut app.browser_mut().overlay;
    let prev = std::mem::take(&mut ov.state);
    disarm_mention_wake(ov, tx);
    let (note, from) = match prev {
        Overlay::Idle => return,
        Overlay::Commenting { tab_id, url, element, draft, .. } => {
            let live = app.browser().host.tab(tab_id).is_some_and(|t| t.url == url);
            let src = if draft.text.trim().is_empty() {
                "browser-comment-editor"
            } else {
                "browser-comment-field"
            };
            (comment_describe::element_note(tab_id, &url, &element, live, draft.text.trim()), src)
        }
        Overlay::Noting { tab_id, url, title, draft, .. } => {
            (comment_describe::page_note(tab_id, &url, &title, draft.text.trim()), "browser-note-field")
        }
    };
    app.submit_browser_note(note, send, from, tx);
}

pub(super) fn on_edit_draft(app: &mut dyn BrowserSurfaceHost) -> &mut TextEdit {
    let ov = &mut app.browser_mut().overlay;
    match &mut ov.state {
        Overlay::Commenting { draft, .. } | Overlay::Noting { draft, .. } => draft,
        Overlay::Idle => &mut ov.spare,
    }
}

pub(super) fn on_input_change(app: &mut dyn BrowserSurfaceHost, tx: &mut Tx) {
    let token = app.browser().overlay.draft().and_then(compact_comment::token);
    let now = tx.clock();
    step_field(app, FieldEvent::Synced { token, now }, tx);
}

pub(super) fn on_input_key(app: &mut dyn BrowserSurfaceHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let key = key_of(ev, tx);
    if key == FieldKey::Other {
        return false;
    }
    tx.instant();
    let cfg = field_config(app);
    step_field(app, FieldEvent::Key { key, config: cfg }, tx)
}

pub(super) fn on_action_press(app: &mut dyn BrowserSurfaceHost, tx: &mut Tx) {
    tx.instant();
    let cfg = field_config(app);
    step_field(app, FieldEvent::Clicked { modified: mod_only(tx.mods()), config: cfg }, tx);
}

pub(super) fn on_backdrop_press(app: &mut dyn BrowserSurfaceHost, tx: &mut Tx) {
    if app.browser().overlay.draft().is_none_or(|d| d.text.trim().is_empty()) {
        close_browser_overlay_tx(app, tx);
    }
}