//! Desktop-scoped `rune-kit` widget wrappers requiring `App::later` (`ui.chart`).
//! Pending `onHover` callbacks coalesce per `(window, chart_key)` inside a window-scoped
//! `CHART_HOVER` `Slot` (dropped automatically on window teardown; zero global `thread_local!`).

// `deny` instead of `forbid`: `split` uses `#[rune::split]` which expands `#[allow(unsafe_code)]`.
#![deny(unsafe_code)]

use std::cell::RefCell;

use opencode_kernel::Slot;
use rune::shape::{LineCap, Shape};
use rune::{Color, El, Tx, el};
use rune_kit::{BarChart, LineChart};
use rune_psychoscript::{Data, NodeArgs};
use rustc_hash::FxHashMap;

use super::canvas::parse_color;
use super::surface::press_if_present;
use crate::App;
use crate::palette::{kit, pal};

mod split;

const MAX_CHART_SERIES: usize = 16;
const MAX_CHART_POINTS: usize = 2_000;
const MAX_PENDING_CHARTS: usize = 64;

type HoverTask = Box<dyn FnOnce(&mut App, &mut Tx)>;

#[derive(Default)]
pub(crate) struct ChartHoverSlot {
    pending: RefCell<FxHashMap<String, HoverTask>>,
    scheduled: std::cell::Cell<bool>,
}

/// Per-window slot coalescing `ui.chart` `onHover` callbacks by chart key (dropped on teardown).
pub(crate) static CHART_HOVER: Slot<ChartHoverSlot> = Slot::new();

fn schedule_hover(app: &App, chart_key: String, task: HoverTask) {
    let Some(slot) = app.kernel.slots.try_untracked(&CHART_HOVER) else { return };
    {
        let mut map = slot.pending.borrow_mut();
        if !map.contains_key(&chart_key) && map.len() >= MAX_PENDING_CHARTS {
            return;
        }
        map.insert(chart_key, task);
    }
    if !slot.scheduled.replace(true) {
        app.later(Box::new(|s: &mut App, tx: &mut Tx| {
            let tasks: Vec<HoverTask> = {
                let Some(slot) = s.kernel.slots.try_untracked(&CHART_HOVER) else { return };
                slot.scheduled.set(false);
                slot.pending.borrow_mut().drain().map(|(_, t)| t).collect()
            };
            for run in tasks {
                run(s, tx);
            }
        }));
    }
}

fn as_f32(d: &Data) -> Option<f32> {
    let f = d.as_f64().or_else(|| d.as_i64().map(|n| n as f64))? as f32;
    f.is_finite().then_some(f)
}

struct SeriesSpec {
    name: String,
    values: Vec<f32>,
    color: Option<Color>,
}

fn parse_series(a: &NodeArgs, dark: bool) -> Vec<SeriesSpec> {
    let Some(Data::List(raw)) = a.data("series") else {
        return Vec::new();
    };
    raw.iter()
        .take(MAX_CHART_SERIES)
        .enumerate()
        .map(|(i, s)| {
            let name = s
                .get("name")
                .as_str()
                .filter(|n| !n.is_empty())
                .map_or_else(|| format!("Series {}", i + 1), str::to_owned);
            // Preserve index alignment with `labels` by mapping non-finite entries to `0.0` instead of dropping.
            let values = match s.get("values") {
                Data::List(vs) => vs.iter().take(MAX_CHART_POINTS).map(|v| as_f32(v).unwrap_or(0.0)).collect(),
                _ => Vec::new(),
            };
            let color = parse_color(s.get("color"), dark);
            SeriesSpec { name, values, color }
        })
        .collect()
}

fn parse_range(a: &NodeArgs) -> Option<(f32, f32)> {
    let Data::List(r) = a.data("range")? else { return None };
    if r.len() < 2 {
        return None;
    }
    let (lo, hi) = (as_f32(&r[0])?, as_f32(&r[1])?);
    (hi > lo).then_some((lo, hi))
}

fn sparkline(series: &[SeriesSpec], range: Option<(f32, f32)>, height: f32, default_color: Color) -> El {
    let (mut lo, mut hi) = range.unwrap_or((f32::INFINITY, f32::NEG_INFINITY));
    if range.is_none() {
        for s in series {
            for &v in &s.values {
                lo = lo.min(v);
                hi = hi.max(v);
            }
        }
        if !lo.is_finite() || !hi.is_finite() || (hi - lo).abs() < 1e-6 {
            lo = 0.0;
            hi = 1.0;
        }
    }
    let span = (hi - lo).max(1e-6);
    let mut shape = Shape::new().view_box(100.0, 100.0);
    for s in series {
        if s.values.len() < 2 {
            continue;
        }
        let n = (s.values.len() - 1) as f32;
        let pts: Vec<[f32; 2]> = s
            .values
            .iter()
            .enumerate()
            .map(|(i, &v)| {
                let x = (i as f32 / n) * 100.0;
                let y = 94.0 - ((v - lo) / span).clamp(0.0, 1.0) * 88.0;
                [x, y]
            })
            .collect();
        shape = shape.stroke_with(pts, false, 1.5, LineCap::Round, s.color.unwrap_or(default_color));
    }
    el().role("img").w_full().h(height).shape(shape)
}

pub fn chart(a: &mut NodeArgs) -> Result<El, String> {
    split::chart(a)
}

fn chart_impl(a: &mut NodeArgs) -> Result<El, String> {
    let p = *pal(a.dark());
    let k = kit(&p);
    let kind = a.string("kind").unwrap_or("line");
    let height = a
        .number("height")
        .and_then(|h| { let f = h as f32; (f.is_finite() && f > 0.0).then_some(f) })
        .unwrap_or(if kind == "sparkline" { 28.0 } else { 180.0 })
        .clamp(12.0, 1200.0);
    let series = parse_series(a, p.dark);
    let range = parse_range(a);
    let key = a.string("key").unwrap_or("chart").to_owned();
    let labels: Vec<String> = match a.data("labels") {
        Some(Data::List(ls)) => ls
            .iter()
            .take(MAX_CHART_POINTS)
            .map(|d| d.as_str().unwrap_or_default().to_owned())
            .collect(),
        _ => Vec::new(),
    };
    let hovered = a
        .number("hoveredIndex")
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map(|n| n as usize);
    let on_hover = press_if_present(a, "onHover");

    match kind {
        "sparkline" => Ok(sparkline(&series, range, height, p.v2.icon_accent)),
        "bar" => {
            let mut c = BarChart::new(key.clone()).height(height);
            if a.flag("horizontal") {
                c = c.horizontal();
            }
            if let Some((lo, hi)) = range {
                c = c.range(lo, hi);
            }
            if let Some(first) = series.first() {
                if let Some(col) = first.color {
                    c = c.color(col);
                }
                for (i, &v) in first.values.iter().enumerate() {
                    let lbl = labels.get(i).cloned().unwrap_or_else(|| format!("{}", i + 1));
                    c = c.bar(lbl, v);
                }
            }
            c = c.hovered(hovered);
            if let Some(cb) = on_hover {
                let hover_key = key;
                c = c.on_hover(move |app: &mut App, idx: Option<usize>| {
                    let cb = cb.clone();
                    schedule_hover(app, hover_key.clone(), Box::new(move |s: &mut App, tx: &mut Tx| {
                        cb.run(s, tx, vec![("index", idx.map_or(Data::Nil, |i| Data::Integer(i as i64)))]);
                    }));
                });
            }
            Ok(c.build(&k))
        }
        _ => {
            let mut c = LineChart::new(key.clone()).height(height);
            if !labels.is_empty() {
                c = c.labels(labels);
            }
            if let Some((lo, hi)) = range {
                c = c.range(lo, hi);
            }
            for s in series {
                c = match s.color {
                    Some(col) => c.series_colored(s.name, s.values, col),
                    None => c.series(s.name, s.values),
                };
            }
            c = c.hovered(hovered);
            if let Some(cb) = on_hover {
                let hover_key = key;
                c = c.on_hover(move |app: &mut App, idx: Option<usize>| {
                    let cb = cb.clone();
                    schedule_hover(app, hover_key.clone(), Box::new(move |s: &mut App, tx: &mut Tx| {
                        cb.run(s, tx, vec![("index", idx.map_or(Data::Nil, |i| Data::Integer(i as i64)))]);
                    }));
                });
            }
            Ok(c.build(&k))
        }
    }
}