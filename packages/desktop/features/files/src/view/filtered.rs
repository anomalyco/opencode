//! The Files tree's filtered view: the files whose path holds the filter's query, flat, best first.

use std::collections::HashMap;
use std::rc::Rc;

use opencode_ui::palette::Pal;
use opencode_ui::panel_chrome as chrome;
use opencode_ui::style::{UI_MED, UI_SMALL};
use rune::{Color, ColorSpan, Direction, El, GrowthSpec, Tx, col, icon, row, text};
use rune_theme_opencode::tree_icons;

use super::{attach_open_in_context, kind_status};
use crate::{FilesHost, ops};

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

struct PreparedFiltered {
    filtered: Rc<[String]>,
    version: u64,
    matched_path: Option<String>,
}

struct FilteredRowCtx<'a> {
    pal: &'a Pal,
    filtered: &'a [String],
    matched_path: Option<&'a str>,
    active_path: Option<&'a str>,
    kinds: Option<&'a HashMap<String, String>>,
}

#[inline(never)]
fn prepare_filtered(s: &dyn FilesHost, session_id: &str, query: &str) -> Option<PreparedFiltered> {
    let (filtered, version) = s
        .files()
        .sessions
        .get(session_id)
        .map(|ws| ws.filtered_files_cached_versioned(query))
        .filter(|(list, _)| !list.is_empty())?;
    let matched_path = s
        .files()
        .sessions
        .get(session_id)
        .and_then(|w| w.highlighted_filter_path.as_deref())
        .filter(|hp| filtered.iter().any(|p| p == hp))
        .map(str::to_owned);
    Some(PreparedFiltered { filtered, version, matched_path })
}

#[inline(never)]
fn filtered_empty(p: &Pal) -> El {
    // `file/browser.tsx:313-315`: "No results found" as a status, inside the list's padding.
    col()
        .key("files-filter-empty")
        .role("status")
        .w_full()
        .grow(1.0)
        .px(16.0)
        .pt(18.0)
        .child(text(opencode_i18n::t!("palette.empty")).font(UI_SMALL).color(p.muted))
}

#[inline(never)]
fn filtered_list_shell() -> El {
    col()
        .key("files-filter-rows")
        .w_full()
        .px(8.0)
        .pb(12.0)
        .growth(GrowthSpec::default())
        .role("listbox")
        .label_static(opencode_i18n::t!("rune.files.tree"))
}

#[inline(never)]
fn render_filtered_row(
    ctx: &FilteredRowCtx<'_>,
    i: usize,
    attach_pick: &dyn Fn(El, Rc<str>) -> El,
    attach_ctx: fn(El, Rc<str>) -> El,
) -> El {
    let pal = ctx.pal;
    let path = &ctx.filtered[i];
    let highlighted = ctx.matched_path.map_or(i == 0, |hp| hp == path);
    let active = ctx.active_path == Some(path.as_str());
    let on = active || highlighted;
    let trimmed = opencode_kit::path::trim(path);
    let (dir, name) = opencode_kit::path::split(path);
    let id: Rc<str> = Rc::from(path.as_str());
    let t = tree_icons::file(name);
    // `file-tree-v2-row` (`packages/gui-plugins/src/file/list.tsx:201-206`): 28 tall,
    // 8 in, 6 apart, 6 round; folder muted, filename `pal.text`, both `.text-12-medium`.
    // Intentionally diverges from the old v1 `--text-base` token (`#6f6f6f` / `#a0a0a0`),
    // which sat dimmer than v2 `pal.muted` in both themes and inverted folder/filename contrast.
    // Single head-elided rich text keeps the filename whole and flush against `dir/`
    // instead of crushing `name` beside an un-shrunk directory prefix.
    let shown = opencode_ui::one_line::one_line(trimmed);
    let label = if !dir.is_empty() && !name.is_empty() {
        let dir_len = opencode_ui::one_line::one_line(dir).len();
        let shown_len = shown.len();
        let base = text(shown).font(LIST_LABEL).color(pal.muted).truncate_head();
        if dir_len < shown_len
            && let (Ok(start), Ok(end)) = (u32::try_from(dir_len), u32::try_from(shown_len))
        {
            base.color_spans_shared(Rc::from([ColorSpan::new(start, end, pal.text)]))
        } else {
            base
        }
    } else {
        text(shown)
            .font(LIST_LABEL)
            .color(if dir.is_empty() { pal.text } else { pal.muted })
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
        .role("option")
        .checked(highlighted)
        .focus_selected(highlighted)
        .position_in_set(i + 1, ctx.filtered.len())
        .child(icon(t.icon(), 16.0).color(if on { t.color(pal.dark) } else { pal.icon_muted }))
        .child(label);
    let r = attach_pick(r, Rc::clone(&id));
    let status = ctx.kinds.and_then(|k| k.get(path.as_str())).and_then(|k| kind_status(k));
    let r = match status {
        Some(st) => r.label(format!("{trimmed}, {}", chrome::status_label(st))),
        None => r,
    };
    let r = r.children(status.map(|st| chrome::change_letter(pal, st)));
    attach_ctx(r, id)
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
    let Some(PreparedFiltered { filtered, version, matched_path }) = prepare_filtered(s, session_id, query) else {
        return filtered_empty(p);
    };
    let (count, keys_vec, act_owned, pal) = (filtered.len(), Rc::clone(&filtered), active_path.map(str::to_owned), *p);
    let sid_owned: Rc<str> = Rc::from(session_id);
    let list = filtered_list_shell()
        .virtual_rows_key_with(
            count,
            LIST_ROW_H,
            move |_s: &H, i, emit| opencode_ui::virtual_key::emit_prefixed_key("ff:", &keys_vec[i], emit),
            move |_s: &H, i| {
                let ctx = FilteredRowCtx {
                    pal: &pal,
                    filtered: &filtered,
                    matched_path: matched_path.as_deref(),
                    active_path: act_owned.as_deref(),
                    kinds: kinds.as_deref(),
                };
                render_filtered_row(
                    &ctx,
                    i,
                    &|r, id| match &pick {
                        Some(attach) => attach(r, id.to_string()),
                        None => {
                            let (sid, sid_dbl, dbl) = (Rc::clone(&sid_owned), Rc::clone(&sid_owned), Rc::clone(&id));
                            r.on_press(move |s: &mut H, tx: &mut Tx| ops::open_workspace_file_or_page_in(s, &sid, &id, true, tx))
                                .on_double_press(move |s: &mut H, tx: &mut Tx| ops::open_workspace_file_or_page_in(s, &sid_dbl, &dbl, false, tx))
                        }
                    },
                    attach_open_in_context::<H>,
                )
            },
        )
        .virtual_rows_version(version);
    // The filter's flat list isn't Pierre's tree: it scrolls in the sidebar's own viewport
    // (`padding: 4px 8px 12px; overflow: auto`, session-ui `session-review-v2.css`), with
    // `scrollbar.css`'s bar, so its rows reach the pane's 8 px inset.
    let scroll = opencode_ui::scroller::scroller("files-filter-scroll").build::<H>(p, col().w_full().grow(1.0).min_h(0.0), list);
    col().w_full().grow(1.0).min_h(0.0).child(scroll)
}
