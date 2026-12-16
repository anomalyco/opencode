//! What the popovers and palettes share: the list popover, the highlight that follows a query,
//! arrow-key stepping, and the server's `{ data: [..] }` lists.

use opencode_kit::model::SessionInfo;
use opencode_search::query::upsert_latest;
use opencode_ui::palette::Pal;
use opencode_ui::popover::{
    ComposerPopupRow, ComposerPopupSpec, ComposerPopupStyle, ComposerRowTrail, composer_popup, composer_search_row,
    composer_search_shell,
};
use rune::{El, TextEdit, Tx};

use crate::MentionsHost;

pub use opencode_ui::popover::{
    Highlight, composer_boundary as boundary, composer_data_list as data_list, composer_max_height as max_height, cycle,
};

/// The search field over the commands menu and the history list (`editor.tsx:1293, 1360`):
/// `px-2 py-1` round a 13/20 line in `text-base`, its placeholder `text-faint`, no border.
pub fn suggest_search<H: MentionsHost + 'static>(p: &Pal, edit: &TextEdit, label: &str, placeholder: &str) -> El {
    composer_search_row(
        composer_search_shell(p, edit, label, placeholder, false, None)
            .on_edit(|s: &mut H| s.suggest_search_mut())
            .on_input_change(|s: &mut H, tx: &mut Tx| s.suggest_query(tx))
            .on_input_key(|s: &mut H, ev, tx| s.suggest_key(ev, tx)),
    )
}

/// Merges `incoming` sessions into `into` in place, replacing matching ids.
pub fn upsert_sessions(into: &mut Vec<SessionInfo>, incoming: Vec<SessionInfo>) {
    upsert_latest(into, incoming, |a, b| a.id == b.id, |s| s.updated);
}

/// One popover's keys and wording.
pub struct Spec {
    /// The popover's key; its list and scroll are `<key>-list` and `<key>-scroll`.
    pub key: &'static str,
    pub label: &'static str,
    pub empty: &'static str,
    pub width: f32,
    /// The timeline's height above the composer, which the popover leaves some of in view;
    /// none where there is no timeline (a new session).
    pub boundary: Option<f32>,
    /// The commands menu's own search field, over its rows and scrolling with them.
    pub search: Option<El>,
    /// Optional leading section header and divider after the first `count` rows (used for the
    /// `Attached` section in the `@` mentions popover, `opencode#68157`).
    pub section: Option<(String, usize)>,
}

pub struct Row {
    /// What the app knows the row by: handed to `hover` and `pick`.
    pub id: String,
    pub key: String,
    pub label: String,
    pub lead: Option<El>,
    pub description: String,
    /// Drawn at the row's end, muted: a command's keys as Desktop writes them ("Ctrl+P").
    pub trail: Option<String>,
}

/// The popover over the composer, 8 points up and as wide (`editor.tsx:1281-1289`): rows of an
/// optional lead, a label and a muted description (`:1378-1404`). It appears and goes at once,
/// and so does its highlight.
pub fn popup<H: MentionsHost + 'static>(
    p: &Pal,
    spec: Spec,
    rows: Vec<Row>,
    active: Option<&str>,
    hover: impl Fn(&mut H, &str, &mut Tx) + 'static,
    pick: impl Fn(&mut H, &str, &mut Tx) + 'static,
) -> El {
    let spec = ComposerPopupSpec {
        key: spec.key,
        label: spec.label,
        empty: spec.empty,
        width: spec.width,
        boundary: spec.boundary,
        search: spec.search,
        section: spec.section,
        style: ComposerPopupStyle::ComposerRaised,
    };
    let rows = rows
        .into_iter()
        .map(|r| ComposerPopupRow {
            id: r.id,
            key: r.key,
            label: r.label,
            lead: r.lead,
            description: r.description,
            trail: r.trail.map_or(ComposerRowTrail::None, ComposerRowTrail::MutedText),
        })
        .collect();
    composer_popup::<H>(p, spec, rows, active, hover, move |s, id, tx| {
        if s.auto_focus_composer(tx) {
            s.composer_mut().focused = true;
        }
        pick(s, id, tx);
    })
}
