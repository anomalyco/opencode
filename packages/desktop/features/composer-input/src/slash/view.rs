//! Windowed `/` command popover over the composer, backed by
//! [`opencode_ui::popover::composer_popup_with`] so rows read lazily from the shared
//! `Slash::projection` `Rc<[Item]>` without constructing owned rows for offscreen entries.

use std::borrow::Cow;

use opencode_ui::popover::{
    ComposerPopupRowRef, ComposerPopupSpec, ComposerPopupStyle, ComposerRowTrailRef,
    composer_popup_with,
};
use rune::{Cx, El, Tx};
use session_view::palette::Pal;

use super::{Item, SlashHost, resolve_matches};
use crate::suggestions::machine::Popover;
use crate::suggestions::popover::{boundary, pick_suggestion, suggest_search};
use crate::suggestions::{SuggestionsHost, suggest_pointed};

fn on_pointed(host: &mut dyn SuggestionsHost, id: &str, tx: &mut Tx) {
    suggest_pointed(host, id, tx);
}

fn on_pick(host: &mut dyn SuggestionsHost, id: &str, tx: &mut Tx) {
    pick_suggestion(host, id, tx);
}

/// The alias a query names or starts with, so its row shows `/side` rather than `/btw`.
fn matched_alias<'a>(item: &'a Item, query: &str) -> Option<&'a str> {
    if query.is_empty() || item.name.starts_with(query) { return None; }
    item.aliases.iter().find(|alias| alias.as_str() == query).or_else(|| item.aliases.iter().find(|alias| alias.starts_with(query))).map(String::as_str)
}

fn item_at<'a>(list: &'a [Item], indices: Option<&[usize]>, idx: usize) -> &'a Item {
    match indices {
        Some(ids) => &list[ids[idx]],
        None => &list[idx],
    }
}

/// The `/` popover over the composer: each command's `/name`, its description, and its keys
/// in words at the end (`editor.tsx:1400-1402`: `keybind.join("+")`, muted).
pub fn commands_view<H: SlashHost + SuggestionsHost + 'static>(
    s: &H,
    p: &Pal,
    cx: &Cx<H>,
) -> Option<El> {
    let state = &s.slash_suggest().state;
    let list_state = state.commands()?;
    let query = list_state.query.as_str();
    let active = list_state.active.id();
    let has_search = matches!(state, Popover::CommandMenu(_));
    let width = cx
        .layout_with("composer", |r| {
            if r[2].is_finite() && r[2] > 0.0 {
                r[2].round().to_bits()
            } else {
                0
            }
        })
        .map_or(0.0, f32::from_bits);
    let timeline_h = boundary(cx);
    let (list, indices) = resolve_matches(s, query)?;
    let list_ref = list.as_ref();
    let indices_ref = indices.as_deref();
    let count = indices_ref.map_or(list_ref.len(), |ids| ids.len());
    let label = opencode_i18n::t!("ui.promptInput.commands");
    // The commands menu searches in a field of its own, its placeholder the slash (`editor.tsx:201-211`).
    let search = has_search.then(|| {
        let active_key = active.and_then(|id| {
            (0..count)
                .map(|idx| item_at(list_ref, indices_ref, idx))
                .find(|item| item.id == id)
                .map(|item| item.row_key.as_str())
        });
        suggest_search::<H>(p, &s.slash_suggest().search, label, "/", active_key)
    });
    let spec = ComposerPopupSpec {
        key: "commands",
        label,
        empty: opencode_i18n::t!("ui.promptInput.noMatchingItems"),
        width,
        boundary: timeline_h,
        search,
        section: None,
        style: ComposerPopupStyle::ListSurface,
    };
    Some(composer_popup_with(
        p,
        spec,
        count,
        |idx| active == Some(item_at(list_ref, indices_ref, idx).id.as_str()),
        |idx| {
            let item = item_at(list_ref, indices_ref, idx);
            let label = match matched_alias(item, query) {
                Some(alias) => Cow::Owned(format!("/{alias}")),
                None => Cow::Borrowed(item.label.as_str()),
            };
            ComposerPopupRowRef {
                id: &item.id,
                key: Cow::Borrowed(&item.row_key),
                label,
                lead: None,
                description: Cow::Borrowed(&item.description),
                trail: ComposerRowTrailRef::Keycaps(&item.keycaps),
            }
        },
        |s: &mut H, id: &str, tx: &mut Tx| on_pointed(s, id, tx),
        |s: &mut H, id: &str, tx: &mut Tx| on_pick(s, id, tx),
    ))
}
