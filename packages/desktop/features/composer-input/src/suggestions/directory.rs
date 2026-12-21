//! The `/cd` directory list over the composer (`editor.tsx:236-247`): the directories the
//! typed path matches, each a folder row. It lists only once found, so a path typed past every
//! match leaves the draft clear to send.

use std::borrow::Cow;

use opencode_ui::popover::{
    ComposerPopupRowRef, ComposerPopupSpec, ComposerPopupStyle, ComposerRowTrailRef,
    composer_popup_with,
};
use rune::{Cx, El, Tx, icon};
use rune_theme_opencode::file_icons;
use session_view::palette::Pal;

use super::popover::{boundary, pick_suggestion};
use super::{SuggestionsHost, suggest_pointed};

/// The directory list, at the composer's width and above it; none while nothing matches.
pub fn view<H: SuggestionsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Option<El> {
    let (_, list) = s.suggest().state.directory()?;
    let paths = s.directory_suggestion_ids(&list.query);
    if paths.is_empty() {
        return None;
    }
    let active = list.active.id();
    let width = cx
        .layout_with("composer", |r| if r[2].is_finite() && r[2] > 0.0 { r[2].round().to_bits() } else { 0 })
        .map_or(0.0, f32::from_bits);
    let paths_ref = paths.as_slice();
    let spec = ComposerPopupSpec {
        anchor: "composer".into(),
        key: "directory",
        label: opencode_i18n::t!("rune.composer.directories"),
        empty: opencode_i18n::t!("ui.promptInput.noMatchingItems"),
        width,
        boundary: boundary(cx),
        search: None,
        section: None,
        style: ComposerPopupStyle::ListSurface,
    };
    Some(composer_popup_with(
        p,
        spec,
        paths_ref.len(),
        |idx| active == Some(paths_ref[idx].as_str()),
        |idx| {
            let path = paths_ref[idx].as_str();
            ComposerPopupRowRef {
                id: path,
                key: Cow::Owned(format!("directory-{path}")),
                label: Cow::Borrowed(path),
                lead: Some(icon(file_icons::folder(path, false), 16.0).color(p.text)),
                description: Cow::Borrowed(""),
                trail: ComposerRowTrailRef::None,
            }
        },
        |s: &mut H, id: &str, tx: &mut Tx| suggest_pointed(s, id, tx),
        |s: &mut H, id: &str, tx: &mut Tx| pick_suggestion(s, id, tx),
    ))
}
