//! The `/cd` directory list over the composer (`editor.tsx:236-247`): the directories the
//! typed path matches, each a folder row. It lists only once found, so a path typed past every
//! match leaves the draft clear to send.

use rune::{Cx, El, icon};
use rune_theme_opencode::file_icons;
use session_view::palette::Pal;

use super::SuggestionsHost;
use super::popover::{PopoverRow, PopoverSpec, boundary, popup};

/// The directory list, at the composer's width and above it; none while nothing matches.
pub fn view<H: SuggestionsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Option<El> {
    let (_, list) = s.suggest().state.directory()?;
    let paths = s.directory_suggestion_ids(&list.query);
    if paths.is_empty() {
        return None;
    }
    let width = cx
        .layout_with("composer", |r| if r[2].is_finite() && r[2] > 0.0 { r[2].round().to_bits() } else { 0 })
        .map_or(0.0, f32::from_bits);
    let rows = paths
        .into_iter()
        .map(|path| PopoverRow {
            id: path.clone(),
            key: format!("directory-{path}"),
            label: path.clone(),
            lead: Some(icon(file_icons::folder(&path, false), 16.0).color(p.text)),
            description: String::new(),
            keycaps: Vec::new(),
        })
        .collect();
    let spec = PopoverSpec {
        key: "directory",
        label: opencode_i18n::t!("rune.composer.directories"),
        empty: opencode_i18n::t!("ui.promptInput.noMatchingItems"),
        width,
        boundary: boundary(cx),
        search: None,
    };
    Some(popup::<H>(p, spec, rows, s.suggest().state.active()))
}
