//! Data-display `ui.*` host nodes split from `ui_nodes.rs`: `badge`, `progressBar`, `table`, and `tree`.

use std::collections::HashSet;

use opencode_ui::palette::kit;
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{
    AnimRate, Color, El, IconSource, LoopSpec, Spring, TextStyle, col, el, icon as rune_icon, row,
    text,
};
use rune_kit::{Badge, BadgeVariant};
use rune_psychoscript::{Data, NodeArgs};

use super::{named_icon, p};

const MAX_TABLE_COLS: usize = 64;
const MAX_TABLE_ROWS: usize = 2_000;
const MAX_TREE_DEPTH: usize = 32;
const MAX_TREE_NODES: usize = 2_000;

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
            text(label.to_owned())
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
    let label = a.string("text").unwrap_or_default().to_owned();
    let variant_raw = a.string("variant");
    let icon_name = a.string("icon").filter(|s| !s.is_empty());
    let mono = a.flag("mono");
    let standard = a.flag("standard");
    let high_contrast = a.flag("highContrast");
    if variant_raw.is_none() && icon_name.is_none() && !mono && !standard && !high_contrast {
        return Ok(badge_widget(&k, &label));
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
        track = track.label(label.to_owned());
    }
    if indeterminate {
        let spec = LoopSpec::slide(1.4, [-1.0, 0.0], [3.0, 0.0]).fps(AnimRate::DEFAULT_ICON_FPS);
        let bar = el().w_frac(0.35).h_full().radius(r).fill(fill_color).looping(spec);
        track = track.child(bar);
    } else if frac > 0.0 {
        track = track.child(el().w_frac(frac).h_full().radius(r).fill(fill_color));
    }
    Ok(track)
}

struct TableCol {
    key: String,
    title: String,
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

fn apply_col_layout(mut cell: El, c: &TableCol) -> El {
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

pub(super) fn table(a: &mut NodeArgs) -> Result<El, String> {
    let pal = p(a);
    let Some(Data::List(raw_cols)) = a.data("columns") else {
        return Err("ui.table needs columns".into());
    };
    let cols: Vec<TableCol> = raw_cols
        .iter()
        .take(MAX_TABLE_COLS)
        .map(|c| TableCol {
            key: c.get("key").as_str().unwrap_or_default().to_owned(),
            title: c.get("title").as_str().unwrap_or_default().to_owned(),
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
    let row_key_field = a.string("rowKey").unwrap_or("id").to_owned();
    let sort_key = a.string("sortKey").map(str::to_owned);
    let sort_dir = a.string("sortDir").unwrap_or("asc");
    let selected_key = a.string("selectedKey").map(str::to_owned);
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
    for c in &cols {
        let is_sorted = sort_key.as_deref() == Some(c.key.as_str());
        let label = if is_sorted {
            let arrow = if sort_dir == "desc" { " ↓" } else { " ↑" };
            format!("{}{arrow}", c.title)
        } else {
            c.title.clone()
        };
        let mut cell = apply_col_layout(row().role("columnheader").center_y().gap(4.0), c).child(
            text(label)
                .font(TextStyle::new(11.0, 530.0).lh(14.0))
                .color(if is_sorted { pal.text } else { pal.muted })
                .truncate(),
        );
        if c.sortable {
            let next_dir = if is_sorted && sort_dir == "asc" { "desc" } else { "asc" };
            cell = a.on_press_with(
                cell.hover(pal.hover).radius(4.0),
                "onSort",
                vec![
                    ("key", Data::String(c.key.clone())),
                    ("dir", Data::String(next_dir.to_owned())),
                ],
            );
        }
        header = header.child(cell);
    }

    let mut out = col().role("table").w_full().child(header);
    let has_press = a.get("onRowPress").is_some();
    if let Some(Data::List(rows)) = a.data("rows") {
        for (idx, r) in rows.into_iter().take(MAX_TABLE_ROWS).enumerate() {
            let rk = cell_text(r.get(&row_key_field));
            let rk = if rk.is_empty() { idx.to_string() } else { rk };
            let selected = selected_key.as_deref() == Some(rk.as_str());
            let bg = if selected {
                pal.pressed
            } else if striped && idx % 2 == 1 {
                pal.layer1
            } else {
                Color::TRANSPARENT
            };
            let mut tr = with_prefixed_key("row-", &rk, |k| row().key(k))
                .role("row")
                .w_full()
                .h(row_h)
                .px(px)
                .gap(8.0)
                .center_y()
                .fill(bg)
                .motion(Spring::NONE)
                .border_sides([0.0, 0.0, 0.5, 0.0], pal.border_muted)
                .border_layout();
            if has_press {
                tr = tr.hover(pal.hover);
            }
            for c in &cols {
                let mut font = TextStyle::new(12.0, 440.0).lh(16.0);
                if c.mono {
                    font = font.mono();
                }
                let cell = apply_col_layout(row().role("cell").center_y(), c)
                    .child(text(cell_text(r.get(&c.key))).font(font).color(pal.text).truncate());
                tr = tr.child(cell);
            }
            if has_press {
                tr = a.on_press_with(
                    tr,
                    "onRowPress",
                    vec![
                        ("key", Data::String(rk)),
                        ("row", r),
                        ("index", Data::Integer(idx as i64)),
                    ],
                );
            }
            out = out.child(tr);
        }
    }
    Ok(out)
}

pub(super) fn tree(a: &mut NodeArgs) -> Result<El, String> {
    let pal = p(a);
    let k = kit(&pal);
    let Some(Data::List(items)) = a.data("items") else {
        return Err("ui.tree needs items".into());
    };
    let selected = a.string("selectedId").map(str::to_owned);
    let expanded: HashSet<String> = match a.data("expandedIds") {
        Some(Data::List(list)) => list.iter().filter_map(|d| d.as_str().map(str::to_owned)).collect(),
        _ => HashSet::new(),
    };
    let indent = a.number("indent").filter(|n| n.is_finite() && *n >= 0.0).unwrap_or(16.0).min(48.0) as f32;
    let mut rows = Vec::new();
    let mut count = 0usize;
    let ctx = TreeCtx { a, pal: &pal, k: &k, selected: selected.as_deref(), expanded: &expanded, indent };
    collect_tree_rows(&ctx, &items, 0, &mut count, &mut rows);
    Ok(col().role("tree").w_full().children(rows))
}

struct TreeCtx<'a> {
    a: &'a NodeArgs,
    pal: &'a opencode_ui::palette::Pal,
    k: &'a rune_kit::Kit,
    selected: Option<&'a str>,
    expanded: &'a HashSet<String>,
    indent: f32,
}

fn collect_tree_rows(ctx: &TreeCtx<'_>, items: &[Data], depth: usize, count: &mut usize, out: &mut Vec<El>) {
    if depth >= MAX_TREE_DEPTH {
        return;
    }
    for item in items {
        if *count >= MAX_TREE_NODES {
            return;
        }
        *count += 1;
        let id = item.get("id").as_str().unwrap_or_default().to_owned();
        let label = item.get("label").as_str().unwrap_or_default().to_owned();
        let detail = item.get("detail").as_str().filter(|s| !s.is_empty());
        let badge_txt = item.get("badge").as_str().filter(|s| !s.is_empty());
        let icon_name = item.get("icon").as_str().filter(|s| !s.is_empty());
        let children = match item.get("children") {
            Data::List(c) if !c.is_empty() => Some(c.as_slice()),
            _ => None,
        };
        let expandable = item.get("expandable").as_bool() == Some(true) || children.is_some();
        let is_expanded = expandable && ctx.expanded.contains(&id);
        let is_selected = ctx.selected == Some(id.as_str());

        let mut r = with_prefixed_key("tree-", &id, |k| row().key(k))
            .role("treeitem")
            .label(label.clone())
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
            let btn = ctx.a.on_press_with(
                btn,
                "onToggle",
                vec![("id", Data::String(id.clone())), ("expanded", Data::Bool(!is_expanded))],
            );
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
                text(d.to_owned())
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
        r = ctx.a.on_press_with(r, "onSelect", vec![("id", Data::String(id))]);
        out.push(r);

        if is_expanded
            && let Some(kids) = children
        {
            collect_tree_rows(ctx, kids, depth + 1, count, out);
        }
    }
}