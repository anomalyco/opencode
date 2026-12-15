//! OpenCode Go usage meter shared by the model picker's OpenCode header and Settings -> Providers
//! (`packages/app/src/usage/go-meter.tsx`, `go-meter.css`, `limits.ts`, `format.ts`,
//! `opencode#66849`, `opencode#68413`).

use opencode_kit::json::lenient::{
    KeyStr, StrictIgnored, StrictLenientBool, StrictLenientF64, strict_map,
};
use rune::{El, LocalTime, TextStyle, Transition, Tx, col, el, row, text};
use serde_json::Value;

use crate::focus::FocusExt as _;
use crate::palette::Pal;
use crate::popover::{self as pop, MENU};
use crate::style::{UI, moment};

/// One OpenCode Go allowance window (`UsageLimitsGo` window).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GoWindow {
    pub percent: f64,
    pub limited: bool,
    pub resets_at: i64,
}

/// OpenCode Go allowance across the 5-hour rolling, weekly, and monthly windows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GoUsage {
    pub rolling: GoWindow,
    pub weekly: GoWindow,
    pub monthly: GoWindow,
}

/// One Go window row in display order (`goRows`, `usage/limits.ts`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GoRow {
    pub window: GoWindowKind,
    pub meter: GoWindow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoWindowKind {
    Rolling,
    Weekly,
    Monthly,
}

/// What the Go meter says: the highest window's percent, or when Go serves requests again
/// (`GoMeter` in `usage/limits.ts:133-149`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GoMeterStatus {
    Used { percent: f64 },
    Limited { resets_at: i64 },
}

// 7 dashes of 2x4 separated by 2px gaps over a 2px weekly bar separated by 2px (`go-meter.tsx:10-18`).
const DASHES: usize = 7;
const BAR_W: f32 = (DASHES * 4 - 2) as f32; // 26px
const DASH_H: f32 = 4.0;
const BAR_H: f32 = DASH_H + 4.0; // 8px
const POPOVER_MIN_W: f32 = 288.0;

const TRIGGER_TEXT: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0).features("\"tnum\", \"lnum\"");
const RESET_TEXT: TextStyle = TextStyle::new(11.0, 530.0).lh(16.0).tracking(0.05);
const PERCENT_TEXT: TextStyle = TextStyle::new(11.0, 530.0).lh(11.0).features("\"tnum\", \"lnum\"");

fn parse_window(v: &Value) -> Option<GoWindow> {
    Some(GoWindow {
        percent: v.get("percent")?.as_f64()?,
        limited: v.get("limited")?.as_bool()?,
        resets_at: v.get("resetsAt")?.as_f64()? as i64,
    })
}

/// Parses the `go` allowance object from a `GET /api/experimental/usage/limits` response.
pub fn parse_go_usage(raw: &Value) -> Option<GoUsage> {
    let body = if raw.get("workspace").is_none() {
        raw.get("data").unwrap_or(raw)
    } else {
        raw
    };
    let go = body.get("go")?;
    Some(GoUsage {
        rolling: parse_window(go.get("rolling")?)?,
        weekly: parse_window(go.get("weekly")?)?,
        monthly: parse_window(go.get("monthly")?)?,
    })
}

struct WireGoWindow(Option<GoWindow>);

strict_map!('de, WireGoWindow, WireGoWindow(None), |map| {
    let (mut percent, mut limited, mut resets_at) = (None, None, None);
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "percent" => percent = map.next_value::<StrictLenientF64>()?.0,
            "limited" => limited = map.next_value::<StrictLenientBool>()?.0,
            "resetsAt" => resets_at = map.next_value::<StrictLenientF64>()?.0.map(|f| f as i64),
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(WireGoWindow(match (percent, limited, resets_at) {
        (Some(percent), Some(limited), Some(resets_at)) => {
            Some(GoWindow { percent, limited, resets_at })
        }
        _ => None,
    }))
});

struct WireGoUsage(Option<GoUsage>);

strict_map!('de, WireGoUsage, WireGoUsage(None), |map| {
    let (mut rolling, mut weekly, mut monthly) = (None, None, None);
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "rolling" => rolling = map.next_value::<WireGoWindow>()?.0,
            "weekly" => weekly = map.next_value::<WireGoWindow>()?.0,
            "monthly" => monthly = map.next_value::<WireGoWindow>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(WireGoUsage(match (rolling, weekly, monthly) {
        (Some(rolling), Some(weekly), Some(monthly)) => Some(GoUsage { rolling, weekly, monthly }),
        _ => None,
    }))
});

struct WireLimitsBody(Option<GoUsage>);

strict_map!('de, WireLimitsBody, WireLimitsBody(None), |map| {
    let mut go = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "go" {
            go = map.next_value::<WireGoUsage>()?.0;
        } else {
            map.next_value::<StrictIgnored>()?;
        }
    }
    Ok(WireLimitsBody(go))
});

struct WireLimitsRoot(Option<GoUsage>);

strict_map!('de, WireLimitsRoot, WireLimitsRoot(None), |map| {
    let mut has_workspace = false;
    let mut data_go: Option<Option<GoUsage>> = None;
    let mut top_go = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "workspace" => {
                has_workspace = true;
                map.next_value::<StrictIgnored>()?;
            }
            "data" => data_go = Some(map.next_value::<WireLimitsBody>()?.0),
            "go" => top_go = map.next_value::<WireGoUsage>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    let go = if has_workspace {
        top_go
    } else {
        match data_go {
            Some(inner) => inner,
            None => top_go,
        }
    };
    Ok(WireLimitsRoot(go))
});

/// Streams the `go` allowance object from `GET /api/experimental/usage/limits` JSON bytes without
/// building a `serde_json::Value` DOM.
pub fn parse_go_usage_bytes(bytes: &[u8]) -> Result<Option<GoUsage>, String> {
    opencode_kit::json::from_slice::<WireLimitsRoot>(bytes)
        .map(|v| v.0)
        .map_err(|e| e.to_string())
}

/// The Go allowance's windows, shortest first (`goRows`, `usage/limits.ts:129-131`).
pub fn go_rows(go: &GoUsage) -> [GoRow; 3] {
    [
        GoRow { window: GoWindowKind::Rolling, meter: go.rolling },
        GoRow { window: GoWindowKind::Weekly, meter: go.weekly },
        GoRow { window: GoWindowKind::Monthly, meter: go.monthly },
    ]
}

/// The Go meter summary (`goMeter`, `usage/limits.ts:142-149`): Go refuses requests until the last
/// limited window resets; otherwise reads the highest window's percentage.
pub fn go_meter(go: &GoUsage) -> GoMeterStatus {
    let rows = go_rows(go);
    let mut latest_reset: Option<i64> = None;
    let mut max_percent = 0.0_f64;
    for row in rows {
        if row.meter.limited {
            latest_reset = Some(latest_reset.map_or(row.meter.resets_at, |cur| cur.max(row.meter.resets_at)));
        }
        if row.meter.percent > max_percent {
            max_percent = row.meter.percent;
        }
    }
    match latest_reset {
        Some(resets_at) => GoMeterStatus::Limited { resets_at },
        None => GoMeterStatus::Used { percent: max_percent },
    }
}

/// How long until a reset, to the minute (`format.duration`, `usage/format.ts:40-53`).
pub fn format_duration(until_ms: i64, now_ms: i64) -> String {
    let minutes = ((until_ms - now_ms).div_euclid(60_000)).max(1);
    if minutes >= 1_440 {
        return opencode_i18n::t!("usage.duration.days", days = minutes / 1_440, hours = (minutes % 1_440) / 60);
    }
    if minutes >= 60 {
        return opencode_i18n::t!("usage.duration.hours", hours = minutes / 60, minutes = minutes % 60);
    }
    opencode_i18n::t!("usage.duration.minutes", minutes = minutes)
}

/// A reset time within the next day as a time of day alone, else short month/day + time
/// (`format.clock`, `usage/format.ts:55`).
pub fn format_clock(at_ms: i64, now_ms: i64) -> String {
    let style = if at_ms - now_ms < 86_400_000 {
        opencode_i18n::date::Style::Time
    } else {
        opencode_i18n::date::Style::MonthDayTime
    };
    opencode_i18n::date::format(style, moment(LocalTime::at(at_ms)))
}

fn window_label(kind: GoWindowKind) -> &'static str {
    match kind {
        GoWindowKind::Rolling => opencode_i18n::t!("usage.go.window.rolling"),
        GoWindowKind::Weekly => opencode_i18n::t!("usage.go.window.weekly"),
        GoWindowKind::Monthly => opencode_i18n::t!("usage.go.window.monthly"),
    }
}

/// The 26x8 Go meter trigger button (`GoMeter`, `go-meter.tsx:25-50`).
#[inline]
pub fn trigger<S: 'static>(
    p: &Pal,
    key: &'static str,
    go: &GoUsage,
    now_ms: i64,
    open: bool,
    on_press: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    trigger_shell(p, key, go, now_ms, open).on_press(on_press)
}

fn trigger_shell(p: &Pal, key: &'static str, go: &GoUsage, now_ms: i64, open: bool) -> El {
    let rows = go_rows(go);
    let status = go_meter(go);
    let (limited, status_text) = match status {
        GoMeterStatus::Limited { resets_at } => (
            true,
            opencode_i18n::t!("usage.go.meter.resets", time = format_clock(resets_at, now_ms)),
        ),
        GoMeterStatus::Used { percent } => (
            false,
            opencode_i18n::t!("usage.go.used", percent = percent.round() as i64),
        ),
    };
    let aria = opencode_i18n::t!("usage.go.meter.label", status = status_text.as_str());
    let ink = if limited { p.v2.danger.fg } else { p.muted };
    row()
        .key(key)
        .role("button")
        .label(aria)
        .h(20.0)
        .px(8.0)
        .gap(6.0)
        .center_y()
        .radius(4.0)
        .focusable(true)
        .focus_inset(p)
        .fill(if open { p.hover } else { rune::Color::TRANSPARENT })
        .hover(p.hover)
        .press(p.pressed)
        .transition(Transition::none())
        .child(bars(p, rows[0].meter, rows[1].meter))
        .child(text(status_text).font(TRIGGER_TEXT).color(ink).shrink().truncate())
}

/// The 5-hour window as 7 dashes (2x4, 2px gap) over the weekly window as a solid 2px bar
/// (`GoMeterBars`, `go-meter.tsx:92-120`).
fn bars(p: &Pal, rolling: GoWindow, weekly: GoWindow) -> El {
    let filled = if rolling.percent > 0.0 {
        ((rolling.percent.min(100.0) / 100.0) * DASHES as f64).round().max(1.0) as usize
    } else {
        0
    };
    let weekly_w = ((weekly.percent.min(100.0) / 100.0) * BAR_W as f64).round() as f32;
    let rolling_fill = if rolling.limited { p.v2.danger.fg } else { p.v2.bg_inverse };
    let weekly_fill = if weekly.limited { p.v2.danger.fg } else { p.v2.bg_inverse };
    let dashes = row().key("rolling").h(DASH_H).gap(2.0).children((0..DASHES).map(|i| {
        el().key(format!("d-{i}")).size(2.0, DASH_H).fill(if i < filled { rolling_fill } else { p.q.layer4 })
    }));
    let week = el().key("weekly").size(BAR_W, 2.0).fill(p.q.layer4).child(
        el().key("fill").size(weekly_w, 2.0).fill(weekly_fill),
    );
    col().key("go-meter-bars").size(BAR_W, BAR_H).gap(2.0).child(dashes).child(week)
}

/// Progress track shared with Usage dialog (`Track`, `usage/dialog.tsx:545-555`, `go-meter.tsx:70`).
fn track(p: &Pal, percent: f64, limited: bool) -> El {
    let frac = (percent / 100.0).clamp(0.0, 1.0) as f32;
    let fill = if limited { p.v2.danger.fg } else { p.v2.bg_inverse };
    let bar_w = (POPOVER_MIN_W - 24.0).max(120.0);
    el().key("track").w_full().h(8.0).radius(2.0).fill(p.layer3).clip_soft(0.0).child(
        el().key("fill").w((bar_w * frac).round()).h(8.0).fill(fill),
    )
}

/// The Go usage popover menu (`go-meter.tsx:54-81`, `go-meter.css:51-60`).
#[inline]
pub fn popover<S: 'static>(
    p: &Pal,
    key: &'static str,
    go: &GoUsage,
    now_ms: i64,
    view_all_active: bool,
    on_hover_view_all: impl Fn(&mut S) + 'static,
    on_view_all: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let body = popover_rows_body(p, go, now_ms).child(pop::option::<S>(
        p,
        MENU,
        pop::Opt::new("go-view-all", opencode_i18n::t!("usage.go.viewAll")).active(view_all_active),
        on_hover_view_all,
        on_view_all,
    ));
    pop::surface::<S>(p, MENU, key, opencode_i18n::t!("usage.section.go"))
        .min_w(POPOVER_MIN_W)
        .px(MENU.inset)
        .child(body)
}

fn popover_rows_body(p: &Pal, go: &GoUsage, now_ms: i64) -> El {
    let rows = go_rows(go);
    let mut body = col().key("go-meter-body").w_full().py(MENU.inset);
    body = body.child(
        row().key("go-label").h(20.0).w_full().px(12.0).center_y()
            .child(text(opencode_i18n::t!("usage.section.go").to_owned()).font(pop::HEADER).color(p.faint)),
    );
    for r in rows {
        let used = opencode_i18n::t!("usage.go.used", percent = r.meter.percent.round() as i64);
        let resets = opencode_i18n::t!("usage.go.resetsIn", duration = format_duration(r.meter.resets_at, now_ms));
        let pct_ink = if r.meter.limited { p.v2.danger.fg } else { p.faint };
        let row_key = match r.window {
            GoWindowKind::Rolling => "go-rolling",
            GoWindowKind::Weekly => "go-weekly",
            GoWindowKind::Monthly => "go-monthly",
        };
        body = body.child(
            col().key(row_key).w_full()
                .child(
                    row().key("head").h(24.0).w_full().pl(12.0).pr(6.0).gap(8.0).center_y()
                        .child(text(window_label(r.window).to_owned()).font(UI).color(p.text).grow(1.0).shrink().min_w(0.0).truncate())
                        .child(text(used).font(PERCENT_TEXT).color(pct_ink)),
                )
                .child(
                    col().key("detail").w_full().pl(12.0).pr(6.0).pb(8.0).gap(6.0)
                        .child(track(p, r.meter.percent, r.meter.limited))
                        .child(text(resets).font(RESET_TEXT).color(p.faint)),
                ),
        );
    }
    body.child(el().key("go-sep").w_full().py(4.0).px(4.0).child(pop::divider(p, "rule")))
}
