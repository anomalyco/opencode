//! Shared muted-tab and unsent-draft indicator helpers for sidebar rows, tabs, and pinned items.

use opencode_kit::servers::ServerKey;
use rune_kit::shell::TabItemStatus;

use super::*;
use opencode_i18n::t;

/// Display-only check for non-whitespace composer draft text on an existing inactive session.
/// Read strictly untracked and O(1) without decompressing settled drafts (`draft_first_line`).
pub(crate) fn session_has_draft(s: &App, server: &ServerKey, session_id: &str, active: bool) -> bool {
    if active || session_id.starts_with("draft_") { return false; }
    let r = s.kernel.slots.untracked(&crate::restore::RESTORE);
    let active_server = s.checkout.active_untracked();
    if r.shown.as_deref() == Some(session_id) && r.shown_server().map_or(server == active_server, |sv| sv == server) {
        return s.settings_open() && !rune::Tracked::untracked(&s.composer).text.trim().is_empty();
    }
    if r.draft_first_line(session_id).is_none() { return false; }
    r.draft_owner(session_id).map_or(server == active_server, |owner| owner == server)
}

pub(crate) fn draft_mark(p: &Pal) -> El {
    icon(&crate::view::tab_strip::DRAFT_PENCIL, 12.0).key("unsent-draft").color(p.icon_faint).help(t!("rune.sidebar.unsentDraft"))
}

pub(crate) fn draft_mark_right(p: &Pal) -> El { draft_mark(p).help_side(rune::Side::Right) }

/// Narrow untracked draft-indicator stamp for titlebar and tab-strip cache gates: reads
/// `s.composer` only while Settings covers a session so active typing never invalidates.
pub(crate) fn draft_stamp(s: &App) -> (u64, bool) {
    let r = s.kernel.slots.untracked(&crate::restore::RESTORE);
    let shown_under_settings = s.settings_open()
        && r.shown.as_deref().is_some_and(|sh| !sh.starts_with("draft_"))
        && !rune::Tracked::untracked(&s.composer).text.trim().is_empty();
    (r.parked_drafts_version(), shown_under_settings)
}

/// Whether any inactive existing session tab in `indices` has unsent composer draft text.
pub(crate) fn any_hidden_tab_draft(s: &App, indices: &[usize]) -> bool {
    let current = if s.settings_open() { None } else { s.current_tab_str() };
    indices.iter().any(|&i| {
        s.tabs.get(i).is_some_and(|t| {
            !t.is_draft() && current != Some(t.uid_str()) && session_has_draft(s, &t.server, &t.id, false)
        })
    })
}

/// Compact corner pencil badge for icon-only, compressed horizontal, and horizontal pinned tabs.
/// Inert and a11y-hidden so it never steals clicks, drags, or close targets.
pub(crate) fn corner_draft_badge(p: &Pal) -> El {
    el().key("draft-corner")
        .size(12.0, 12.0)
        .radius(6.0)
        .fill(p.bg_deep)
        .center()
        .inert()
        .a11y_hidden()
        .child(icon(&crate::view::tab_strip::DRAFT_PENCIL, 9.0).color(p.icon_muted))
}

pub(crate) fn muted_mark(p: &Pal) -> El {
    // `MutedIcon`, tab-nav.tsx.
    static BELL: Icon = Icon {
        name: "sidebar-muted",
        view: 16.0,
        body: r#"<path d="M11.89 4.13C11.24 2.61 9.74 1.56 8 1.56C5.67 1.56 3.78 3.45 3.78 5.78V9.56C3.78 10.54 2.98 11.33 2 11.33H4.67M14.22 1.78L1.78 14.22M8.44 11.33H14C13.02 11.33 12.22 10.54 12.22 9.56V7.55M9.33 13.68C9.07 14.14 8.57 14.44 8 14.44C7.43 14.44 6.93 14.14 6.67 13.68" stroke="currentColor" fill="none"/>"#,
    };
    icon(&BELL, 14.0).key("muted").color(p.icon_faint).help(t!("sidebar.recent.muted"))
}

/// Accessible description combining underlying status, muted state, and unsent-draft state.
pub(crate) fn row_description(mark: Option<TabItemStatus>, muted: bool, has_draft: bool) -> String {
    let words = super::super::tab_strip::tab_words();
    let status = match mark {
        Some(TabItemStatus::Busy) => Some(words.busy),
        Some(TabItemStatus::Attention) => Some(words.attention),
        Some(TabItemStatus::Unread) => Some(words.unread),
        Some(TabItemStatus::Failed) => Some(words.failed),
        Some(TabItemStatus::Saved) => Some(words.saved),
        None => None,
    };
    let mut parts = [""; 3];
    let mut n = 0;
    if let Some(st) = status { parts[n] = st; n += 1; }
    if muted { parts[n] = t!("sidebar.recent.muted"); n += 1; }
    if has_draft { parts[n] = t!("rune.sidebar.unsentDraft"); n += 1; }
    parts[..n].join(", ")
}

/// Accessible description for a muted `role("tab")`: preserves both `"Muted"` and any underlying
/// status (`Needs attention`, `Unread`, `Failed`, `Working`) that the muted bell replaced visually.
pub(crate) fn muted_description(mark: Option<TabItemStatus>) -> String { row_description(mark, true, false) }

pub(crate) fn inbox_draft_description(status: crate::inbox_model::InboxStatus) -> String {
    use crate::inbox_model::InboxStatus;
    if let InboxStatus::Queued(count) = status {
        return format!("{}, {}", opencode_i18n::plural!("session.queue.count", count), t!("rune.sidebar.unsentDraft"));
    }
    let tab_status = match status {
        InboxStatus::Working => Some(TabItemStatus::Busy),
        InboxStatus::Approval | InboxStatus::Input => Some(TabItemStatus::Attention),
        InboxStatus::Done => Some(TabItemStatus::Unread),
        InboxStatus::Failed => Some(TabItemStatus::Failed),
        InboxStatus::Ready | InboxStatus::Queued(_) => None,
    };
    row_description(tab_status, false, true)
}

/// The kit's decorated element wraps the entire tab. Reserve a column beside the
/// pill so its title and close button keep their own space.
pub(crate) fn marked_slot(slot: El, mark: El, status: Option<TabItemStatus>) -> El {
    slot.description(muted_description(status))
        .pr(22.0)
        .child(el().pin(None, Some(0.0), Some(4.0), Some(0.0)).w(16.0).center().child(mark))
}

/// Which browser pages you hear, as a stamp (`App::note_browser_heard`).
pub(crate) static HEARD: opencode_kernel::Slot<u64> = opencode_kernel::Slot::new();

/// A speaker drawn like the other 16 pt outline icons.
pub(crate) static SPEAKER: Icon = Icon {
    name: "sidebar-speaker",
    view: 16.0,
    body: r#"<path d="M2.5 6V10H5L8.5 13V3L5 6H2.5ZM11 5.5C11.67 6.17 12 7 12 8C12 9 11.67 9.83 11 10.5M12.75 3.75C13.92 4.92 14.5 6.33 14.5 8C14.5 9.67 13.92 11.08 12.75 12.25" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

/// A speaker on a session's row while you hear one of its browser pages: pressing it opens the
/// session on that page.
pub(crate) fn speaker_mark(s: &App, p: &Pal, sid: &str) -> Option<El> {
    let id = s.session_browser_heard(sid)?;
    let label = t!("rune.browser.audio.playing");
    Some(
        row().key("speaker").role("button").label(label).help(label).focusable(true)
            .size(16.0, 16.0).center().radius(4.0).focus_inset(p).hover(p.hover).press(p.pressed)
            .on_press(move |s: &mut App, tx: &mut Tx| s.reveal_browser_tab(id, tx))
            .child(icon(&SPEAKER, 14.0).color(p.icon_muted)),
    )
}

pub(crate) const fn slot_marks_pad(muted: bool, has_draft: bool) -> f32 {
    match (muted, has_draft) { (true, true) => 40.0, (true, false) | (false, true) => 22.0, (false, false) => 0.0 }
}

pub(crate) fn decorate_slot_marks(slot: El, p: &Pal, muted: bool, has_draft: bool, status: Option<TabItemStatus>) -> El {
    if !muted && !has_draft { return slot; }
    let mut slot = slot.description(row_description(status, muted, has_draft)).pr(slot_marks_pad(muted, has_draft));
    if has_draft {
        let end = if muted { 22.0 } else { 4.0 };
        slot = slot.child(el().key("draft-slot").pin(None, Some(0.0), Some(end), Some(0.0)).w(16.0).center().child(draft_mark(p)));
    }
    if muted {
        slot = slot.child(el().key("muted-slot").pin(None, Some(0.0), Some(4.0), Some(0.0)).w(16.0).center().child(muted_mark(p)));
    }
    slot
}
