//! Non-generic narrow-review flat plan, selection decoding, key encoding, unwrapped row-limit
//! bookkeeping, and element shells compiled once inside `review`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use opencode_code_view::diff::view::{MAX_WHOLE_ROWS, row_base_height, row_count, row_key_into};
use opencode_code_view::notes::LineRange;
use opencode_code_view::{DiffDocState, EDGE_FADE, LINE_H};
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::style::{INSTANT, UI_MED, UI_SMALL};
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{Color, El, GrowthSpec, SelectedText, SelectionChange, Tx, col, el, row, text};
use rune_kit::diff::Side;

use super::super::{list_container, summary_height, trigger_height};
use crate::{ReviewHost, SessionReview};

/// Explicit presentation mode for the narrow Changes list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NarrowMode {
    /// Wrapped diffs (default): flatten headers, summaries, and open diff/note rows into one
    /// `El::virtual_rows` owned directly by `narrow-review-scroll-{id}`.
    FlatVirtual,
    /// Unwrapped diffs (`Settings › Wrap lines` off): each open diff keeps its own horizontal
    /// scroll (`scroll_xy`) inside the outer vertical scroll so wide lines pan without moving
    /// headers or summaries.
    UnwrappedAccordion,
}

impl NarrowMode {
    #[inline(never)]
    pub(super) fn for_session(wrap_lines: bool, sr: &SessionReview) -> Self {
        if wrap_lines && sr.narrow.open_diffs().iter().all(|(_, d)| d.wrap()) {
            Self::FlatVirtual
        } else {
            Self::UnwrappedAccordion
        }
    }
}

pub(super) struct FileSlot {
    pub meta_idx: usize,
    pub open_idx: Option<usize>,
    pub start_row: usize,
    pub diff_rows: usize,
    pub encoded: Rc<str>,
}

pub(super) enum FlatEntry {
    Trigger {
        file_pos: usize,
        meta_idx: usize,
        open: bool,
        last: bool,
        prev_open: bool,
    },
    Summary {
        file_pos: usize,
        meta_idx: usize,
    },
    DiffRow {
        file_pos: usize,
        meta_idx: usize,
        open_idx: usize,
        row_idx: usize,
    },
}

pub(in super::super) struct NarrowPlan {
    pub(super) slots: Vec<FileSlot>,
    pub(super) total_rows: usize,
    pub(super) open_count: usize,
    pub(super) keys_version: u64,
}

impl NarrowPlan {
    #[inline(never)]
    pub(in super::super) fn build(sr: &SessionReview, touch: bool) -> Self {
        let mut order: Vec<usize> = (0..sr.meta.len()).collect();
        order.sort_unstable_by_key(|&i| (sr.meta[i].listed, i));
        let open_diffs = sr.narrow.open_diffs();
        let open_map: Option<HashMap<&str, usize>> = (open_diffs.len() > 8).then(|| {
            open_diffs
                .iter()
                .enumerate()
                .map(|(i, (p, _))| (p.as_str(), i))
                .collect()
        });
        let mut slots = Vec::with_capacity(order.len());
        let mut cursor = 0usize;
        let mut hasher = DefaultHasher::new();
        (order.len(), touch).hash(&mut hasher);
        for meta_idx in order {
            let path = sr.meta[meta_idx].path.as_str();
            let open_idx = match &open_map {
                Some(map) => map.get(path).copied(),
                None => open_diffs.iter().position(|(p, _)| p == path),
            };
            let (diff_rows, doc_keys_rev) = match open_idx.and_then(|oi| open_diffs.get(oi)) {
                Some((_, doc)) => (row_count(doc), doc.keys_rev()),
                None => (0, 0),
            };
            let encoded: Rc<str> = encode_file_key(path).into();
            (
                encoded.as_ref(),
                open_idx.is_some(),
                diff_rows,
                doc_keys_rev,
            )
                .hash(&mut hasher);
            slots.push(FileSlot {
                meta_idx,
                open_idx,
                start_row: cursor,
                diff_rows,
                encoded,
            });
            cursor = cursor.saturating_add(if open_idx.is_some() {
                2usize.saturating_add(diff_rows)
            } else {
                1
            });
        }
        Self {
            slots,
            total_rows: cursor,
            open_count: open_diffs.len(),
            keys_version: hasher.finish(),
        }
    }

    pub(in super::super) fn estimated_bytes(&self) -> usize {
        let vec_bytes = self
            .slots
            .capacity()
            .saturating_mul(std::mem::size_of::<FileSlot>());
        let str_bytes = self.slots.iter().fold(0usize, |acc, s| {
            acc.saturating_add(s.encoded.len())
                .saturating_add(2 * std::mem::size_of::<usize>())
        });
        std::mem::size_of::<Self>()
            .saturating_add(vec_bytes)
            .saturating_add(str_bytes)
    }

    pub(super) fn resolve(&self, flat_idx: usize) -> Option<FlatEntry> {
        if self.slots.is_empty() || flat_idx >= self.total_rows {
            return None;
        }
        let file_pos = self
            .slots
            .partition_point(|s| s.start_row <= flat_idx)
            .saturating_sub(1);
        let slot = self.slots.get(file_pos)?;
        let local = flat_idx - slot.start_row;
        let open = slot.open_idx.is_some();
        match local {
            0 => Some(FlatEntry::Trigger {
                file_pos,
                meta_idx: slot.meta_idx,
                open,
                last: file_pos + 1 == self.slots.len() && !open,
                prev_open: file_pos > 0 && self.slots[file_pos - 1].open_idx.is_some(),
            }),
            1 if open => Some(FlatEntry::Summary {
                file_pos,
                meta_idx: slot.meta_idx,
            }),
            n if open && n - 2 < slot.diff_rows => Some(FlatEntry::DiffRow {
                file_pos,
                meta_idx: slot.meta_idx,
                open_idx: slot.open_idx?,
                row_idx: n - 2,
            }),
            _ => None,
        }
    }
}

/// Injective `/`- and `:`-free key encoding for file paths so virtual row keys stay collision-free
/// and never require Rune element-path segment escaping (`~` -> `~0`, `/` -> `~1`, `:` -> `~2`).
pub(super) fn encode_file_key(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 8);
    let mut start = 0usize;
    for (i, b) in path.bytes().enumerate() {
        let esc = match b {
            b'~' => "~0",
            b'/' => "~1",
            b':' => "~2",
            _ => continue,
        };
        out.push_str(&path[start..i]);
        out.push_str(esc);
        start = i + 1;
    }
    out.push_str(&path[start..]);
    out
}

fn decode_file_key(encoded: &str) -> Option<String> {
    if !encoded.as_bytes().contains(&b'~') {
        return Some(encoded.to_owned());
    }
    let bytes = encoded.as_bytes();
    let mut out = String::with_capacity(encoded.len());
    let mut i = 0usize;
    let mut start = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'~' {
            let ch = match *bytes.get(i + 1)? {
                b'0' => '~',
                b'1' => '/',
                b'2' => ':',
                _ => return None,
            };
            out.push_str(&encoded[start..i]);
            out.push(ch);
            i += 2;
            start = i;
            continue;
        }
        i += 1;
    }
    out.push_str(&encoded[start..]);
    Some(out)
}

pub(super) fn narrow_doc<'a>(
    sr: &'a SessionReview,
    path: &str,
    open_idx: usize,
) -> Option<&'a DiffDocState> {
    sr.narrow
        .open_diffs()
        .get(open_idx)
        .filter(|(p, _)| p == path)
        .map(|(_, d)| d)
        .or_else(|| sr.narrow.diff(path))
}

fn format_row_key(kind: char, encoded: &str, suffix: Option<&str>) -> String {
    let extra = suffix.map_or(0, |s| 1 + s.len());
    let mut out = String::with_capacity(5 + encoded.len() + extra);
    out.push_str("nr:");
    out.push(kind);
    out.push(':');
    out.push_str(encoded);
    if let Some(s) = suffix {
        out.push(':');
        out.push_str(s);
    }
    out
}

fn decode_narrow_text(t: &SelectedText) -> Option<(&str, Option<Side>, u32)> {
    let key = t.key()?;
    let mut parts = key.strip_prefix("source:")?.split(':');
    let _file = parts.next()?.parse::<usize>().ok()?;
    let side = match parts.next()? {
        "file" => None,
        "old" => Some(Side::Old),
        "new" => Some(Side::New),
        _ => return None,
    };
    let line = parts.next()?.parse::<u32>().ok()?;
    let encoded = t.path().rsplit('/').find_map(|seg| {
        seg.strip_prefix("nr:d:")?
            .split_once(':')
            .map(|(enc, _)| enc)
    })?;
    Some((encoded, side, line))
}

#[inline(never)]
pub(super) fn extract_narrow_selection(
    change: &SelectionChange,
) -> Option<(String, LineRange, bool)> {
    let sel = change.selection().filter(|_| !change.dragging())?;
    let mut texts = sel.texts().iter().filter(|t| t.is_selected());
    let first = texts.next()?;
    let last = texts.next_back().unwrap_or(first);
    let (enc, side, start) = decode_narrow_text(first)?;
    let (end_enc, end_side, end) = decode_narrow_text(last)?;
    if enc != end_enc {
        return None;
    }
    let path = decode_file_key(enc)?;
    Some((
        path,
        LineRange {
            start,
            end,
            side,
            end_side: end_side.filter(|_| side != end_side),
        },
        sel.backward(),
    ))
}

#[inline(never)]
pub(super) fn estimate_flat_row(
    host: &dyn ReviewHost,
    plan: &NarrowPlan,
    sid: &str,
    touch: bool,
    flat_idx: usize,
) -> f32 {
    match plan.resolve(flat_idx) {
        Some(FlatEntry::Trigger { .. }) => trigger_height(touch),
        Some(FlatEntry::Summary { .. }) => summary_height(touch),
        Some(FlatEntry::DiffRow {
            meta_idx,
            open_idx,
            row_idx,
            ..
        }) => host
            .review()
            .sessions
            .get(sid)
            .and_then(|sr| {
                let path = &sr.meta.get(meta_idx)?.path;
                let doc = narrow_doc(sr, path, open_idx)?;
                Some(row_base_height(doc, row_idx))
            })
            .unwrap_or(LINE_H),
        None => LINE_H,
    }
}

/// Formats `"{prefix}{encoded}[:{suffix}]"` into a 256-byte stack buffer for zero-alloc key
/// probes (`memo` lookups and `virtual_rows_key_with` emissions), falling back to a heap
/// `String` only when the formatted key exceeds 256 bytes.
#[inline]
pub(super) fn with_row_key<R>(
    prefix: &[u8; 5],
    encoded: &str,
    suffix: Option<&str>,
    f: impl FnOnce(&str) -> R,
) -> R {
    let extra = suffix.map_or(0, |s| 1 + s.len());
    let total = 5 + encoded.len() + extra;
    if total <= 256 {
        let mut buf = [0u8; 256];
        buf[..5].copy_from_slice(prefix);
        let mut pos = 5;
        buf[pos..pos + encoded.len()].copy_from_slice(encoded.as_bytes());
        pos += encoded.len();
        if let Some(s) = suffix {
            buf[pos] = b':';
            pos += 1;
            buf[pos..pos + s.len()].copy_from_slice(s.as_bytes());
            pos += s.len();
        }
        if let Ok(key) = std::str::from_utf8(&buf[..pos]) {
            return f(key);
        }
    }
    let owned = format_row_key(prefix[3] as char, encoded, suffix);
    f(&owned)
}

#[inline]
fn emit_row_key(prefix: &[u8; 5], encoded: &str, suffix: Option<&str>, emit: &mut dyn FnMut(&str)) {
    with_row_key(prefix, encoded, suffix, emit);
}

#[inline(never)]
pub(super) fn emit_flat_row_key(
    host: &dyn ReviewHost,
    plan: &NarrowPlan,
    sid: &str,
    density: &str,
    flat_idx: usize,
    emit: &mut dyn FnMut(&str),
) {
    let Some(entry) = plan.resolve(flat_idx) else {
        opencode_ui::virtual_key::emit_index_key("nr-stale-", flat_idx, emit);
        return;
    };
    match entry {
        FlatEntry::Trigger { file_pos, .. } => {
            emit_row_key(b"nr:h:", &plan.slots[file_pos].encoded, Some(density), emit);
        }
        FlatEntry::Summary { file_pos, .. } => {
            emit_row_key(b"nr:s:", &plan.slots[file_pos].encoded, Some(density), emit);
        }
        FlatEntry::DiffRow {
            file_pos,
            meta_idx,
            open_idx,
            row_idx,
        } => {
            let enc = &plan.slots[file_pos].encoded;
            let mut buf = [0u8; 32];
            let suffix = host.review().sessions.get(sid).and_then(|sr| {
                let path = &sr.meta.get(meta_idx)?.path;
                let doc = narrow_doc(sr, path, open_idx)?;
                row_key_into(doc, row_idx, &mut buf)
            });
            match suffix {
                Some(k) => emit_row_key(b"nr:d:", enc, Some(k), emit),
                None => {
                    let mut stale_buf = [0u8; 32];
                    let stale =
                        opencode_ui::virtual_key::format_index_key(b"stale-", row_idx, &mut stale_buf);
                    emit_row_key(b"nr:d:", enc, Some(stale.as_ref()), emit);
                }
            }
        }
    }
}

#[inline(never)]
pub(super) fn virtual_list_base() -> El {
    col()
        .key("narrow-review-list")
        .w_full()
        .growth(GrowthSpec::default())
        .selection_group(true)
        .role("list")
        .label_static(opencode_i18n::t!("rune.diff.label"))
}

#[inline(never)]
pub(super) fn finish_virtual_list(p: &Pal, scroll_key: String, list: El, keys_version: u64) -> El {
    let list = list
        .virtual_overscan(0.5, 0.25)
        .virtual_rows_version(keys_version)
        .virtual_row_estimates_version(keys_version);
    list_container(p, scroll_key, list)
}

#[inline(never)]
pub(super) fn diff_viewer_key(id: &str, path: &str) -> String {
    format!(
        "narrow-review-diff-{id}-{}",
        path.replace(['/', '\\', ':'], "_")
    )
}

#[inline(never)]
pub(super) fn read_narrow_diff<'a>(
    host: &'a dyn ReviewHost,
    sid: &str,
    path: &str,
) -> &'a DiffDocState {
    let review = host.review();
    review
        .sessions
        .get(sid)
        .and_then(|sr| sr.narrow.diff(path))
        .unwrap_or(&review.empty_diffs)
}

#[inline(never)]
pub(super) fn read_narrow_diff_mut<'a>(
    host: &'a mut dyn ReviewHost,
    sid: &str,
    path: &str,
) -> &'a mut DiffDocState {
    let review = host.review_mut();
    match review
        .sessions
        .get_mut(sid)
        .and_then(|sr| sr.narrow.diff_mut(path))
    {
        Some(d) => d,
        None => &mut review.empty_diffs,
    }
}

thread_local! {
    static UNWRAPPED_ROW_LIMITS: RefCell<HashMap<(String, String), usize>> = RefCell::new(HashMap::new());
    static UNWRAPPED_LIMITS_REST: Cell<bool> = const { Cell::new(false) };
}

fn ensure_unwrapped_limits_rest_hook() {
    UNWRAPPED_LIMITS_REST.with(|done| {
        if !done.get() {
            done.set(true);
            rune::register_thread_rest_hook(|| {
                let _ = UNWRAPPED_ROW_LIMITS.try_with(|cell| {
                    if let Ok(mut map) = cell.try_borrow_mut() {
                        map.clear();
                        map.shrink_to_fit();
                    }
                });
            });
        }
    });
}

fn prune_unwrapped_limits(sid: &str, sr: &SessionReview) {
    let _ = UNWRAPPED_ROW_LIMITS.try_with(|cell| {
        if let Ok(mut map) = cell.try_borrow_mut() {
            map.retain(|(s, p), _| s != sid || sr.narrow.is_open(p));
        }
    });
}

pub(super) fn unwrapped_row_limit(sid: &str, path: &str) -> usize {
    ensure_unwrapped_limits_rest_hook();
    UNWRAPPED_ROW_LIMITS.with(|cell| {
        cell.try_borrow()
            .ok()
            .and_then(|map| map.get(&(sid.to_owned(), path.to_owned())).copied())
            .unwrap_or(MAX_WHOLE_ROWS)
            .max(MAX_WHOLE_ROWS)
    })
}

fn expand_unwrapped_row_limit(sid: &str, path: &str, total: usize) {
    ensure_unwrapped_limits_rest_hook();
    let _ = UNWRAPPED_ROW_LIMITS.try_with(|cell| {
        if let Ok(mut map) = cell.try_borrow_mut() {
            let entry = map
                .entry((sid.to_owned(), path.to_owned()))
                .or_insert(MAX_WHOLE_ROWS);
            *entry = entry.saturating_add(MAX_WHOLE_ROWS).min(total);
        }
    });
}

#[inline(never)]
pub(super) fn on_expand_unwrapped(
    host: &mut dyn ReviewHost,
    sid: &str,
    path: &str,
    total: usize,
    tx: &mut Tx,
) {
    expand_unwrapped_row_limit(sid, path, total);
    if let Some(sr) = host.review_mut().sessions.get_mut(sid) {
        sr.stamp = sr.stamp.wrapping_add(1);
    }
    host.on_review_changed(sid);
    tx.instant();
}

#[inline(never)]
pub(super) fn prepare_unwrapped_list(id: &str, sr: &SessionReview) -> (String, bool, Vec<usize>) {
    prune_unwrapped_limits(id, sr);
    let scroll_key = format!("narrow-review-scroll-{id}");
    let touch = opencode_ui::style::touch_controls();
    let mut order: Vec<usize> = (0..sr.meta.len()).collect();
    order.sort_unstable_by_key(|&i| (sr.meta[i].listed, i));
    (scroll_key, touch, order)
}

#[inline(never)]
pub(super) fn unwrapped_item_frame(path: &str, trig: El, open_children: Option<(El, El)>) -> El {
    let item = with_prefixed_key("narrow-review-item-", path, |k| col().key(k))
        .w_full()
        .child(trig);
    match open_children {
        Some((sum, diff)) => item.child(sum).child(diff),
        None => item,
    }
}

#[inline(never)]
pub(super) fn unwrapped_diff_container(p: &Pal, last: bool, body: Option<El>) -> El {
    col()
        .key("content")
        .w_full()
        .fill(p.layer1)
        .border_sides(
            [0.0, 0.0, if last { 0.0 } else { 1.0 }, 0.0],
            if last { Color::TRANSPARENT } else { p.border },
        )
        .children(body)
}

#[inline(never)]
pub(super) fn unwrapped_rows_base() -> El {
    col()
        .key("rows")
        .w_full()
        .selection_group(true)
        .role("list")
        .label_static(opencode_i18n::t!("rune.diff.label"))
}

/// Formats `"{prefix}{value}"` into a 256-byte stack buffer, replacing ASCII `/`, `\`, and `:`
/// with `_`, falling back to a single heap `String` when the combined length exceeds 256 bytes.
fn with_sanitized_key<R>(prefix: &str, value: &str, f: impl FnOnce(&str) -> R) -> R {
    let total = prefix.len().checked_add(value.len());
    if let Some(len) = total
        && len <= 256
    {
        let mut buf = [0u8; 256];
        buf[..prefix.len()].copy_from_slice(prefix.as_bytes());
        for (dst, &b) in buf[prefix.len()..len].iter_mut().zip(value.as_bytes()) {
            *dst = match b {
                b'/' | b'\\' | b':' => b'_',
                _ => b,
            };
        }
        if let Ok(s) = std::str::from_utf8(&buf[..len]) {
            return f(s);
        }
    }
    let mut owned = total.map_or_else(String::new, String::with_capacity);
    owned.push_str(prefix);
    for ch in value.chars() {
        owned.push(match ch {
            '/' | '\\' | ':' => '_',
            _ => ch,
        });
    }
    f(&owned)
}

#[inline(never)]
pub(super) fn wrap_unwrapped_content(path: &str, wrap: bool, rows: El) -> El {
    if wrap {
        rows
    } else {
        // Horizontal-only viewport (`ScrollAxes::X`): vertical touch/trackpad gestures pass
        // straight through to the outer `narrow-review-scroll` without trapping.
        with_sanitized_key("narrow-review-diff-x-", path, |k| el().key(k))
            .w_full()
            .scroll_x()
            .scroll_edge_fade(EDGE_FADE)
            .child(rows)
    }
}

#[inline(never)]
pub(super) fn unwrapped_more_button_face(p: &Pal, step: usize, touch: bool) -> El {
    let btn_h = if touch { 44.0 } else { 26.0 };
    let more_label = opencode_i18n::t!("rune.diff.showBelow", count = step);
    row()
        .key("show-more")
        .role("button")
        .label(more_label.clone())
        .focusable(true)
        .focus_default(p)
        .min_h(btn_h)
        .px(10.0)
        .center()
        .radius(5.0)
        .fill(p.layer2)
        .hover(p.hover)
        .press(p.pressed)
        .hover_motion(INSTANT, INSTANT)
        .child(text(more_label).font(UI_MED).color(p.text))
}

#[inline(never)]
pub(super) fn unwrapped_open_button_face(p: &Pal, touch: bool) -> El {
    let btn_h = if touch { 44.0 } else { 26.0 };
    let open_label = opencode_i18n::t!("ui.sessionReview.openFile");
    row()
        .key("open-full-diff")
        .role("button")
        .label_static(open_label)
        .focusable(true)
        .focus_default(p)
        .min_h(btn_h)
        .px(10.0)
        .center()
        .radius(5.0)
        .fill(p.layer2)
        .hover(p.hover)
        .press(p.pressed)
        .hover_motion(INSTANT, INSTANT)
        .child(text(open_label).font(UI_MED).color(p.text))
}

#[inline(never)]
pub(super) fn unwrapped_window_footer(
    p: &Pal,
    content: El,
    remaining: usize,
    more_btn: El,
    open_btn: El,
) -> El {
    let footer = row()
        .key("window-footer")
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(8.0)
        .center_y()
        .fill(p.bg_base)
        .border_sides([0.5, 0.0, 0.0, 0.0], p.border)
        .border_layout()
        .child(
            text(opencode_i18n::t!(
                "rune.terminal.paste.more",
                count = remaining
            ))
            .font(UI_SMALL)
            .color(p.muted),
        )
        .child(el().grow(1.0))
        .child(more_btn)
        .child(open_btn);
    col().w_full().child(content).child(footer)
}
