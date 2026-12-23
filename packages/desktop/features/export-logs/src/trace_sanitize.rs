//! Strict `rune.perf.v1` allowlist sanitizer for external `Downloads/opencode-perf-*.json` traces.
//!
//! Validates `schema == "rune.perf.v1"`, rebuilds the document from an explicit allowlist of known
//! perf/diagnostic keys and types (dropping any unrecognized user fields), bounds array/map/string
//! sizes, and runs [`super::redact::Redactor::redact_json`] across every retained string.

#[cfg(feature = "perf-monitor")]
use rune_perf_monitor::EXPORT_SCHEMA_VERSION;
#[cfg(not(feature = "perf-monitor"))]
const EXPORT_SCHEMA_VERSION: &str = "rune.perf.v1";
use serde_json::{Map, Value};

use super::redact::Redactor;

const MAX_TRACE_STR_BYTES: usize = 128;
const MAX_TRACE_DICT_ITEMS: usize = 64;
const MAX_TRACE_SPIKES: usize = 64;
const MAX_TRACE_MAP_KEYS: usize = 256;
const MAX_TRACE_MEM_ROWS: usize = 10_000;
const MAX_TRACE_FRAME_ROWS: usize = 20_000;
const MAX_TRACE_COLS: usize = 32;
const MAX_TRACE_STAMPS: usize = 512;

/// Validates and rebuilds a `rune.perf.v1` JSON trace strictly from allowlisted fields, then
/// scrubs every remaining string via `redactor`.
pub(super) fn sanitize_perf_v1_trace(val: Value, redactor: &Redactor) -> Option<Value> {
    let obj = val.as_object()?;
    if obj.get("schema").and_then(Value::as_str) != Some(EXPORT_SCHEMA_VERSION) {
        return None;
    }

    let mut out = Map::new();
    out.insert("schema".into(), Value::String(EXPORT_SCHEMA_VERSION.to_owned()));
    if let Some(ts) = obj.get("exportedAt").and_then(|v| opt_str(v, 48)) {
        out.insert("exportedAt".into(), ts);
    }
    if let Some(meta) = obj.get("meta").and_then(sanitize_meta) {
        out.insert("meta".into(), meta);
    }
    if let Some(dicts) = obj.get("dictionaries").and_then(sanitize_dictionaries) {
        out.insert("dictionaries".into(), dicts);
    }
    if let Some(summary) = obj.get("summary").and_then(sanitize_summary) {
        out.insert("summary".into(), summary);
    }
    if let Some(fp) = obj.get("fastPaths").and_then(sanitize_fast_paths) {
        out.insert("fastPaths".into(), fp);
    }
    if let Some(spikes) = obj.get("spikes").and_then(sanitize_spikes) {
        out.insert("spikes".into(), spikes);
    }
    if let Some(memory) = obj.get("memory").and_then(sanitize_memory) {
        out.insert("memory".into(), memory);
    }
    if let Some(frames) = obj.get("frames").and_then(sanitize_frames) {
        out.insert("frames".into(), frames);
    }
    if let Some(diag) = obj.get("diagnostics").and_then(sanitize_diagnostics) {
        out.insert("diagnostics".into(), diag);
    }
    if let Some(stamps) = obj.get("pluginDepStamps").and_then(sanitize_dep_stamps) {
        out.insert("pluginDepStamps".into(), stamps);
    }

    let mut clean = Value::Object(out);
    redactor.redact_json(&mut clean);
    Some(clean)
}

fn bounded_str(v: &Value, max_bytes: usize) -> Option<Value> {
    let s = v.as_str()?;
    let end = s.floor_char_boundary(s.len().min(max_bytes));
    Some(Value::String(s[..end].to_owned()))
}

fn opt_str(v: &Value, max_bytes: usize) -> Option<Value> {
    if v.is_null() { Some(Value::Null) } else { bounded_str(v, max_bytes) }
}

fn opt_num(v: &Value) -> Option<Value> {
    (v.is_number() || v.is_null()).then(|| v.clone())
}

fn pick_nums(src: &Map<String, Value>, keys: &[&str], dst: &mut Map<String, Value>) {
    for &k in keys {
        if let Some(v) = src.get(k).filter(|v| v.is_number()) {
            dst.insert(k.to_owned(), v.clone());
        }
    }
}

fn pick_opt_nums(src: &Map<String, Value>, keys: &[&str], dst: &mut Map<String, Value>) {
    for &k in keys {
        if let Some(v) = src.get(k).and_then(opt_num) {
            dst.insert(k.to_owned(), v);
        }
    }
}

fn pick_strs(src: &Map<String, Value>, keys: &[&str], max_bytes: usize, dst: &mut Map<String, Value>) {
    for &k in keys {
        if let Some(v) = src.get(k).and_then(|v| bounded_str(v, max_bytes)) {
            dst.insert(k.to_owned(), v);
        }
    }
}

fn str_array(v: &Value, max_items: usize, max_bytes: usize) -> Option<Value> {
    let items: Vec<Value> = v
        .as_array()?
        .iter()
        .take(max_items)
        .filter_map(|item| bounded_str(item, max_bytes))
        .collect();
    Some(Value::Array(items))
}

fn allowlisted_num_map(
    v: &Value,
    keys: impl IntoIterator<Item = &'static str>,
) -> Option<Value> {
    let src = v.as_object()?;
    let mut dst = Map::new();
    for k in keys {
        if let Some(val) = src.get(k).filter(|val| val.is_number()) {
            dst.insert(k.to_owned(), val.clone());
        }
    }
    Some(Value::Object(dst))
}

#[cfg(feature = "perf-monitor")]
fn no_armed_subreason_keys() -> impl IntoIterator<Item = &'static str> {
    rune_perf_monitor::PoseNoArmedReason::ALL
        .into_iter()
        .map(rune_perf_monitor::PoseNoArmedReason::as_str)
}

#[cfg(not(feature = "perf-monitor"))]
fn no_armed_subreason_keys() -> impl IntoIterator<Item = &'static str> {
    [
        "not_captured",
        "not_scrollable",
        "no_direct_surface",
        "not_yet_committed",
        "invalidated",
        "reconciling",
        "disabled",
        "other",
    ]
}

#[cfg(feature = "perf-monitor")]
fn dirty_subreason_keys() -> impl IntoIterator<Item = &'static str> {
    rune_perf_monitor::PoseDirtySubreason::ALL
        .into_iter()
        .map(rune_perf_monitor::PoseDirtySubreason::as_str)
}

#[cfg(not(feature = "perf-monitor"))]
fn dirty_subreason_keys() -> impl IntoIterator<Item = &'static str> {
    [
        "view_dirty",
        "layout_dirty",
        "style_or_paint_dirty",
        "text_or_caret_dirty",
        "image_or_atlas_dirty",
        "animation_active",
        "input_or_focus_dirty",
        "hover_or_cursor_dirty",
        "virtual_window_shift",
        "overlay_or_popup_dirty",
        "other",
    ]
}

fn num_map(v: &Value, max_keys: usize) -> Option<Value> {
    let src = v.as_object()?;
    let mut dst = Map::new();
    for (k, val) in src.iter().take(max_keys) {
        if val.is_number() {
            let end = k.floor_char_boundary(k.len().min(64));
            dst.insert(k[..end].to_owned(), val.clone());
        }
    }
    Some(Value::Object(dst))
}

fn sanitize_meta(v: &Value) -> Option<Value> {
    let src = v.as_object()?;
    let mut dst = Map::new();
    pick_strs(
        src,
        &["app", "appVersion", "channel", "os", "arch", "routeKind", "windowKind", "theme"],
        64,
        &mut dst,
    );
    pick_opt_nums(
        src,
        &["displayHz", "scaleFactor", "windowCount", "tabCount", "runningPluginCount", "serverCount"],
        &mut dst,
    );
    if let Some(vp) = src.get("viewport").and_then(Value::as_array) {
        let nums: Vec<Value> = vp.iter().take(2).filter(|x| x.is_number()).cloned().collect();
        if nums.len() == 2 {
            dst.insert("viewport".into(), Value::Array(nums));
        }
    }
    Some(Value::Object(dst))
}

fn sanitize_dictionaries(v: &Value) -> Option<Value> {
    let src = v.as_object()?;
    let mut dst = Map::new();
    for k in ["stages", "hostSpans", "outcomes"] {
        if let Some(arr) = src.get(k).and_then(|x| str_array(x, MAX_TRACE_DICT_ITEMS, 64)) {
            dst.insert(k.to_owned(), arr);
        }
    }
    Some(Value::Object(dst))
}

fn sanitize_bin_pair(v: &Value) -> Value {
    if v.is_null() {
        return Value::Null;
    }
    let Some(arr) = v.as_array() else {
        return Value::Null;
    };
    let pair: Vec<Value> = arr.iter().take(2).filter_map(opt_num).collect();
    if pair.len() == 2 { Value::Array(pair) } else { Value::Null }
}

fn sanitize_cache(v: &Value) -> Option<Value> {
    let src = v.as_object()?;
    let mut dst = Map::new();
    pick_opt_nums(src, &["hits", "misses", "hitRate"], &mut dst);
    Some(Value::Object(dst))
}

fn sanitize_summary(v: &Value) -> Option<Value> {
    let src = v.as_object()?;
    let mut dst = Map::new();
    if let Some(verdict) = src.get("verdict").and_then(Value::as_object) {
        let mut m = Map::new();
        pick_strs(verdict, &["kind"], 32, &mut m);
        pick_nums(verdict, &["count", "target"], &mut m);
        dst.insert("verdict".into(), Value::Object(m));
    }
    pick_strs(src, &["captureMode"], 32, &mut dst);
    if let Some(act) = src.get("activity").and_then(Value::as_object) {
        let mut m = Map::new();
        pick_strs(act, &["kind"], 32, &mut m);
        pick_opt_nums(act, &["drawnHz", "unchangedHz"], &mut m);
        dst.insert("activity".into(), Value::Object(m));
    }
    pick_opt_nums(src, &["budgetMs"], &mut dst);
    if let Some(rw) = src.get("rollingWindow").and_then(Value::as_object) {
        let mut m = Map::new();
        pick_opt_nums(
            rw,
            &["samples", "breaches", "meanMs", "maxMs", "inputToFrameP95Ms", "meanAllocBytes"],
            &mut m,
        );
        for q in ["p50", "p95", "p99", "p995"] {
            if let Some(val) = rw.get(q) {
                m.insert(q.to_owned(), sanitize_bin_pair(val));
            }
        }
        if let Some(stage) = rw.get("dominantBreachStage").and_then(|x| opt_str(x, 64)) {
            m.insert("dominantBreachStage".into(), stage);
        }
        dst.insert("rollingWindow".into(), Value::Object(m));
    }
    if let Some(caches) = src.get("caches").and_then(Value::as_object) {
        let mut m = Map::new();
        for k in ["memo", "paint", "app"] {
            if let Some(c) = caches.get(k).and_then(sanitize_cache) {
                m.insert(k.to_owned(), c);
            }
        }
        dst.insert("caches".into(), Value::Object(m));
    }
    if let Some(ring) = src.get("ring").and_then(Value::as_object) {
        let mut m = Map::new();
        pick_opt_nums(
            ring,
            &["retained", "capacity", "spanMs", "omittedQuietAttempts", "hostUnavailableCount"],
            &mut m,
        );
        if let Some(oc) = ring.get("outcomeCounts").and_then(|x| num_map(x, 8)) {
            m.insert("outcomeCounts".into(), oc);
        }
        dst.insert("ring".into(), Value::Object(m));
    }
    if let Some(spans) = src.get("topHostSpans").and_then(Value::as_array) {
        let items: Vec<Value> = spans
            .iter()
            .take(MAX_TRACE_DICT_ITEMS)
            .filter_map(|item| {
                let s = item.as_object()?;
                let mut m = Map::new();
                pick_strs(s, &["stage", "span"], 64, &mut m);
                pick_opt_nums(s, &["totalMs", "maxMs", "breachTotalMs", "count"], &mut m);
                Some(Value::Object(m))
            })
            .collect();
        dst.insert("topHostSpans".into(), Value::Array(items));
    }
    if let Some(systems) = src.get("topSystems").and_then(Value::as_array) {
        let items: Vec<Value> = systems
            .iter()
            .take(MAX_TRACE_DICT_ITEMS)
            .filter_map(|item| {
                let s = item.as_object()?;
                let mut m = Map::new();
                pick_strs(s, &["name"], 64, &mut m);
                pick_opt_nums(s, &["totalMs", "maxMs", "count"], &mut m);
                Some(Value::Object(m))
            })
            .collect();
        dst.insert("topSystems".into(), Value::Array(items));
    }
    Some(Value::Object(dst))
}

fn sanitize_fast_paths(v: &Value) -> Option<Value> {
    let src = v.as_object()?;
    let mut dst = Map::new();
    if let Some(r) = src.get("remount").and_then(Value::as_object) {
        let mut m = Map::new();
        pick_opt_nums(
            r,
            &["observedSamples", "intervalResets", "bounded", "blocked", "classified", "boundedRate"],
            &mut m,
        );
        if let Some(b) = r.get("blockers").and_then(|x| num_map(x, 32)) {
            m.insert("blockers".into(), b);
        }
        dst.insert("remount".into(), Value::Object(m));
    }
    if let Some(u) = src.get("upload").and_then(Value::as_object) {
        let mut m = Map::new();
        pick_opt_nums(
            u,
            &[
                "observedSamples",
                "intervalResets",
                "writeCalls",
                "prefixHits",
                "prefixFallbacks",
                "candidateCalls",
                "noCandidateCalls",
                "patchedCalls",
                "candidateHitRate",
                "writeCallHitRate",
                "skippedPrefixInstances",
                "skippedPrefixBytes",
                "scannedInstances",
                "scannedBytes",
                "comparedInstances",
                "proofComparedInstances",
                "uploadedSpans",
                "uploadedInstances",
                "uploadedBytes",
            ],
            &mut m,
        );
        if let Some(rr) = u.get("rejectReasons").and_then(|x| num_map(x, 32)) {
            m.insert("rejectReasons".into(), rr);
        }
        dst.insert("upload".into(), Value::Object(m));
    }
    Some(Value::Object(dst))
}

fn sanitize_spikes(v: &Value) -> Option<Value> {
    let items: Vec<Value> = v
        .as_array()?
        .iter()
        .take(MAX_TRACE_SPIKES)
        .filter_map(|item| {
            let s = item.as_object()?;
            let mut m = Map::new();
            pick_opt_nums(
                s,
                &[
                    "seq",
                    "atMs",
                    "workMs",
                    "pacingMs",
                    "inputToFrameMs",
                    "pollCount",
                    "allocBytes",
                    "allocCount",
                    "omittedHostMs",
                    "uninstrumentedRuntimeMs",
                    "topSystemMs",
                ],
                &mut m,
            );
            if let Some(st) = s.get("stagesMs") {
                m.insert(
                    "stagesMs".into(),
                    if st.is_null() { Value::Null } else { num_map(st, 32).unwrap_or(Value::Null) },
                );
            }
            if let Some(hs) = s.get("hostSpansMs") {
                m.insert(
                    "hostSpansMs".into(),
                    if hs.is_null() { Value::Null } else { num_map(hs, 64).unwrap_or(Value::Null) },
                );
            }
            if let Some(ts) = s.get("topSystem").and_then(|x| opt_str(x, 64)) {
                m.insert("topSystem".into(), ts);
            }
            Some(Value::Object(m))
        })
        .collect();
    Some(Value::Array(items))
}

fn sanitize_owner_res(v: &Value, allow_domain: bool) -> Option<Value> {
    let src = v.as_object()?;
    let mut dst = Map::new();
    if allow_domain {
        pick_strs(src, &["domain"], 32, &mut dst);
    }
    pick_nums(src, &["allocated", "used", "pinned", "evictable", "inFlight", "allocations"], &mut dst);
    Some(Value::Object(dst))
}

fn sanitize_memory(v: &Value) -> Option<Value> {
    let src = v.as_object()?;
    let mut dst = Map::new();
    pick_strs(src, &["status", "primary"], 32, &mut dst);
    pick_opt_nums(src, &["slopeRssBytesPerSec"], &mut dst);
    if let Some(lr) = src.get("lastRestReclaim") {
        if lr.is_null() {
            dst.insert("lastRestReclaim".into(), Value::Null);
        } else if let Some(obj) = lr.as_object() {
            let mut m = Map::new();
            pick_opt_nums(obj, &["atMs", "deltaBytes"], &mut m);
            dst.insert("lastRestReclaim".into(), Value::Object(m));
        }
    }
    if let Some(lm) = src.get("lastMaintenanceReclaim") {
        if lm.is_null() {
            dst.insert("lastMaintenanceReclaim".into(), Value::Null);
        } else if let Some(obj) = lm.as_object() {
            let mut m = Map::new();
            pick_strs(obj, &["kind"], 32, &mut m);
            pick_opt_nums(
                obj,
                &[
                    "atMs",
                    "deltaBytes",
                    "primaryDeltaBytes",
                    "commitDeltaBytes",
                    "heapLiveDeltaBytes",
                    "count",
                ],
                &mut m,
            );
            dst.insert("lastMaintenanceReclaim".into(), Value::Object(m));
        }
    }
    if let Some(bd) = src.get("breakdown").and_then(|x| num_map(x, MAX_TRACE_MAP_KEYS)) {
        dst.insert("breakdown".into(), bd);
    }
    if let Some(res) = src.get("residency").and_then(Value::as_object) {
        let mut m = Map::new();
        pick_nums(res, &["deviceEpoch", "windowId"], &mut m);
        if let Some(g) = res.get("gpuLogical").and_then(|x| sanitize_owner_res(x, false)) {
            m.insert("gpuLogical".into(), g);
        }
        if let Some(c) = res.get("cpuHeap").and_then(|x| sanitize_owner_res(x, false)) {
            m.insert("cpuHeap".into(), c);
        }
        if let Some(owners) = res.get("owners").and_then(Value::as_object) {
            let mut om = Map::new();
            for (k, val) in owners.iter().take(MAX_TRACE_MAP_KEYS) {
                if let Some(clean) = sanitize_owner_res(val, true) {
                    let end = k.floor_char_boundary(k.len().min(64));
                    om.insert(k[..end].to_owned(), clean);
                }
            }
            m.insert("owners".into(), Value::Object(om));
        }
        if let Some(pools) = res.get("layerPools").and_then(Value::as_object) {
            let mut pm = Map::new();
            for (k, val) in pools.iter().take(64) {
                if let Some(clean) = sanitize_owner_res(val, false) {
                    let end = k.floor_char_boundary(k.len().min(64));
                    pm.insert(k[..end].to_owned(), clean);
                }
            }
            m.insert("layerPools".into(), Value::Object(pm));
        }
        dst.insert("residency".into(), Value::Object(m));
    }
    if let Some(cols) = src.get("cols").and_then(|x| str_array(x, MAX_TRACE_COLS, 32)) {
        dst.insert("cols".into(), cols);
    }
    if let Some(rows) = src.get("rows").and_then(Value::as_array) {
        let clean_rows: Vec<Value> = rows
            .iter()
            .take(MAX_TRACE_MEM_ROWS)
            .filter_map(|row| {
                let cells: Vec<Value> =
                    row.as_array()?.iter().take(MAX_TRACE_COLS).filter_map(opt_num).collect();
                Some(Value::Array(cells))
            })
            .collect();
        dst.insert("rows".into(), Value::Array(clean_rows));
    }
    Some(Value::Object(dst))
}

fn sanitize_frames(v: &Value) -> Option<Value> {
    let src = v.as_object()?;
    let mut dst = Map::new();
    pick_nums(src, &["seqBase", "atBaseUs"], &mut dst);
    if let Some(cols) = src.get("cols").and_then(|x| str_array(x, MAX_TRACE_COLS, 32)) {
        dst.insert("cols".into(), cols);
    }
    if let Some(rows) = src.get("rows").and_then(Value::as_array) {
        let clean_rows: Vec<Value> = rows
            .iter()
            .take(MAX_TRACE_FRAME_ROWS)
            .filter_map(|row| {
                let cells: Vec<Value> = row
                    .as_array()?
                    .iter()
                    .take(MAX_TRACE_COLS)
                    .map(|cell| match cell {
                        Value::Null | Value::Number(_) => cell.clone(),
                        Value::String(_) => bounded_str(cell, 64).unwrap_or(Value::Null),
                        Value::Array(nums) => Value::Array(
                            nums.iter().take(64).filter(|n| n.is_number()).cloned().collect(),
                        ),
                        Value::Bool(_) | Value::Object(_) => Value::Null,
                    })
                    .collect();
                Some(Value::Array(cells))
            })
            .collect();
        dst.insert("rows".into(), Value::Array(clean_rows));
    }
    Some(Value::Object(dst))
}

fn sanitize_diagnostics(v: &Value) -> Option<Value> {
    let src = v.as_object()?;
    let mut dst = Map::new();
    for k in ["perfPanelObserved", "hasCapturedFrames"] {
        if let Some(b) = src.get(k).and_then(Value::as_bool) {
            dst.insert(k.to_owned(), Value::Bool(b));
        }
    }
    if let Some(to) = src.get("toolOutputs").and_then(Value::as_object) {
        let mut m = Map::new();
        for k in ["partition", "cold", "payloads", "ineligibleOutputBytesByReason"] {
            if let Some(nm) = to.get(k).and_then(|x| num_map(x, 64)) {
                m.insert(k.to_owned(), nm);
            }
        }
        if let Some(el) = to.get("eligibility").and_then(Value::as_object) {
            let mut em = Map::new();
            pick_nums(
                el,
                &[
                    "transcriptsTotal",
                    "activeServerTranscripts",
                    "parkedServerTranscripts",
                    "foreground",
                    "bgEligibleReady",
                    "bgEligibleCooling",
                    "bgIneligible",
                    "bgPackableMessages",
                    "bgProtectedTailMessages",
                ],
                &mut em,
            );
            if let Some(ir) = el.get("ineligibleReasons").and_then(Value::as_object) {
                let mut im = Map::new();
                pick_nums(
                    ir,
                    &[
                        "parkedServer",
                        "belowMinMessages",
                        "otherWindow",
                        "blockedLive",
                        "noAnchor",
                        "protectedTail",
                        "singleTurn",
                        "unsettledWork",
                    ],
                    &mut im,
                );
                em.insert("ineligibleReasons".into(), Value::Object(im));
            }
            m.insert("eligibility".into(), Value::Object(em));
        }
        if let Some(cpt) = to.get("coldPackTiming").and_then(Value::as_object) {
            let mut cm = Map::new();
            pick_opt_nums(
                cpt,
                &[
                    "cooldownMs",
                    "chunkPaceMs",
                    "keepTailMessages",
                    "minPackExtraMessages",
                    "nextDueInMs",
                    "coolingTrackedCount",
                    "coolingCooledCount",
                    "minCooldownRemainingMs",
                    "maxCooldownElapsedMs",
                ],
                &mut cm,
            );
            pick_strs(cpt, &["driverPhase", "wakeSlot"], 32, &mut cm);
            m.insert("coldPackTiming".into(), Value::Object(cm));
        }
        dst.insert("toolOutputs".into(), Value::Object(m));
    }
    if let Some(ps) = src.get("poseScroll").and_then(Value::as_object) {
        let mut m = Map::new();
        pick_nums(
            ps,
            &[
                "wheelFramesTotal",
                "poseOnlyFrames",
                "poseOnly16bWrites",
                "poseOnlyBytesWritten",
                "poseChromeFrames",
                "poseChromeQuadWrites",
                "poseChromeBytesWritten",
                "totalPosePayloadBytes",
                "rejectedTotal",
                "armsCommitted",
                "zeroYieldSuppressions",
                "blockingAnimSourcesMask",
            ],
            &mut m,
        );
        if let Some(rej) = ps.get("rejections").and_then(|x| {
            allowlisted_num_map(
                x,
                rune::present::PoseRejectReason::ALL
                    .into_iter()
                    .map(rune::present::PoseRejectReason::as_str),
            )
        }) {
            m.insert("rejections".into(), rej);
        }
        if let Some(sub) = ps
            .get("noArmedSubreasons")
            .and_then(|x| allowlisted_num_map(x, no_armed_subreason_keys()))
        {
            m.insert("noArmedSubreasons".into(), sub);
        }
        if let Some(sub) = ps
            .get("dirtySubreasons")
            .and_then(|x| allowlisted_num_map(x, dirty_subreason_keys()))
        {
            m.insert("dirtySubreasons".into(), sub);
        }
        dst.insert("poseScroll".into(), Value::Object(m));
    }
    if let Some(tv) = src.get("timelineVeto").and_then(Value::as_object) {
        let mut m = Map::new();
        pick_strs(tv, &["surface", "unit"], 32, &mut m);
        pick_nums(
            tv,
            &[
                "probedFrames",
                "movedFrames",
                "attributedFrames",
                "ambiguousFrames",
                "unbuiltFrames",
                "poseWheelFrames",
                "poseWheelFramesElsewhere",
                "poseAdmittedFrames",
                "narrowFrames",
                "moreAboveFrames",
                "zeroBlockerFrames",
                "soleBlockerFrames",
                "multiBlockerFrames",
                "combinationOverflow",
            ],
            &mut m,
        );
        if let Some(route) = tv.get("route").and_then(|x| num_map(x, 16)) {
            m.insert("route".into(), route);
        }
        if let Some(blockers) = tv.get("blockers").and_then(Value::as_object) {
            let mut bm = Map::new();
            for (k, val) in blockers.iter().take(64) {
                if let Some(nm) = num_map(val, 8) {
                    let end = k.floor_char_boundary(k.len().min(64));
                    bm.insert(k[..end].to_owned(), nm);
                }
            }
            m.insert("blockers".into(), Value::Object(bm));
        }
        if let Some(combos) = tv.get("combinations").and_then(Value::as_array) {
            let list: Vec<Value> = combos
                .iter()
                .take(64)
                .filter_map(|c| {
                    let co = c.as_object()?;
                    let mut cm = Map::new();
                    pick_nums(co, &["mask", "frames"], &mut cm);
                    if let Some(bs) = co.get("blockers").and_then(|x| str_array(x, 32, 64)) {
                        cm.insert("blockers".into(), bs);
                    }
                    Some(Value::Object(cm))
                })
                .collect();
            m.insert("combinations".into(), Value::Array(list));
        }
        if let Some(uneval) = tv.get("unevaluated").and_then(Value::as_object) {
            let mut um = Map::new();
            pick_nums(uneval, &["frames"], &mut um);
            if let Some(preds) = uneval.get("predicates").and_then(|x| str_array(x, 32, 64)) {
                um.insert("predicates".into(), preds);
            }
            m.insert("unevaluated".into(), Value::Object(um));
        }
        dst.insert("timelineVeto".into(), Value::Object(m));
    }
    Some(Value::Object(dst))
}

fn sanitize_dep_stamps(v: &Value) -> Option<Value> {
    let src = v.as_object()?;
    let mut dst = Map::new();
    pick_nums(
        src,
        &[
            "calls",
            "selfNs",
            "clockReadNs",
            "estProbeOverheadNs",
            "dropped",
            "resets",
            "pluginRenders",
            "pluginMemoHits",
        ],
        &mut dst,
    );
    if let Some(stamps) = src.get("stamps").and_then(Value::as_array) {
        let items: Vec<Value> = stamps
            .iter()
            .take(MAX_TRACE_STAMPS)
            .filter_map(|s| {
                let so = s.as_object()?;
                let mut m = Map::new();
                pick_strs(so, &["site", "dep"], MAX_TRACE_STR_BYTES, &mut m);
                pick_nums(so, &["calls", "nested", "selfNs", "maxNs"], &mut m);
                Some(Value::Object(m))
            })
            .collect();
        dst.insert("stamps".into(), Value::Array(items));
    }
    if let Some(lookups) = src.get("lookups").and_then(Value::as_array) {
        let items: Vec<Value> = lookups
            .iter()
            .take(MAX_TRACE_STAMPS)
            .filter_map(|l| {
                let lo = l.as_object()?;
                let mut m = Map::new();
                pick_strs(lo, &["site"], MAX_TRACE_STR_BYTES, &mut m);
                pick_nums(lo, &["hits", "misses"], &mut m);
                Some(Value::Object(m))
            })
            .collect();
        dst.insert("lookups".into(), Value::Array(items));
    }
    Some(Value::Object(dst))
}
