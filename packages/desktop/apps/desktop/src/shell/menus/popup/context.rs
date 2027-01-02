//! Right-clicking in the timeline: one menu at the pointer, made of what's under it. Selected
//! text in the message comes first (Copy, Quote), then an image's items (Copy Image, Save Image
//! As…, Open in Preview), then the message's own, the same items its chevron opens
//! (`rewind::message_items`).

use rune::{PointerPress, PopupAnchor, PopupMenu as RunePopupMenu, SelectionMenuContext, Tx};
use rune_theme_opencode::icons as ic;
use session_view::images::menu::{self as image_menu, MenuAt};

use crate::App;
use crate::popup::{Item, Menu};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use std::cell::RefCell;
use std::hash::{Hash, Hasher};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use std::rc::{Rc, Weak};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune::Tracked;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use session_view::diagram::DetailsSplitBridge;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use session_view::images::markdown::MdImagesLoadState;

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use crate::surfaces::split::{ActionOrigin, reload_browser_page, toast_load_failure};

const COPY_SELECTION: &str = "selection-copy";
const COPY_MESSAGE: &str = "message-copy";
const QUOTE_SELECTION: &str = "selection-quote";
const PLUGIN_MSG_PREFIX: &str = "plugin-msg:";
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
const IMAGE_RETRY: &str = "image-split-retry";
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
const IMAGE_RELOAD: &str = "image-split-reload";
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
const IMAGE_SURFACE: &str = "Markdown images";

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
struct PendingImageMenu {
    alive: Weak<()>,
    at: MenuAt,
    anchor: PopupAnchor,
    drawn: bool,
    origin: ActionOrigin,
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
thread_local! {
    static PENDING_IMAGE_MENU: RefCell<Option<PendingImageMenu>> = const { RefCell::new(None) };
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn clone_anchor(anchor: &PopupAnchor) -> PopupAnchor {
    match anchor {
        PopupAnchor::Key(key) => PopupAnchor::Key(key.clone()),
        PopupAnchor::Point(x, y) => PopupAnchor::Point(*x, *y),
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn clear_pending_image_menu() {
    PENDING_IMAGE_MENU.with(|cell| *cell.borrow_mut() = None);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn refresh_pending_image_menu(s: &mut App, tx: &mut Tx) {
    let pending = PENDING_IMAGE_MENU.with(|cell| cell.borrow_mut().take());
    let Some(pending) = pending else { return };
    if pending.alive.upgrade().is_none()
        || !Tracked::untracked(&s.popup).is_open()
        || !pending.origin.matches_foreground(s)
    {
        return;
    }
    super::split::show_context(s, pending.at, pending.anchor, pending.drawn, true, tx);
}

/// Snapshotted message metadata captured when a message menu opens, avoiding per-frame
/// transcript scans and full-body formatting in `PopupHost::menu_footer`.
#[derive(Clone, Debug, Default)]
pub(crate) struct MessageMenuSnapshot {
    pub session: String,
    pub message: String,
    pub role: &'static str,
    pub text: String,
    pub text_hash: u64,
}

pub(crate) static MESSAGE_MENU_SNAPSHOT: opencode_kernel::Slot<Option<MessageMenuSnapshot>> = opencode_kernel::Slot::new();

/// Captures `(role, text, text_hash)` for `(session, message_id)` when its menu opens.
pub(crate) fn snapshot_message_menu(s: &mut App, session: &str, message_id: &str) {
    let snap = message_role_and_text(s, session, message_id).map(|(role, text)| {
        let mut h = std::hash::DefaultHasher::new();
        text.hash(&mut h);
        MessageMenuSnapshot {
            session: session.to_owned(),
            message: message_id.to_owned(),
            role,
            text,
            text_hash: h.finish(),
        }
    });
    *s.kernel.slots.get_mut(&MESSAGE_MENU_SNAPSHOT) = snap;
}

/// Clears any snapshotted message menu payload once the popup closes.
pub(crate) fn clear_message_menu_snapshot(s: &mut App) {
    if s.kernel.slots.untracked(&MESSAGE_MENU_SNAPSHOT).is_some() {
        *s.kernel.slots.get_mut(&MESSAGE_MENU_SNAPSHOT) = None;
    }
}

/// Resolves `(role, text)` for message `message_id` in `session` (transcript or pending inbox).
pub(crate) fn message_role_and_text(s: &App, session: &str, message_id: &str) -> Option<(&'static str, String)> {
    if let Some(t) = s.transcripts.get(session) {
        for msg in &t.messages {
            match msg {
                opencode_kit::model::Message::User { id, text } if id == message_id => {
                    return Some(("user", text.as_cow().into_owned()));
                }
                opencode_kit::model::Message::Assistant(a) if a.id == message_id => {
                    let body: Vec<String> = a
                        .parts
                        .iter()
                        .filter_map(|p| match p {
                            opencode_kit::model::Part::Text { text } if !text.is_blank() => Some(text.with_str(|s| s.trim().to_owned())),
                            _ => None,
                        })
                        .collect();
                    return Some(("assistant", body.join("\n\n")));
                }
                _ => {}
            }
        }
    }
    if let Some(item) = s.inboxes.get(session).and_then(|i| i.items.iter().find(|i| i.id == message_id)) {
        return Some(("user", item.text.clone()));
    }
    None
}

/// Appends `session.message` plugin menu items and tags `menu` for `session.message.menu` slots.
pub(crate) fn append_plugin_message_items(s: &App, session: &str, message_id: &str, mut menu: Menu) -> Menu {
    menu = menu.tag(format!("session.message\0{session}\0{message_id}"));
    let Some((role, text)) = message_role_and_text(s, session, message_id) else {
        return menu;
    };
    let items = crate::plugin_host::commands::message_menu_items(s, session, message_id, role, &text);
    if items.is_empty() {
        return menu;
    }
    if !menu.is_empty() {
        menu = menu.separator();
    }
    for item in items {
        let mut entry = Item::new(format!("{PLUGIN_MSG_PREFIX}{}", item.key), item.title).enabled(item.enabled);
        if let Some(icon) = item.icon {
            entry = entry.icon(icon);
        }
        menu = menu.item(entry);
    }
    menu
}

/// Runs a picked `session.message` plugin menu item; returns `true` if `id` belonged to one.
pub(crate) fn run_plugin_message_item(s: &mut App, session: &str, message_id: &str, id: &str, tx: &mut Tx) -> bool {
    let Some(key) = id.strip_prefix(PLUGIN_MSG_PREFIX) else {
        return false;
    };
    let (role, text) = message_role_and_text(s, session, message_id).unwrap_or_else(|| ("assistant", String::new()));
    crate::plugin_host::commands::run_message_menu_item(s, key, session, message_id, role, &text, tx)
}

fn touch_copy_message_item() -> Item {
    Item::new(COPY_MESSAGE, opencode_i18n::t!("ui.message.copyMessage")).icon(&ic::OUTLINE_COPY)
}

fn has_copyable_message_text(s: &App, at: &MenuAt) -> bool {
    let Some(message) = at.message.as_deref() else { return false };
    if let Some(sent) = s.unsent.durable(message) {
        return !sent.draft.text.trim().is_empty();
    }
    let Some(session) = at.session.as_deref().or_else(|| s.active_session_id()) else { return false };
    if let Some(t) = s.transcripts.get(session) {
        for msg in &t.messages {
            match msg {
                opencode_kit::model::Message::User { id, text } if id == message => {
                    return !text.as_cow().trim().is_empty();
                }
                opencode_kit::model::Message::Assistant(a) if a.id == message => {
                    return a.parts.iter().any(|p| matches!(p, opencode_kit::model::Part::Text { text } if !text.is_blank()));
                }
                _ => {}
            }
        }
    }
    s.inboxes
        .get(session)
        .and_then(|i| i.items.iter().find(|i| i.id == message))
        .is_some_and(|item| !item.text.trim().is_empty())
}

fn copyable_message_text(s: &App, at: &MenuAt) -> Option<String> {
    let message = at.message.as_deref()?;
    if let Some(sent) = s.unsent.durable(message) {
        return (!sent.draft.text.trim().is_empty()).then(|| sent.draft.text.clone());
    }
    let session = at.session.as_deref().or_else(|| s.active_session_id())?;
    let (_, text) = message_role_and_text(s, session, message)?;
    (!text.trim().is_empty()).then_some(text)
}

/// Rune's selectable-text menu for a message on touch hosts: keeps its built-in Copy (and
/// link/image items), then offers Quote for the selected text and Copy message for the whole
/// reply/prompt.
pub(crate) fn selection_menu(
    s: &App,
    session: &str,
    message: &str,
    ctx: &SelectionMenuContext,
    base: RunePopupMenu,
) -> RunePopupMenu {
    let session = (!session.is_empty()).then(|| session.to_owned());
    let at = MenuAt { session, message: Some(message.to_owned()), image: None };
    let mut menu = Menu::from_popup_menu(opencode_i18n::t!("ui.message.moreActions"), &base);
    let selected = ctx.text();
    if !selected.trim().is_empty() {
        menu = menu.item(
            Item::new(QUOTE_SELECTION, opencode_i18n::t!("rune.message.quote"))
                .icon(&crate::quote::OUTLINE_QUOTE)
                .enabled(crate::quote::can_quote(s, selected)),
        );
    }
    if has_copyable_message_text(s, &at) {
        menu = menu.separator().item(touch_copy_message_item());
    }
    menu.native()
}

/// Runs an item added by [`selection_menu`]; Rune handles its built-in Copy itself.
pub(crate) fn run_selection_menu_item(
    s: &mut App,
    session: &str,
    message: &str,
    id: &str,
    ctx: &SelectionMenuContext,
    tx: &mut Tx,
) -> bool {
    let session = (!session.is_empty()).then(|| session.to_owned());
    let at = MenuAt { session, message: Some(message.to_owned()), image: None };
    match id {
        QUOTE_SELECTION => {
            let selected = ctx.text();
            if !selected.trim().is_empty() {
                crate::quote::quote_selected(s, selected, tx);
            }
            true
        }
        COPY_MESSAGE => {
            if let Some(text) = copyable_message_text(s, &at) {
                tx.copy(text);
            }
            true
        }
        _ => false,
    }
}

/// The menu for a right-click on `at`, `None` when nothing there has items.
pub fn menu(s: &App, at: &MenuAt) -> Option<Menu> {
    let mut menu = Menu::new(opencode_i18n::t!("ui.message.moreActions")).min_width(160.0);
    let mut any = false;
    let selected = at.message.as_deref().and_then(|m| crate::quote::selected_in(s, m));
    if let Some(selected) = selected.as_deref() {
        menu = menu
            .item(Item::new(COPY_SELECTION, opencode_i18n::t!("ui.message.copy")).icon(&ic::OUTLINE_COPY))
            .item(Item::new(QUOTE_SELECTION, opencode_i18n::t!("rune.message.quote")).icon(&crate::quote::OUTLINE_QUOTE).enabled(crate::quote::can_quote(s, selected)));
        any = true;
    }
    let touch_copy = session_view::style::touch_controls()
        && selected.is_none()
        && has_copyable_message_text(s, at);
    if at.image.is_some() {
        if any {
            menu = menu.separator();
        }
        menu = append_image_items(menu);
        any = true;
    }
    if let (Some(session), Some(message)) = (at.session.as_deref(), at.message.as_deref()) {
        if let Some(sent) = s.unsent.durable(message) {
            use crate::send_failed::State;
            if touch_copy {
                if any {
                    menu = menu.separator();
                }
                menu = menu.item(touch_copy_message_item()).separator();
            }
            return Some(menu.item(Item::new("outbox-retry", opencode_i18n::t!("rune.outbox.retryNow")).enabled(sent.state() != State::Sending))
                .item(Item::new("outbox-edit", opencode_i18n::t!("rune.outbox.editInComposer")))
                .item(Item::new("outbox-delete", opencode_i18n::t!("common.delete"))));
        }
        let rest = if any { menu.clone().separator() } else { menu.clone() };
        // `rewind::message_items` already includes a top-level `"copy"` (`ui.message.copyMessage`)
        // item for delivered user turns, pending steers, and assistant replies, so avoid duplicating
        // it when present and fall back to `COPY_MESSAGE` on touch when `message_items` returns None.
        if let Some(full) = crate::rewind::message_items(s, session, message, rest) {
            return Some(append_plugin_message_items(s, session, message, full));
        }
        if touch_copy {
            if any {
                menu = menu.separator();
            }
            menu = menu.item(touch_copy_message_item());
            any = true;
        }
        let with_plugins = append_plugin_message_items(s, session, message, menu);
        let has_slot = crate::plugin_host::has_slot(s, opencode_plugin_spec::SlotName::SessionMessageMenu);
        return (any || !with_plugins.is_empty() || has_slot).then_some(with_plugins);
    }
    if touch_copy {
        if any {
            menu = menu.separator();
        }
        menu = menu.item(touch_copy_message_item());
        any = true;
    }
    any.then_some(menu)
}

fn append_image_items(menu: Menu) -> Menu {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if !DetailsSplitBridge::md_images_is_ready() {
        return match DetailsSplitBridge::md_images_load_state() {
            MdImagesLoadState::Failed { stale: true } => menu.item(
                Item::new(IMAGE_RELOAD, opencode_i18n::t!("rune.plugins.reload"))
                    .icon(&ic::SQUARE_ARROW_TOP_RIGHT),
            ),
            MdImagesLoadState::Failed { stale: false } => {
                menu.item(Item::new(IMAGE_RETRY, opencode_i18n::t!("common.retry")))
            }
            MdImagesLoadState::Idle | MdImagesLoadState::Loading | MdImagesLoadState::Ready => {
                menu.items(
                    image_menu::items()
                        .into_iter()
                        .map(|(id, title)| Item::new(id, title).icon(image_icon(id)).enabled(false)),
                )
            }
        };
    }
    menu.items(image_menu::items().into_iter().map(|(id, title)| Item::new(id, title).icon(image_icon(id))))
}

fn image_icon(id: &str) -> &'static rune::Icon {
    match id {
        image_menu::COPY => &ic::OUTLINE_COPY,
        image_menu::SAVE => &ic::DOWNLOAD,
        _ => &ic::SQUARE_ARROW_TOP_RIGHT,
    }
}

/// Opens [`menu`] at the pointer and runs what's picked.
pub fn open(s: &mut App, at: MenuAt, press: PointerPress, tx: &mut Tx) {
    show(s, at, press.into(), false, tx);
}

/// [`open`] at `anchor`, drawn on every platform when `drawn` (the storybook's still).
pub fn show(s: &mut App, at: MenuAt, anchor: PopupAnchor, drawn: bool, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    show_with(s, at, anchor, drawn, false, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    super::split::show_context(s, at, anchor, drawn, false, tx);
}

pub(super) fn show_with(s: &mut App, at: MenuAt, anchor: PopupAnchor, drawn: bool, from_refresh: bool, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    let _unused_refresh = from_refresh;
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    let pending_alive = if at.image.is_some() && !DetailsSplitBridge::md_images_is_ready() {
        if !from_refresh {
            DetailsSplitBridge::md_images_request_load_or_retry();
        }
        if !from_refresh
            && matches!(
                DetailsSplitBridge::md_images_load_state(),
                MdImagesLoadState::Idle | MdImagesLoadState::Loading
            )
        {
            let alive = Rc::new(());
            let entry = PendingImageMenu {
                alive: Rc::downgrade(&alive),
                at: at.clone(),
                anchor: clone_anchor(&anchor),
                drawn,
                origin: ActionOrigin::capture(s),
            };
            PENDING_IMAGE_MENU.with(|cell| *cell.borrow_mut() = Some(entry));
            Some(alive)
        } else {
            clear_pending_image_menu();
            None
        }
    } else {
        clear_pending_image_menu();
        None
    };
    let Some(menu) = menu(s, &at) else {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        clear_pending_image_menu();
        return;
    };
    let selected = at.message.as_deref().and_then(|m| crate::quote::selected_in(s, m));
    let tagged = menu.tag_str().is_some_and(|t| t.starts_with("session.message\0"));
    let use_drawn = drawn || (tagged && crate::plugin_host::has_slot(s, opencode_plugin_spec::SlotName::SessionMessageMenu));
    let snapshot_target = if use_drawn && tagged {
        at.session.clone().zip(at.message.clone())
    } else {
        None
    };
    tx.instant();
    let pick: Pick = Box::new(move |s: &mut App, picked: Option<&str>, tx: &mut Tx| {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        drop(pending_alive);
        clear_message_menu_snapshot(s);
        let Some(id) = picked else { return };
        match id {
            COPY_SELECTION => {
                if let Some(text) = &selected {
                    tx.copy(text.clone());
                }
            }
            COPY_MESSAGE => {
                if let Some(text) = copyable_message_text(s, &at) {
                    tx.copy(text);
                }
            }
            QUOTE_SELECTION => {
                if let Some(text) = &selected {
                    crate::quote::quote_selected(s, text, tx);
                }
            }
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            IMAGE_RETRY => {
                DetailsSplitBridge::md_images_request_load_or_retry();
            }
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            IMAGE_RELOAD => {
                if !reload_browser_page() {
                    toast_load_failure(s, IMAGE_SURFACE, true);
                }
            }
            _ => {
                if let Some(d) = &at.image
                    && image_menu::run(s, d, id, tx)
                {
                    return;
                }
                if let (Some(sid), Some(mid)) = (&at.session, &at.message) {
                    if id.starts_with("outbox-") {
                        s.outbox_action(mid,id);
                        if id=="outbox-retry" { crate::launch::network_available(s,tx); }
                        return;
                    }
                    if run_plugin_message_item(s, sid, mid, id, tx) {
                        return;
                    }
                    crate::rewind::run_message_item(s, sid, mid, id, tx);
                }
            }
        }
    });
    if use_drawn {
        crate::popup::open_drawn(s, menu, anchor, tx, pick);
        // Install after `open_drawn`: `ops::begin_open_drawn` closes any prior popup synchronously,
        // whose pick callback clears `MESSAGE_MENU_SNAPSHOT` (including during split refresh).
        if let Some((sid, mid)) = snapshot_target {
            snapshot_message_menu(s, &sid, &mid);
        }
    } else {
        crate::popup::open(s, menu, anchor, tx, pick);
    }
}

type Pick = Box<dyn FnOnce(&mut App, Option<&str>, &mut Tx)>;

