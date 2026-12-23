//! Shared composer suggestion popover chrome built over `opencode_ui::popover` for the `/`
//! commands list and Shift+↑ history list.

use opencode_ui::popover::{composer_search_row, composer_search_shell};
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

/// Picks a composer suggestion row, focusing the composer first when auto-focus applies.
pub(crate) fn pick_suggestion(host: &mut dyn SuggestionsHost, id: &str, tx: &mut Tx) {
    if host.auto_focus_composer(tx) {
        host.composer_mut().focused = true;
    }
    super::suggest_pick(host, id, tx);
}
