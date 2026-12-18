//! Shared composer suggestion popover chrome built over `opencode_ui::popover` for the `/`
//! commands list and Shift+↑ history list.

use opencode_ui::popover::{
    ComposerPopupRow, ComposerPopupSpec, ComposerPopupStyle, ComposerRowTrail, composer_popup, composer_search_row,
    composer_search_shell,
};
use rune::{El, TextEdit, Tx};
use session_view::palette::Pal;

use super::SuggestionsHost;

pub use opencode_ui::popover::{
    composer_boundary as boundary, composer_data_list as data_list, composer_max_height as max_height,
};

/// The search field over the commands menu and the history list (`editor.tsx:1293, 1360`):
/// `px-2 py-1` round a 13/20 line in `text-base`, its placeholder `text-faint`, no border.
pub fn suggest_search<H: SuggestionsHost + 'static>(
    p: &Pal,
    edit: &TextEdit,
    label: &str,
    placeholder: &str,
    active: Option<&str>,
) -> El {
    composer_search_row(
        composer_search_shell(p, edit, label, placeholder, true, active)
            .on_edit(|s: &mut H| &mut s.suggest_mut().search)
            .on_input_change(|s: &mut H, tx: &mut Tx| super::suggest_query(s, tx))
            .on_input_key(|s: &mut H, ev, tx| super::suggest_key(s, ev, tx)),
    )
}

/// One composer suggestion popover's keys and wording.
pub struct PopoverSpec {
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
}

/// One option row in [`popup`].
pub struct PopoverRow {
    /// What the suggestion machine knows the row by.
    pub id: String,
    pub key: String,
    pub label: String,
    pub lead: Option<El>,
    pub description: String,
    /// Keycap chips drawn at the row's end for slash commands.
    pub keycaps: Vec<String>,
}

/// Picks a composer suggestion row, focusing the composer first when auto-focus applies.
pub(crate) fn pick_suggestion(host: &mut dyn SuggestionsHost, id: &str, tx: &mut Tx) {
    if host.auto_focus_composer(tx) {
        host.composer_mut().focused = true;
    }
    super::suggest_pick(host, id, tx);
}

/// The popover over the composer, 8 points up and as wide (`editor.tsx:1281-1289`): rows of an
/// optional lead, a label and a muted description (`:1378-1404`). It appears and goes at once,
/// and so does its highlight.
pub fn popup<H: SuggestionsHost + 'static>(p: &Pal, spec: PopoverSpec, rows: Vec<PopoverRow>, active: Option<&str>) -> El {
    let spec = ComposerPopupSpec {
        key: spec.key,
        label: spec.label,
        empty: spec.empty,
        width: spec.width,
        boundary: spec.boundary,
        search: spec.search,
        section: None,
        style: ComposerPopupStyle::ListSurface,
    };
    let rows = rows
        .into_iter()
        .map(|r| ComposerPopupRow {
            id: r.id,
            key: r.key,
            label: r.label,
            lead: r.lead,
            description: r.description,
            trail: ComposerRowTrail::Keycaps(r.keycaps),
        })
        .collect();
    composer_popup::<H>(
        p,
        spec,
        rows,
        active,
        |s, id, tx| super::suggest_pointed(s, id, tx),
        |s, id, tx| pick_suggestion(s, id, tx),
    )
}
