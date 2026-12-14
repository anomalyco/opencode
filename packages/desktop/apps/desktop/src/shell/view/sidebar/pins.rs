//! Shared muted-tab indicator helpers for sidebar tabs and pinned items.

use rune_kit::shell::TabItemStatus;

use super::*;
use opencode_i18n::t;

pub(crate) fn muted_mark(p: &Pal) -> El {
    // `MutedIcon`, tab-nav.tsx.
    static BELL: Icon = Icon {
        name: "sidebar-muted",
        view: 16.0,
        body: r#"<path d="M11.89 4.13C11.24 2.61 9.74 1.56 8 1.56C5.67 1.56 3.78 3.45 3.78 5.78V9.56C3.78 10.54 2.98 11.33 2 11.33H4.67M14.22 1.78L1.78 14.22M8.44 11.33H14C13.02 11.33 12.22 10.54 12.22 9.56V7.55M9.33 13.68C9.07 14.14 8.57 14.44 8 14.44C7.43 14.44 6.93 14.14 6.67 13.68" stroke="currentColor" fill="none"/>"#,
    };
    icon(&BELL, 14.0).key("muted").color(p.icon_faint).help(t!("sidebar.recent.muted"))
}

/// Accessible description for a muted `role("tab")`: preserves both `"Muted"` and any underlying
/// status (`Needs attention`, `Unread`, `Failed`, `Working`) that the muted bell replaced visually.
pub(crate) fn muted_description(mark: Option<TabItemStatus>) -> String {
    let words = super::super::tab_strip::tab_words();
    let status = match mark {
        Some(TabItemStatus::Busy) => Some(words.busy),
        Some(TabItemStatus::Attention) => Some(words.attention),
        Some(TabItemStatus::Unread) => Some(words.unread),
        Some(TabItemStatus::Failed) => Some(words.failed),
        Some(TabItemStatus::Saved) => Some(words.saved),
        None => None,
    };
    match status {
        Some(state) => format!("{state}, {}", t!("sidebar.recent.muted")),
        None => t!("sidebar.recent.muted").to_owned(),
    }
}

/// The kit's decorated element wraps the entire tab. Reserve a column beside the
/// pill so its title and close button keep their own space.
pub(crate) fn marked_slot(slot: El, mark: El, status: Option<TabItemStatus>) -> El {
    slot.description(muted_description(status))
        .pr(22.0)
        .child(el().pin(None, Some(0.0), Some(4.0), Some(0.0)).w(16.0).center().child(mark))
}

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

/// [`marked_slot`] for the speaker: pinned at the tab's end, before the muted bell when it has one.
pub(crate) fn speaker_slot(slot: El, speaker: El, after_bell: bool) -> El {
    let end = if after_bell { 26.0 } else { 4.0 };
    slot.pr(end + 18.0).child(el().pin(None, Some(0.0), Some(end), Some(0.0)).w(16.0).center().child(speaker))
}
