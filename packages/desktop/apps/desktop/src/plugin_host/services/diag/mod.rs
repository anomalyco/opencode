//! Diagnostics: the app's memory, plugins' costs, the developer settings plugins read and set
//! (experiments, the animation clock, the tuning panel, memory diagnostics), and heap snapshot
//! captures. Memory diagnostics write one JSONL sample per interval from a thread of their own,
//! so they never wake the window.

#[cfg(not(target_arch = "wasm32"))]
mod heap;
#[cfg(not(target_arch = "wasm32"))]
mod memory;

use std::collections::BTreeMap;
#[cfg(feature = "perf-monitor")]
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_plugin_runtime::bindings::{Encoded, TypedCompleter, services::diagnostics as binding};
use opencode_plugin_spec as spec;
use serde_json::Value as Json;

use super::{
    Data, HostCtx, JsError, JsResult, Val, arg_val, data_to_val, method, snapshot, spec_half,
    with_app,
};
use crate::App;
use crate::plugin_host::cx::{self, Dep, Request};
use crate::plugin_host::vm::Vmx;

#[cfg(not(target_arch = "wasm32"))]
pub use memory::memory_log;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use memory::memory_log_active;

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn memory_log(_enabled: bool, _now_ms: i64) {}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn memory_log_active() -> bool {
    false
}

/// Local and beta builds: memory diagnostics and the motion tools. Matches `app::channel()` so
/// PR builds (`pr-*`, mapped to `Channel::Local`) do not disagree with `App.Channel`.
pub fn debug_build() -> bool {
    matches!(
        super::app::channel(),
        opencode_plugin_spec::Channel::Local | opencode_plugin_spec::Channel::Beta
    )
}

struct DiagnosticsHost {
    own: Rc<str>,
    is_privileged: bool,
}

impl binding::Service for DiagnosticsHost {
    fn memory(
        &self,
        _ctx: &mut HostCtx<'_>,
    ) -> JsResult<Encoded<Option<BTreeMap<String, serde_json::Value>>>> {
        if !debug_build() {
            return Ok(Encoded::Value(None));
        }
        let val = serde_json::from_str::<Json>(&crate::plugin_host::memory::report()).unwrap_or(Json::Null);
        let map: Option<BTreeMap<String, serde_json::Value>> = match val {
            Json::Object(m) => Some(m.into_iter().collect()),
            _ => None,
        };
        Ok(Encoded::Value(map))
    }

    fn metrics(
        &self,
        _ctx: &mut HostCtx<'_>,
        plugin_id: Option<String>,
    ) -> JsResult<Encoded<Option<spec::PluginMetrics>>> {
        with_app("Diagnostics.Metrics", |app| {
            let id = plugin_id.as_deref().unwrap_or(&self.own);
            let out = app.plugins.metrics(id).filter(|_| debug_build()).map(|m| {
                spec::PluginMetrics {
                    memory_kb: m.memory_kb,
                    render_us: m.render_us,
                    memo_hit_rate: m.memo_hit_rate,
                }
            });
            Ok(out.into())
        })
    }

    fn plugins(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Vec<String>>> {
        if !self.is_privileged {
            return Ok(vec![self.own.to_string()].into());
        }
        with_app("Diagnostics.Plugins", |app| {
            let ids: Vec<String> =
                app.plugins.running().map(|(_, p)| p.manifest.id.clone()).collect();
            Ok(ids.into())
        })
    }

    fn get(&self, ctx: &mut HostCtx<'_>, name: String) -> JsResult<Val> {
        cx::read(Dep::Dev(name.clone()));
        with_app("Diagnostics.Get", |app| Ok(data_to_val(ctx, &get(app, &name))))
    }

    fn set(&self, ctx: &mut HostCtx<'_>, name: String, value: Val) -> JsResult<()> {
        if !self.is_privileged {
            return Ok(());
        }
        let value = Data::from_val(ctx, value);
        if name == "memoryLog" {
            let now_ms = with_app("Diagnostics.Set", |app| Ok(*app.now_ms))?;
            memory_log(matches!(value, Data::Bool(true)), now_ms);
            crate::plugin_host::bump();
            return Ok(());
        }
        if debug_build() {
            cx::ask(&self.own, Request::Dev { name, value });
        }
        Ok(())
    }

    fn heap_snapshot_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        done: TypedCompleter<spec::SaveResult>,
    ) -> JsResult<()> {
        if !self.is_privileged {
            done.resolve(spec::SaveResult {
                path: None,
                error: Some("HeapSnapshotAsync requires a privileged or dev plugin tier".into()),
            });
            return Ok(());
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            heap::heap_snapshot(done)
        }
        #[cfg(target_arch = "wasm32")]
        {
            if cx::with_app(|_| ()).is_none() {
                return Err(JsError::runtime("Diagnostics.HeapSnapshotAsync needs a window"));
            }
            done.resolve(spec::SaveResult {
                path: None,
                error: Some("There is no downloads folder".into()),
            });
            Ok(())
        }
    }

    fn perf_export_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        done: TypedCompleter<spec::SaveResult>,
    ) -> JsResult<()> {
        let denied = || spec::SaveResult {
            path: None,
            error: Some("PerfExportAsync requires a privileged or dev plugin tier".into()),
        };
        if !self.is_privileged {
            done.resolve(denied());
            return Ok(());
        }
        let ran = cx::with_app(|app| {
            crate::shell::perf::start_export(app, done.into_raw());
        });
        if ran.is_none() {
            return Err(JsError::runtime("Diagnostics.PerfExportAsync needs a window"));
        }
        Ok(())
    }
}

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    let is_window_half = vmx.half.kind == crate::plugin_host::plugin::Kind::Window;
    let is_privileged = is_window_half && opencode_plugin_runtime::capabilities::is_privileged_tier(vmx.half.tier);
    binding::register(
        ctx,
        obj,
        spec_half(vmx.half.kind),
        Rc::new(DiagnosticsHost { own: vmx.half.id.clone(), is_privileged }),
    )?;
    // Available on EVERY build channel (local, dev, beta, prod); targets a window half only.
    method(ctx, obj, binding::KEY_PERF.as_str(), move |ctx, _| {
        if !is_window_half {
            return Ok(Val::NULL);
        }
        cx::read(Dep::Perf);
        let Some((pub_rev, snap)) = cx::with_app(|app| {
            (crate::shell::perf::pub_version(app), crate::shell::perf::snapshot_for_window(app))
        }) else {
            return Ok(Val::NULL);
        };
        let stamp = perf_snapshot_stamp(pub_rev, &snap);
        snapshot(ctx, "perf", stamp, |ctx| Ok(crate::shell::perf::snapshot::to_js_val(ctx, &snap)))
    });
    method(ctx, obj, binding::KEY_PERF_SUMMARY.as_str(), move |ctx, _| {
        if !is_window_half {
            return Ok(Val::NULL);
        }
        cx::read(Dep::Perf);
        let Some((pub_rev, snap)) = cx::with_app(|app| {
            (crate::shell::perf::pub_version(app), crate::shell::perf::snapshot_for_window(app))
        }) else {
            return Ok(Val::NULL);
        };
        let stamp = perf_snapshot_stamp(pub_rev, &snap);
        snapshot(ctx, "perf:summary", stamp, |ctx| {
            Ok(crate::shell::perf::snapshot::to_summary_js_val(ctx, &snap))
        })
    });
    #[cfg(feature = "perf-monitor")]
    let perf_plugin = vmx.half.id.clone();
    let perf_privileged = opencode_plugin_runtime::capabilities::is_privileged_tier(vmx.half.tier);
    method(ctx, obj, binding::KEY_PERF_CONTROL.as_str(), move |ctx, args| {
        if !is_window_half {
            return Ok(ctx.new_str("noWindow"));
        }
        if !perf_privileged {
            return Ok(ctx.new_str("denied"));
        }
        if cx::with_app(|_| ()).is_none() {
            return Ok(ctx.new_str("noWindow"));
        }
        let Some(action) = ctx.as_str(arg_val(args, 0)) else {
            return Ok(ctx.new_str("invalidAction"));
        };
        let arg1 = arg_val(args, 1);
        #[cfg(feature = "perf-monitor")]
        {
            let control = match action.as_str() {
                "capture" => {
                    if args.len() > 2 {
                        return Ok(ctx.new_str("invalidArgument"));
                    }
                    match ctx.as_str(arg1).as_deref() {
                        Some("live") => crate::shell::perf::Control::Resume,
                        Some("armed") => crate::shell::perf::Control::Arm,
                        Some("frozen") => crate::shell::perf::Control::Freeze,
                        _ => return Ok(ctx.new_str("invalidArgument")),
                    }
                }
                "clear" => {
                    if args.len() > 2 || !arg1.is_nullish() {
                        return Ok(ctx.new_str("invalidArgument"));
                    }
                    crate::shell::perf::Control::Clear
                }
                _ => return Ok(ctx.new_str("invalidAction")),
            };
            cx::ask(&perf_plugin, Request::PerfControl(control));
            Ok(ctx.new_str("queued"))
        }
        #[cfg(not(feature = "perf-monitor"))]
        {
            match action.as_str() {
                "capture" => {
                    if args.len() > 2
                        || !matches!(ctx.as_str(arg1).as_deref(), Some("live" | "armed" | "frozen"))
                    {
                        return Ok(ctx.new_str("invalidArgument"));
                    }
                }
                "clear" => {
                    if args.len() > 2 || !arg1.is_nullish() {
                        return Ok(ctx.new_str("invalidArgument"));
                    }
                }
                _ => return Ok(ctx.new_str("invalidAction")),
            }
            Ok(ctx.new_str("noWindow"))
        }
    });
    Ok(())
}

#[cfg(feature = "perf-monitor")]
fn perf_snapshot_stamp(pub_rev: u64, snap: &crate::shell::perf::snapshot::PerfSnapshot) -> u64 {
    use crate::shell::perf::snapshot::{PerfActivity, capture_str};
    let mut h = std::hash::DefaultHasher::new();
    pub_rev.hash(&mut h);
    snap.window.revision.hash(&mut h);
    snap.window.observed.hash(&mut h);
    capture_str(snap.window.capture).hash(&mut h);
    match snap.window.activity {
        PerfActivity::Unknown => 0u8.hash(&mut h),
        PerfActivity::Rest => 1u8.hash(&mut h),
        PerfActivity::Idle => 2u8.hash(&mut h),
        PerfActivity::Active { drawn_hz } => (3u8, drawn_hz.to_bits()).hash(&mut h),
        PerfActivity::PhantomWake { unchanged_hz } => (4u8, unchanged_hz.to_bits()).hash(&mut h),
    }
    snap.window.latency.count.hash(&mut h);
    snap.process.revision.hash(&mut h);
    snap.process.status.as_str().hash(&mut h);
    h.finish()
}

#[cfg(not(feature = "perf-monitor"))]
fn perf_snapshot_stamp(pub_rev: u64, _snap: &crate::shell::perf::snapshot::PerfSnapshot) -> u64 {
    pub_rev
}

/// What `Diagnostics.Get(name)` answers now.
pub fn get(app: &App, name: &str) -> Data {
    use session_view::knobs::SOURCES_ICONS;
    let k = &app.diag.knobs;
    let on = |v: f32| v > 0.5;
    let word = |s: &str| Data::String(s.to_owned());
    match name {
        "media.enabled" => word(if app.settings.transcript_media() { "on" } else { "off" }),
        "media.indexed" => Data::Bool(app.active_session_id().is_some_and(|sid| crate::session::media::index(app, sid).is_some())),
        "sources.enabled" => word(if app.settings.sources() { "on" } else { "off" }),
        "find.previews.enabled" => word(if app.settings.find_previews() { "on" } else { "off" }),
        "sources.icons" => word(if on(k.get(&SOURCES_ICONS)) { "site" } else { "letters" }),
        "perf.seed" => crate::shell::perf::seed_view_data(app),
        _ if !debug_build() => Data::Nil,
        "speed" => Data::Number(f64::from(k.get(&crate::knobs::SPEED))),
        "slow" => Data::Bool(on(k.get(&crate::knobs::SLOW))),
        "knobs" => Data::Bool(k.open),
        #[cfg(not(target_arch = "wasm32"))]
        "memoryLog" => word(memory::log_word()),
        #[cfg(target_arch = "wasm32")]
        "memoryLog" => word("off"),
        "direction" => word(match opencode_i18n::direction() {
            opencode_i18n::Direction::Ltr => "ltr",
            opencode_i18n::Direction::Rtl => "rtl",
        }),
        "forceFocus" => Data::Bool(app.plugins.force_focus),
        _ => Data::Nil,
    }
}

/// [`Request::Dev`]: a developer tool asked for.
pub fn apply(app: &mut App, name: &str, value: Data, tx: &mut rune::Tx) {
    tx.instant();
    match (name, value) {
        ("speed", Data::Number(x)) => app.diag.knobs.set(&crate::knobs::SPEED, x as f32),
        ("speed", Data::Integer(x)) => app.diag.knobs.set(&crate::knobs::SPEED, x as f32),
        ("slow", Data::Bool(on)) => app.diag.knobs.set(&crate::knobs::SLOW, if on { 1.0 } else { 0.0 }),
        ("knobs", Data::Bool(open)) if open != app.diag.knobs.open => {
            crate::knobs::toggle(app, tx);
        }
        ("components", _) => tx.open_playground(),
        ("direction", Data::String(d)) => opencode_i18n::set_direction(if d == "rtl" {
            opencode_i18n::Direction::Rtl
        } else {
            opencode_i18n::Direction::Ltr
        }),
        ("forceFocus", Data::Bool(on)) => app.plugins.force_focus = on,
        _ => {}
    }
}


/// `toISOString()` of `ms` since the epoch: `2026-11-08T12:34:56.789Z`.
#[cfg(not(target_arch = "wasm32"))]
fn iso(ms: i64) -> String {
    let (days, rem) = (ms.div_euclid(86_400_000), ms.rem_euclid(86_400_000));
    // Civil from days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3_600_000,
        rem / 60_000 % 60,
        rem / 1000 % 60,
        rem % 1000
    )
}

/// [`iso`] without `:` and `.`, for file names (`.replace(/[:.]/g, "")`).
#[cfg(not(target_arch = "wasm32"))]
fn stamp(ms: i64) -> String {
    iso(ms).replace([':', '.'], "")
}
