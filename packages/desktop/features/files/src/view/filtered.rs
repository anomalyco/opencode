//! The Files tree's filtered view: the files whose path holds the filter's query, flat, best first.

use std::collections::HashMap;
use std::rc::Rc;

use opencode_ui::palette::Pal;
use opencode_ui::panel_chrome as chrome;
use opencode_ui::style::{UI_MED, UI_SMALL};
use rune::{Anim, Color, Direction, El, GrowthSpec, Span, Tx, col, icon, rich, row, text};
use rune_theme_opencode::tree_icons;

use super::{attach_open_in_context, kind_status};
use crate::{FilesHost, ops};

const INSTANT: Anim = Anim::INSTANT;
const LIST_ROW_H: f32 = 28.0;
// Calibrated Inter 530 medium on an even 20 pt line height.
const LIST_LABEL: rune::TextStyle = UI_MED.lh(20.0);

/// The files whose path holds `query`, flat, best first; the highlighted one (else the first)
/// is what Enter opens. `kinds` end the rows with their change letters.
pub fn filtered_files_view<H: FilesHost + 'static>(
    s: &H,
    p: &Pal,
    session_id: &str,
    active_path: Option<&str>,
    query: &str,
    kinds: Option<Rc<HashMap<String, String>>>,
) -> El {
    filtered_files_view_with_pick(s, p, session_id, active_path, query, kinds, None)
}

/// Like [`filtered_files_view`], replacing row press handlers with `pick` when provided.
pub fn filtered_files_view_with_pick<H: FilesHost + 'static>(
    s: &H,
    p: &Pal,
    session_id: &str,
    active_path: Option<&str>,
    query: &str,
    kinds: Option<Rc<HashMap<String, String>>>,
    pick: Option<Rc<dyn Fn(El, String) -> El>>,
) -> El {
    let Some((filtered, version)) = s
        .files()
        .sessions
        .get(session_id)
        .map(|ws| ws.filtered_files_cached_versioned(query))
        .filter(|(list, _)| !list.is_empty())
    else {
        // `file/browser.tsx:313-315`: "No results found" as a status, inside the list's padding.
        return col()
            .key("files-filter-empty")
            .role("status")
            .w_full()
            .grow(1.0)
            .px(16.0)
            .pt(18.0)
            .child(text(opencode_i18n::t!("palette.empty")).font(UI_SMALL).color(p.muted));
    };
    let count = filtered.len();
    let matched_path: Option<String> = s
        .files()
        .sessions
        .get(session_id)
        .and_then(|w| w.highlighted_filter_path.as_deref())
        .filter(|hp| filtered.iter().any(|p| p == hp))
        .map(str::to_owned);
    let keys_vec = Rc::clone(&filtered);
    let act_owned = active_path.map(str::to_owned);
    let pal = *p;
    let list = col()
        .key("files-filter-rows")
        .w_full()
        .px(8.0)
        .pb(12.0)
        .growth(GrowthSpec::default())
        .role("listbox")
        .label_static(opencode_i18n::t!("rune.files.tree"))
        .virtual_rows_key_with(
            count,
            LIST_ROW_H,
            move |_s: &H, i, emit| opencode_ui::virtual_key::emit_prefixed_key("ff:", &keys_vec[i], emit),
            move |_s: &H, i| {
                let path = &filtered[i];
                let highlighted = matched_path.as_deref().map_or(i == 0, |hp| hp == path);
                let active = act_owned.as_deref() == Some(path.as_str());
                let on = active || highlighted;
                let trimmed = opencode_kit::path::trim(path);
                let (dir, name) = opencode_kit::path::split(path);
                let id: Rc<str> = Rc::from(path.as_str());
                let (click_p, dbl_p) = (Rc::clone(&id), Rc::clone(&id));
                let t = tree_icons::file(name);
                // `file-tree-v2-row` (`packages/gui-plugins/src/file/list.tsx:201-206`): 28 tall,
                // 8 in, 6 apart, 6 round; folder muted, filename `text-text-base` (v1 `--text-base`,
                // `#6f6f6f` / `#a0a0a0`, selected or not), both `.text-12-medium`.
                // Single head-elided rich text keeps the filename whole and flush against `dir/`
                // instead of crushing `name` beside an un-shrunk directory prefix.
                let shown = opencode_ui::one_line::one_line(trimmed).into_owned();
                let label = if !dir.is_empty() && !name.is_empty() {
                    let dir_len = opencode_ui::one_line::one_line(dir).len();
                    rich(shown.clone(), vec![Span::new(dir_len, shown.len()).color(pal.v1_text_base)])
                        .font(LIST_LABEL)
                        .color(pal.muted)
                        .truncate_head()
                } else {
                    text(shown)
                        .font(LIST_LABEL)
                        .color(if dir.is_empty() { pal.v1_text_base } else { pal.muted })
                        .truncate_fade()
                }
                .dir(Direction::Ltr)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .mr(12.0);
                let r = row()
                    .w_full()
                    .h(LIST_ROW_H)
                    .px(8.0)
                    .gap(6.0)
                    .center_y()
                    .radius(6.0)
                    .fill(if on { pal.pressed } else { Color::TRANSPARENT })
                    .hover(if on { pal.pressed } else { pal.hover })
                    .hover_motion(INSTANT, INSTANT)
                    .role("option")
                    .checked(highlighted)
                    .child(icon(t.icon(), 16.0).color(if on { t.color(pal.dark) } else { pal.icon_muted }))
                    .child(label);
                let r = if let Some(attach) = &pick {
                    attach(r, click_p.to_string())
                } else {
                    r.on_press(move |s: &mut H, tx: &mut Tx| ops::open_workspace_file_or_page(s, &click_p, true, tx))
                        .on_double_press(move |s: &mut H, tx: &mut Tx| ops::open_workspace_file_or_page(s, &dbl_p, false, tx))
                };
                let status = kinds.as_ref().and_then(|k| k.get(path.as_str())).and_then(|k| kind_status(k));
                let r = r.children(status.map(|st| chrome::change_letter(&pal, st)));
                attach_open_in_context::<H>(r, id)
            },
        )
        .virtual_rows_version(version);
    // The filter's flat list isn't Pierre's tree: it scrolls in the sidebar's own viewport
    // (`padding: 4px 8px 12px; overflow: auto`, session-ui `session-review-v2.css`), with
    // `scrollbar.css`'s bar, so its rows reach the pane's 8 px inset.
    let scroll = opencode_ui::scroller::scroller("files-filter-scroll").build::<H>(p, col().w_full().grow(1.0).min_h(0.0), list);
    col().w_full().grow(1.0).min_h(0.0).child(scroll)
}
