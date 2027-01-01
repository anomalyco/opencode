//! Data-display `ui.*` host nodes split from `ui_nodes.rs`: `badge`, `progressBar`, `table`, and `tree`.

use std::collections::HashSet;
use std::hash::{Hash, Hasher};

use opencode_ui::palette::{Pal, kit};
use opencode_ui::virtual_key::{format_u64, with_prefixed_key};
use rune::memo::PairHasher;
use rune::{
    AnimRate, Color, El, IconSource, LoopSpec, Spring, TextStyle, col, el, icon as rune_icon, row,
    text,
};
use rune_kit::{Badge, BadgeVariant};
use rune_psychoscript::{Data, NodeArgs, Press, Prop};

use super::{named_icon, p, rendering};

const MAX_TABLE_COLS: usize = 64;
const MAX_TABLE_ROWS: usize = 2_000;
const MAX_TREE_DEPTH: usize = 32;
const MAX_TREE_NODES: usize = 2_000;
/// Domain tag (`b"plg_tbl1"`) isolating `ui.table` body subtrees from sibling `rune::memo::cached` callers.
const TABLE_ROWS_DIGEST_TAG: u64 = 0x706c_675f_7462_6c31;
/// Domain tag (`b"plg_tree"`) isolating `ui.tree` subtrees from sibling `rune::memo::cached` callers.
const TREE_DIGEST_TAG: u64 = 0x706c_675f_7472_6565;

/// Resolves a press handler once without calling `NodeArgs::press_later` (which allocates `key`
/// as `Rc<str>`) when the prop is absent or not a JS function.
fn press_if_present(a: &NodeArgs, name: &str) -> Option<Press> {
    if matches!(a.get(name), Some(Prop::Function(_))) { a.press_later(name) } else { None }
}

/// Desktop's compact `Badge` (`data-display/badge/badge.css:1-23`): a 16 pt tag, 4 in, radius 2,
/// on `bg-layer-02` with a 0.5 hairline, its label 11/530 muted with tabular figures.
pub(super) fn badge_widget(k: &rune_kit::Kit, label: &str) -> El {
    let c = &k.c;
    row()
        .key("badge")
        .center()
        .h(16.0)
        .px(4.0)
        .radius(2.0)
        .fill(c.layer_02)
        .border(0.5, c.border_base)
        .border_layout()
        .shrink()
        .min_w(0.0)
        .child(
            text(label)
                .font(TextStyle::new(11.0, 530.0).lh(11.0).tracking(0.05).features("\"tnum\""))
                .color(c.text_muted)
                .truncate()
                .shrink()
                .min_w(0.0),
        )
}

pub(super) fn badge(a: &mut NodeArgs) -> Result<El, String> {
    let pal = p(a);
    let k = kit(&pal);
    let label = a.string("text").unwrap_or_default();
    let variant_raw = a.string("variant");
    let icon_name = a.string("icon").filter(|s| !s.is_empty());
    let mono = a.flag("mono");
    let standard = a.flag("standard");
    let high_contrast = a.flag("highContrast");
    if variant_raw.is_none() && icon_name.is_none() && !mono && !standard && !high_contrast {
        return Ok(badge_widget(&k, label));
    }
    let variant = match variant_raw {
        Some("accent") => BadgeVariant::Accent,
        Some("subtle") => BadgeVariant::Subtle,
        Some("warning") => BadgeVariant::Warning,
        Some("danger") => BadgeVariant::Danger,
        Some("success") => BadgeVariant::Success,
        _ => BadgeVariant::Neutral,
    };
    let mut b = Badge::new(label).variant(variant).truncate();
    if mono {
        b = b.mono();
    }
    if standard {
        b = b.standard();
    }
    if high_contrast {
        b = b.high_contrast();
    }
    if let Some(name) = icon_name {
        match named_icon(name) {
            IconSource::Static(ic) => b = b.icon(ic),
            IconSource::Dynamic(ic) => b = b.leading(rune_icon(ic, 12.0).a11y_hidden()),
        }
    }
    Ok(b.build(&k))
}

pub(super) fn progress_bar(a: &mut NodeArgs) -> Result<El, String> {
    let pal = p(a);
    let max = a.number("max").filter(|m| m.is_finite() && *m > 0.0).unwrap_or(100.0);
    let indeterminate = a.flag("indeterminate") || a.number("value").is_none();
    let value = a.number("value").filter(|v| v.is_finite()).unwrap_or(0.0).clamp(0.0, max);
    let frac = (value / max).clamp(0.0, 1.0) as f32;
    let h = a.number("height").filter(|n| n.is_finite() && *n > 0.0).unwrap_or(6.0).clamp(2.0, 32.0) as f32;
    let r = h * 0.5;
    let fill_color = match a.string("tone") {
        Some("success") => pal.success,
        Some("warning") => pal.warning,
        Some("danger") => pal.danger,
        Some("neutral") => pal.icon_muted,
        _ => pal.v2.icon_accent,
    };
    let mut track = el().w_full().h(h).radius(r).fill(pal.layer2).clip_rounded(r).role("progressbar");
    if let Some(label) = a.string("label").filter(|s| !s.is_empty()) {
        track = track.label(label);
    }
    if indeterminate {
        let spec = LoopSpec::slide(1.4, [-1.0, 0.0], [3.0, 0.0]).fps(AnimRate::DEFAULT_ICON_FPS).essential(true);
        let bar = el().w_frac(0.35).h_full().radius(r).fill(fill_color).looping(spec);
        track = track.child(bar);
    } else if frac > 0.0 {
        track = track.child(el().w_frac(frac).h_full().radius(r).fill(fill_color));
    }
    Ok(track)
}

struct TableCol<'a> {
    key: &'a str,
    title: &'a str,
    width: Option<ColWidth>,
    min_w: Option<f32>,
    align: ColAlign,
    mono: bool,
    sortable: bool,
}

#[derive(Clone, Copy)]
enum ColWidth {
    Points(f32),
    Frac(f32),
    Full,
}

#[derive(Clone, Copy)]
enum ColAlign {
    Start,
    Center,
    End,
}

fn parse_col_width(d: &Data) -> Option<ColWidth> {
    if let Some(n) = d.as_f64().or_else(|| d.as_i64().map(|v| v as f64)).filter(|n| n.is_finite() && *n > 0.0) {
        return Some(ColWidth::Points(n as f32));
    }
    let s = d.as_str()?.trim();
    if s == "full" {
        return Some(ColWidth::Full);
    }
    let pct = s.strip_suffix('%')?.trim().parse::<f32>().ok().filter(|n| n.is_finite() && *n > 0.0)?;
    Some(ColWidth::Frac((pct / 100.0).clamp(0.01, 1.0)))
}

fn apply_col_layout(mut cell: El, c: &TableCol<'_>) -> El {
    match c.width {
        Some(ColWidth::Points(w)) => cell = cell.w(w).shrink(),
        Some(ColWidth::Frac(f)) => cell = cell.w_frac(f).shrink().min_w(0.0),
        Some(ColWidth::Full) | None => cell = cell.grow(1.0).shrink().min_w(0.0),
    }
    if let Some(mw) = c.min_w {
        cell = cell.min_w(mw);
    }
    match c.align {
        ColAlign::Center => cell.justify_center(),
        ColAlign::End => cell.justify_end(),
        ColAlign::Start => cell,
    }
}

fn cell_text(d: &Data) -> String {
    match d {
        Data::Nil => String::new(),
        Data::Bool(b) => b.to_string(),
        Data::Integer(n) => n.to_string(),
        Data::Number(n) => if n.fract() == 0.0 { format!("{}", *n as i64) } else { format!("{n}") },
        Data::String(s) => s.clone(),
        _ => String::new(),
    }
}

fn cell_text_el(d: &Data) -> El {
    match d {
        Data::Bool(b) => text(if *b { "true" } else { "false" }),
        Data::Integer(n) => rune::el::text_fmt(format_args!("{n}")),
        Data::Number(n) if n.fract() == 0.0 => rune::el::text_fmt(format_args!("{}", *n as i64)),
        Data::Number(n) => rune::el::text_fmt(format_args!("{n}")),
        Data::String(s) => text(s.as_str()),
        _ => text(""),
    }
}

fn f32_bits(v: f32) -> u32 {
    if v == 0.0 {
        0
    } else if v.is_nan() {
        f32::NAN.to_bits()
    } else {
        v.to_bits()
    }
}

fn f64_bits(v: f64) -> u64 {
    if v == 0.0 {
        0
    } else if v.is_nan() {
        f64::NAN.to_bits()
    } else {
        v.to_bits()
    }
}

fn hash_str(s: &str, h: &mut PairHasher) {
    s.len().hash(h);
    h.write(s.as_bytes());
}

fn hash_opt_str(s: Option<&str>, h: &mut PairHasher) {
    match s {
        None => 0u8.hash(h),
        Some(v) => {
            1u8.hash(h);
            hash_str(v, h);
        }
    }
}

/// Tag- and length-delimited structural hash of plain [`Data`] (no functions or live VM refs).
fn hash_data(d: &Data, h: &mut PairHasher) {
    match d {
        Data::Nil => 0u8.hash(h),
        Data::Bool(b) => (1u8, b).hash(h),
        Data::Integer(i) => (2u8, i).hash(h),
        Data::Number(n) => (3u8, f64_bits(*n)).hash(h),
        Data::String(s) => {
            4u8.hash(h);
            hash_str(s, h);
        }
        Data::Bytes(bytes) => {
            (5u8, bytes.len()).hash(h);
            h.write(bytes);
        }
        Data::List(items) => {
            (6u8, items.len()).hash(h);
            for item in items {
                hash_data(item, h);
            }
        }
        Data::Map(fields) => {
            (7u8, fields.len()).hash(h);
            for (k, v) in fields {
                hash_str(k, h);
                hash_data(v, h);
            }
        }
    }
}

struct TableBody<'a> {
    pal: &'a Pal,
    cols: &'a [TableCol<'a>],
    rows: &'a [Data],
    row_key: &'a str,
    selected: Option<&'a str>,
    striped: bool,
    compact: bool,
}

fn row_key_for(r: &Data, field: &str, idx: usize) -> String {
    let rk = cell_text(r.get(field));
    if rk.is_empty() { idx.to_string() } else { rk }
}

fn with_row_key<R>(r: &Data, field: &str, idx: usize, f: impl FnOnce(&str) -> R) -> R {
    let mut digits = [0u8; 20];
    match r.get(field) {
        Data::String(s) if !s.is_empty() => f(s.as_str()),
        Data::Bool(v) => f(if *v { "true" } else { "false" }),
        Data::Integer(i) if *i < 0 => {
            let abs = format_u64((*i).unsigned_abs(), &mut digits);
            let mut buf = [0u8; 21];
            buf[0] = b'-';
            let end = 1 + abs.len();
            buf[1..end].copy_from_slice(abs.as_bytes());
            f(std::str::from_utf8(&buf[..end]).unwrap_or_default())
        }
        Data::Integer(i) => f(format_u64((*i).unsigned_abs(), &mut digits)),
        Data::Number(_) => f(row_key_for(r, field, idx).as_str()),
        _ => f(format_u64(idx as u64, &mut digits)),
    }
}

/// 128-bit `RandomState`-seeded SipHash digest of every input read by [`build_table_rows`].
///
/// Window environment inputs (`dark`, scale, reduced motion, contrast, sRGB blend) and active
/// `Provided` values are mixed separately by `rune::memo::cached`.
fn table_rows_digest(b: &TableBody<'_>) -> (u64, u64) {
    let mut h = PairHasher::new();
    TABLE_ROWS_DIGEST_TAG.hash(&mut h);
    (b.pal.theme, b.pal.generation, b.pal.dark, b.pal.forced, b.pal.readable).hash(&mut h);
    (b.pal.pressed, b.pal.layer1, b.pal.border_muted, b.pal.text).hash(&mut h);
    (b.striped, b.compact).hash(&mut h);
    hash_str(b.row_key, &mut h);
    hash_opt_str(b.selected, &mut h);
    b.cols.len().hash(&mut h);
    for c in b.cols {
        hash_str(c.key, &mut h);
        match c.width {
            None => 0u8.hash(&mut h),
            Some(ColWidth::Points(w)) => (1u8, f32_bits(w)).hash(&mut h),
            Some(ColWidth::Frac(f)) => (2u8, f32_bits(f)).hash(&mut h),
            Some(ColWidth::Full) => 3u8.hash(&mut h),
        }
        match c.min_w {
            None => 0u8.hash(&mut h),
            Some(mw) => (1u8, f32_bits(mw)).hash(&mut h),
        }
        let align = match c.align {
            ColAlign::Start => 0u8,
            ColAlign::Center => 1u8,
            ColAlign::End => 2u8,
        };
        (align, c.mono).hash(&mut h);
    }
    let rows = &b.rows[..b.rows.len().min(MAX_TABLE_ROWS)];
    rows.len().hash(&mut h);
    for r in rows {
        hash_data(r.get(b.row_key), &mut h);
        for c in b.cols {
            hash_data(r.get(c.key), &mut h);
        }
    }
    h.finish128()
}

fn build_table_row(b: &TableBody<'_>, idx: usize, r: &Data, rk: &str, hover: bool) -> El {
    let row_h = if b.compact { 26.0 } else { 32.0 };
    let px = if b.compact { 8.0 } else { 10.0 };
    let selected = b.selected == Some(rk);
    let bg = if selected {
        b.pal.pressed
    } else if b.striped && idx % 2 == 1 {
        b.pal.layer1
    } else {
        Color::TRANSPARENT
    };
    let mut tr = with_prefixed_key("row-", rk, |k| row().key(k))
        .role("row")
        .w_full()
        .h(row_h)
        .px(px)
        .gap(8.0)
        .center_y()
        .fill(bg)
        .motion(Spring::NONE)
        .border_sides([0.0, 0.0, 0.5, 0.0], b.pal.border_muted)
        .border_layout();
    if hover {
        tr = tr.hover(b.pal.hover);
    }
    for c in b.cols {
        let mut font = TextStyle::new(12.0, 440.0).lh(16.0);
        if c.mono {
            font = font.mono();
        }
        let cell = apply_col_layout(row().role("cell").center_y(), c)
            .child(cell_text_el(r.get(c.key)).font(font).color(b.pal.text).truncate());
        tr = tr.child(cell);
    }
    tr
}

fn build_table_rows(b: &TableBody<'_>, hover: bool, on_row_press: Option<&Press>) -> El {
    let mut group = col().w_full().role("rowgroup");
    for (idx, r) in b.rows.iter().take(MAX_TABLE_ROWS).enumerate() {
        let tr = if let Some(cb) = on_row_press {
            let rk = row_key_for(r, b.row_key, idx);
            let tr = build_table_row(b, idx, r, &rk, hover);
            cb.attach(
                tr,
                vec![
                    ("key", Data::String(rk)),
                    ("row", r.clone()),
                    ("index", Data::Integer(idx as i64)),
                ],
            )
        } else {
            with_row_key(r, b.row_key, idx, |rk| build_table_row(b, idx, r, rk, hover))
        };
        group = group.child(tr);
    }
    group
}

pub(super) fn table(a: &mut NodeArgs) -> Result<El, String> {
    let pal = p(a);
    let Some(Prop::Data(Data::List(raw_cols))) = a.get("columns") else {
        return Err("ui.table needs columns".into());
    };
    let cols: Vec<TableCol<'_>> = raw_cols
        .iter()
        .take(MAX_TABLE_COLS)
        .map(|c| TableCol {
            key: c.get("key").as_str().unwrap_or_default(),
            title: c.get("title").as_str().unwrap_or_default(),
            width: parse_col_width(c.get("width")),
            min_w: c.get("minW").as_f64().or_else(|| c.get("minW").as_i64().map(|v| v as f64)).map(|v| v.max(0.0) as f32),
            align: match c.get("align").as_str() {
                Some("center") => ColAlign::Center,
                Some("end") => ColAlign::End,
                _ => ColAlign::Start,
            },
            mono: c.get("mono").as_bool() == Some(true),
            sortable: c.get("sortable").as_bool() == Some(true),
        })
        .collect();
    let row_key_field = a.string("rowKey").unwrap_or("id");
    let sort_key = a.string("sortKey");
    let sort_dir = a.string("sortDir").unwrap_or("asc");
    let selected_key = a.string("selectedKey");
    let sticky = a.flag("stickyHeader");
    let striped = a.flag("striped");
    let compact = a.flag("compact");
    let row_h = if compact { 26.0 } else { 32.0 };
    let px = if compact { 8.0 } else { 10.0 };

    let mut header = row()
        .key("table-header")
        .role("row")
        .w_full()
        .h(row_h)
        .px(px)
        .gap(8.0)
        .center_y()
        .fill(pal.bg_base)
        .border_sides([0.0, 0.0, 1.0, 0.0], pal.border_muted)
        .border_layout();
    if sticky {
        header = header.sticky_top(0.0);
    }
    let on_sort = if cols.iter().any(|c| c.sortable) { press_if_present(a, "onSort") } else { None };
    for c in &cols {
        let is_sorted = sort_key == Some(c.key);
        let label = if is_sorted {
            let arrow = if sort_dir == "desc" { " ↓" } else { " ↑" };
            rune::el::text_fmt(format_args!("{}{arrow}", c.title))
        } else {
            text(c.title)
        };
        let mut cell = apply_col_layout(row().role("columnheader").center_y().gap(4.0), c).child(
            label
                .font(TextStyle::new(11.0, 530.0).lh(14.0))
                .color(if is_sorted { pal.text } else { pal.muted })
                .truncate(),
        );
        if c.sortable {
            cell = cell.hover(pal.hover).radius(4.0);
            if let Some(cb) = &on_sort {
                let next_dir = if is_sorted && sort_dir == "asc" { "desc" } else { "asc" };
                cell = cb.attach(
                    cell,
                    vec![
                        ("key", Data::String(c.key.to_owned())),
                        ("dir", Data::String(next_dir.to_owned())),
                    ],
                );
            }
        }
        header = header.child(cell);
    }

    let mut out = col().role("table").w_full().child(header);
    let has_press = a.get("onRowPress").is_some();
    let rows = match a.get("rows") {
        Some(Prop::Data(Data::List(rows))) => Some(rows.as_slice()),
        _ => None,
    };
    if let Some(rows) = rows
        && !rows.is_empty()
    {
        let body = TableBody {
            pal: &pal,
            cols: &cols,
            rows,
            row_key: row_key_field,
            selected: selected_key,
            striped,
            compact,
        };
        let body_el = if has_press {
            let on_row_press = press_if_present(a, "onRowPress");
            build_table_rows(&body, true, on_row_press.as_ref())
        } else {
            rune::memo::cached(table_rows_digest(&body), || build_table_rows(&body, false, None))
        };
        out = out.child(body_el);
    }
    Ok(out)
}

fn hash_icon(icon: &IconSource, h: &mut PairHasher) {
    match icon {
        IconSource::Static(ic) => (0u8, std::ptr::from_ref(*ic).addr()).hash(h),
        IconSource::Dynamic(owned) => (1u8, owned.id()).hash(h),
    }
}

struct TreeDigestState<'a> {
    plugin: &'a str,
    selected: Option<&'a str>,
    expanded: &'a HashSet<&'a str>,
    chevron_open: Option<IconSource>,
    chevron_closed: Option<IconSource>,
}

fn hash_tree_items(
    state: &mut TreeDigestState<'_>,
    items: &[Data],
    depth: usize,
    count: &mut usize,
    h: &mut PairHasher,
) {
    if depth >= MAX_TREE_DEPTH {
        return;
    }
    for item in items {
        if *count >= MAX_TREE_NODES {
            return;
        }
        *count += 1;
        let id = item.get("id").as_str().unwrap_or_default();
        let label = item.get("label").as_str().unwrap_or_default();
        let detail = item.get("detail").as_str().filter(|s| !s.is_empty());
        let badge_txt = item.get("badge").as_str().filter(|s| !s.is_empty());
        let icon_name = item.get("icon").as_str().filter(|s| !s.is_empty());
        let children = match item.get("children") {
            Data::List(c) if !c.is_empty() => Some(c.as_slice()),
            _ => None,
        };
        let expandable = item.get("expandable").as_bool() == Some(true) || children.is_some();
        let is_expanded = expandable && state.expanded.contains(id);
        let is_selected = state.selected == Some(id);
        (depth, expandable, is_expanded, is_selected).hash(h);
        hash_str(id, h);
        hash_str(label, h);
        hash_opt_str(detail, h);
        hash_opt_str(badge_txt, h);
        if expandable {
            let plugin = state.plugin;
            let slot = if is_expanded { &mut state.chevron_open } else { &mut state.chevron_closed };
            let chevron = slot.get_or_insert_with(|| {
                crate::icons::resolve(
                    plugin,
                    if is_expanded { "chevron-down" } else { "chevron-right" },
                )
            });
            hash_icon(chevron, h);
        }
        match icon_name {
            None => 0u8.hash(h),
            Some(name) => {
                1u8.hash(h);
                hash_icon(&crate::icons::resolve(state.plugin, name), h);
            }
        }
        if is_expanded
            && let Some(kids) = children
        {
            hash_tree_items(state, kids, depth + 1, count, h);
        }
    }
}

/// 128-bit `RandomState`-seeded SipHash digest of every input read by [`build_tree`].
///
/// Mirrors [`collect_tree_rows`]'s exact bounded visible traversal so collapsed subtrees and
/// `HashSet` iteration order never enter the digest.
fn tree_digest(ctx: &TreeCtx<'_>, items: &[Data]) -> (u64, u64) {
    let mut h = PairHasher::new();
    TREE_DIGEST_TAG.hash(&mut h);
    (ctx.pal.theme, ctx.pal.generation, ctx.pal.dark, ctx.pal.forced, ctx.pal.readable)
        .hash(&mut h);
    (
        ctx.pal.pressed,
        ctx.pal.hover,
        ctx.pal.icon_muted,
        ctx.pal.icon,
        ctx.pal.text,
        ctx.pal.faint,
        ctx.k.c.layer_02,
        ctx.k.c.border_base,
        ctx.k.c.text_muted,
    )
        .hash(&mut h);
    f32_bits(ctx.indent).hash(&mut h);
    #[cfg(target_arch = "wasm32")]
    crate::icons::has_theme_icon_lookup().hash(&mut h);
    let plugin = rendering();
    let mut state = TreeDigestState {
        plugin: plugin.as_deref().unwrap_or_default(),
        selected: ctx.selected,
        expanded: ctx.expanded,
        chevron_open: None,
        chevron_closed: None,
    };
    let mut count = 0usize;
    hash_tree_items(&mut state, items, 0, &mut count, &mut h);
    count.hash(&mut h);
    h.finish128()
}

fn build_tree(ctx: &TreeCtx<'_>, items: &[Data]) -> El {
    let mut rows = Vec::new();
    let mut count = 0usize;
    let mut on_toggle = None;
    collect_tree_rows(ctx, items, 0, &mut count, &mut rows, &mut on_toggle);
    col().role("tree").w_full().children(rows)
}

pub(super) fn tree(a: &mut NodeArgs) -> Result<El, String> {
    let pal = p(a);
    let k = kit(&pal);
    let Some(Prop::Data(Data::List(items))) = a.get("items") else {
        return Err("ui.tree needs items".into());
    };
    let selected = a.string("selectedId");
    let raw_expanded = a.get("expandedIds");
    let indent = a.number("indent").filter(|n| n.is_finite() && *n >= 0.0).unwrap_or(16.0).min(48.0) as f32;
    let has_toggle = a.get("onToggle").is_some();
    let has_select = a.get("onSelect").is_some();
    if items.is_empty() {
        return Ok(col().role("tree").w_full());
    }
    let expanded: HashSet<&str> = match raw_expanded {
        Some(Prop::Data(Data::List(list))) => list.iter().filter_map(Data::as_str).collect(),
        _ => HashSet::new(),
    };
    let args: &NodeArgs = a;
    let ctx = TreeCtx {
        toggle_args: has_toggle.then_some(args),
        on_select: if has_select { press_if_present(args, "onSelect") } else { None },
        pal: &pal,
        k: &k,
        selected,
        expanded: &expanded,
        indent,
    };
    if has_toggle || has_select {
        return Ok(build_tree(&ctx, items));
    }
    Ok(rune::memo::cached(tree_digest(&ctx, items), || build_tree(&ctx, items)))
}

struct TreeCtx<'a> {
    toggle_args: Option<&'a NodeArgs>,
    on_select: Option<Press>,
    pal: &'a Pal,
    k: &'a rune_kit::Kit,
    selected: Option<&'a str>,
    expanded: &'a HashSet<&'a str>,
    indent: f32,
}

fn collect_tree_rows(
    ctx: &TreeCtx<'_>,
    items: &[Data],
    depth: usize,
    count: &mut usize,
    out: &mut Vec<El>,
    on_toggle: &mut Option<Option<Press>>,
) {
    if depth >= MAX_TREE_DEPTH {
        return;
    }
    for item in items {
        if *count >= MAX_TREE_NODES {
            return;
        }
        *count += 1;
        let id = item.get("id").as_str().unwrap_or_default();
        let label = item.get("label").as_str().unwrap_or_default();
        let detail = item.get("detail").as_str().filter(|s| !s.is_empty());
        let badge_txt = item.get("badge").as_str().filter(|s| !s.is_empty());
        let icon_name = item.get("icon").as_str().filter(|s| !s.is_empty());
        let children = match item.get("children") {
            Data::List(c) if !c.is_empty() => Some(c.as_slice()),
            _ => None,
        };
        let expandable = item.get("expandable").as_bool() == Some(true) || children.is_some();
        let is_expanded = expandable && ctx.expanded.contains(id);
        let is_selected = ctx.selected == Some(id);

        let mut r = with_prefixed_key("tree-", id, |k| row().key(k))
            .role("treeitem")
            .label(label)
            .focus_selected(is_selected)
            .w_full()
            .h(26.0)
            .pl(6.0 + depth as f32 * ctx.indent)
            .pr(8.0)
            .gap(4.0)
            .center_y()
            .radius(4.0)
            .motion(Spring::NONE)
            .fill(if is_selected { ctx.pal.pressed } else { Color::TRANSPARENT })
            .hover(ctx.pal.hover);

        if expandable {
            let chevron = if is_expanded { "chevron-down" } else { "chevron-right" };
            let btn = el()
                .size(16.0, 16.0)
                .center()
                .radius(3.0)
                .child(rune_icon(named_icon(chevron), 12.0).color(ctx.pal.icon_muted));
            let btn = if let Some(a) = ctx.toggle_args
                && let Some(cb) =
                    on_toggle.get_or_insert_with(|| press_if_present(a, "onToggle")).as_ref()
            {
                cb.attach(
                    btn,
                    vec![
                        ("id", Data::String(id.to_owned())),
                        ("expanded", Data::Bool(!is_expanded)),
                    ],
                )
            } else {
                btn
            };
            r = r.child(btn);
        } else {
            r = r.child(el().size(16.0, 16.0));
        }

        if let Some(name) = icon_name {
            r = r.child(rune_icon(named_icon(name), 14.0).color(if is_selected { ctx.pal.icon } else { ctx.pal.icon_muted }));
        }
        r = r.child(
            text(label)
                .font(TextStyle::new(12.0, if is_selected { 530.0 } else { 440.0 }).lh(16.0))
                .color(ctx.pal.text)
                .truncate()
                .shrink()
                .min_w(0.0),
        );
        if let Some(d) = detail {
            r = r.child(
                text(d)
                    .font(TextStyle::new(11.0, 440.0).lh(14.0))
                    .color(ctx.pal.faint)
                    .truncate()
                    .shrink()
                    .min_w(0.0),
            );
        }
        if let Some(b) = badge_txt {
            r = r.child(badge_widget(ctx.k, b));
        }
        if let Some(cb) = &ctx.on_select {
            r = cb.attach(r, vec![("id", Data::String(id.to_owned()))]);
        }
        out.push(r);

        if is_expanded
            && let Some(kids) = children
        {
            collect_tree_rows(ctx, kids, depth + 1, count, out, on_toggle);
        }
    }
}