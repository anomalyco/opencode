// Adaptive Anomaly (`oc-2`) global window-slot layouts for `plugins/perf/`:
//   1. Bottom · Full  — Clean 3-column instrument deck (`h: 224` card in `window.bottom`)
//   2. Bottom · Tape  — Chromeless `46 pt` horizontal seismograph card (default on open)
//   3. Right  · Full  — Stacked vertical column (`w: 300..340` clamped, in `window.right`)
//   4. Right  · Tape  — Chromeless `52 pt` full-height vertical strip (`window.right`)
//
// Strict `anomaly-design` discipline:
//   - Inter sentence-case typography with `tabular: true` (zero ALL-CAPS mono chrome).
//   - Pure achromatic `oc-2` semantic tokens (`bg-base`, `surface-1`, `border-base`, `border-weak`,
//     `text-chrome`, `text-muted`, `text-faint`) and `0.5 px` hairline dividers.
//   - Recessed `surface-1` chart trays (`radius: 6`, `pad: 3`, concentric inner `radius: 3`).
//   - Whisper-ghost inline controls (zero tab bar, zero doubled chevrons, zero heavy pill chrome).
//   - Vermilion ONLY on: (1) 5 px LED when `verdict === "breach"`, (2) bar pixels strictly > 5.0 ms
//     (in native `ui.perfChart`), and (3) #1 verified breach culprit arc & 5 px swatch.

const ui = require("@opencode/ui");

const BUDGET_MS = 5.0;
const CEIL_MS = 8.0;
const BOTTOM_TAPE_H = 46;
const BOTTOM_FULL_H = 224;
const RIGHT_TAPE_W = 52;
const MAIN_MIN_W = 280;
const RESIDUAL_EPS_MS = 0.05;

// 0-5 = Encode..Runtime; 6 = Pacing, 7 = Other, 8 = Unattributed (matches native `shell/perf/charts.rs`).
const STAGE_RAMPS = Object.freeze({
    dark: Object.freeze(["#2f2f2f", "#434343", "#5a5a5a", "#787878", "#a4a4a4", "#dcdcdc", "#4e4e4e", "#393939", "#262626"]),
    light: Object.freeze(["#dcdcdc", "#c2c2c2", "#a0a0a0", "#767676", "#4c4c4c", "#242424", "#b2b2b2", "#cfcfcf", "#e6e6e6"]),
});

// ---- Typography (`Inter` + sentence case + OpenType `tnum`) ------------------------------------

const SECTION_TITLE = Object.freeze({
    size: 12,
    weight: "medium",
    lineHeight: 16,
    tracking: -0.02,
    color: "text-muted",
    noWrap: true,
    dir: "ltr",
});

const KPI_HERO = Object.freeze({
    size: 15,
    weight: "medium",
    lineHeight: 18,
    tracking: -0.04,
    tabular: true,
    color: "text-chrome",
    noWrap: true,
    dir: "ltr",
});

const KPI_VALUE = Object.freeze({
    size: 12,
    weight: "medium",
    lineHeight: 16,
    tracking: -0.03,
    tabular: true,
    color: "text-chrome",
    noWrap: true,
    dir: "ltr",
});

const ROW_LABEL = Object.freeze({
    size: 11.5,
    weight: "regular",
    lineHeight: 15,
    tracking: -0.02,
    color: "text-muted",
    noWrap: true,
    dir: "ltr",
});

const ROW_VALUE = Object.freeze({
    size: 11.5,
    weight: "medium",
    lineHeight: 15,
    tracking: -0.03,
    tabular: true,
    color: "text-chrome",
    noWrap: true,
    dir: "ltr",
});

const ROW_LABEL_DENSE = Object.freeze({ ...ROW_LABEL, lineHeight: 14 });
const ROW_VALUE_DENSE = Object.freeze({ ...ROW_VALUE, lineHeight: 14 });

const META = Object.freeze({
    size: 11,
    weight: "regular",
    lineHeight: 14,
    tracking: -0.02,
    tabular: true,
    color: "text-muted",
    noWrap: true,
    dir: "ltr",
});

const META_MED = Object.freeze({
    size: 11,
    weight: "medium",
    lineHeight: 14,
    tracking: -0.02,
    tabular: true,
    color: "text-chrome",
    noWrap: true,
    dir: "ltr",
});

const MICRO = Object.freeze({
    size: 10.5,
    weight: "regular",
    lineHeight: 13,
    tracking: -0.01,
    tabular: true,
    color: "text-faint",
    noWrap: true,
    dir: "ltr",
});

const AXIS_TEXT = Object.freeze({
    size: 9.5,
    weight: "regular",
    lineHeight: 11,
    tabular: true,
    color: "text-faint",
    noWrap: true,
    dir: "ltr",
});

// Hoisted frozen style variants & static container/icon props (eliminates per-tick spread churn).
const SECTION_TITLE_NOSHRINK = Object.freeze({ ...SECTION_TITLE, shrink: false });
const KPI_VALUE_13 = Object.freeze({ ...KPI_VALUE, size: 13 });
const MICRO_MUTED = Object.freeze({ ...MICRO, color: "text-muted" });
const MICRO_9_5 = Object.freeze({ ...MICRO, size: 9.5 });
const MICRO_CULPRIT = Object.freeze({
    ...MICRO,
    color: "text-muted",
    weight: "medium",
    truncate: true,
    shrink: true,
    minW: 0,
});
const META_FAINT = Object.freeze({ ...META, color: "text-faint", weight: "regular" });
const META_STAGE_HI = Object.freeze({ ...META, color: "text-chrome", weight: "medium" });
const META_STAGE_LO = Object.freeze({ ...META, color: "text-muted", weight: "regular" });
const AXIS_TEXT_MUTED = Object.freeze({ ...AXIS_TEXT, color: "text-muted" });
const AXIS_TEXT_9 = Object.freeze({ ...AXIS_TEXT, size: 9 });
const AXIS_TEXT_9_LH10 = Object.freeze({ ...AXIS_TEXT, size: 9, lineHeight: 10 });
const AXIS_TEXT_9_5 = Object.freeze({ ...AXIS_TEXT, size: 9.5 });
const AXIS_TEXT_9_5_MUTED = Object.freeze({ ...AXIS_TEXT, size: 9.5, color: "text-muted" });
const GHOST_TEXT_ACTIVE = Object.freeze({
    size: 11,
    weight: "medium",
    lineHeight: 14,
    tracking: -0.02,
    color: "text-chrome",
    opacity: 0.98,
    noWrap: true,
    dir: "ltr",
});
const GHOST_TEXT_IDLE = Object.freeze({
    size: 11,
    weight: "regular",
    lineHeight: 14,
    tracking: -0.02,
    color: "text-muted",
    opacity: 0.82,
    noWrap: true,
    dir: "ltr",
});
const RING_CENTER_LG = Object.freeze({
    size: 14,
    weight: "medium",
    lineHeight: 16,
    tracking: -0.04,
    tabular: true,
    color: "text-chrome",
    noWrap: true,
    dir: "ltr",
});
const RING_CENTER_SM = Object.freeze({
    size: 12.5,
    weight: "medium",
    lineHeight: 14,
    tracking: -0.04,
    tabular: true,
    color: "text-chrome",
    noWrap: true,
    dir: "ltr",
});
const RT_HERO_TEXT = Object.freeze({
    size: 13,
    weight: "medium",
    lineHeight: 14,
    tracking: -0.04,
    tabular: true,
    color: "text-chrome",
    noWrap: true,
    dir: "ltr",
});
const RT_STAGE_LABEL_HI = Object.freeze({
    size: 9,
    weight: "medium",
    lineHeight: 11,
    color: "text-chrome",
    noWrap: true,
    dir: "ltr",
});
const RT_STAGE_LABEL = Object.freeze({
    size: 9,
    weight: "regular",
    lineHeight: 11,
    color: "text-muted",
    noWrap: true,
    dir: "ltr",
});
const RT_MEM_TEXT = Object.freeze({
    size: 10,
    weight: "medium",
    lineHeight: 12,
    tabular: true,
    color: "text-chrome",
    noWrap: true,
    dir: "ltr",
});

function makeStageRowStyleSet(rowH, narrow) {
    const lblSize = narrow ? 10.5 : 11;
    const valSize = narrow ? 10 : 11;
    return Object.freeze({
        labelNormal: Object.freeze({
            ...ROW_LABEL,
            size: lblSize,
            lineHeight: rowH,
            color: "text-muted",
            weight: "regular",
            truncate: true,
            shrink: true,
            minW: 0,
        }),
        labelCulprit: Object.freeze({
            ...ROW_LABEL,
            size: lblSize,
            lineHeight: rowH,
            color: "text-chrome",
            weight: "medium",
            truncate: true,
            shrink: true,
            minW: 0,
        }),
        value: Object.freeze({ ...ROW_VALUE, size: valSize, lineHeight: rowH }),
        pct: narrow ? MICRO_9_5 : MICRO,
    });
}

const STAGE_ROW_STYLES = Object.freeze({
    13: Object.freeze([makeStageRowStyleSet(13, false), makeStageRowStyleSet(13, true)]),
    14: Object.freeze([makeStageRowStyleSet(14, false), makeStageRowStyleSet(14, true)]),
    15: Object.freeze([makeStageRowStyleSet(15, false), makeStageRowStyleSet(15, true)]),
});

const EMPTY_ROW_PROPS = Object.freeze({ w: 0, h: 0 });
const SEP_DOT_INNER = Object.freeze({ w: 1.5, h: 1.5, radius: 0.75, fill: "icon-weak" });
const ICON_DL_12 = Object.freeze({ size: 12, color: "icon-weak" });
const ICON_DL_13 = Object.freeze({ size: 13, color: "icon-weak" });
const ICON_CLOSE_12 = Object.freeze({ size: 12, color: "icon-weak" });
const RING_CENTER_PIN = Object.freeze({
    pin: Object.freeze({ top: 0, left: 0, right: 0, bottom: 0 }),
    center: true,
    gap: 0,
});
const STAGE_LABEL_WRAP = Object.freeze({ grow: 1, shrink: true, minW: 0, align: "center" });
const MEM_SUB_ROW = Object.freeze({ gap: 4, align: "center", shrink: false });
const FULL_CENTER_COL = Object.freeze({ w: "full", h: "full", center: true });
const GAP2_ROW = Object.freeze({ gap: 2, align: "center", shrink: false });
const GAP3_ROW = Object.freeze({ gap: 3, align: "center", shrink: false });
const GAP5_ROW = Object.freeze({ gap: 5, align: "center", shrink: false });
const GAP6_ROW = Object.freeze({ gap: 6, align: "center", shrink: false });
const HDR_LEFT_ROW = Object.freeze({ gap: 5, align: "center", shrink: true, minW: 0 });
const STAGE_HDR_LEFT_ROW = Object.freeze({ gap: 6, align: "center", grow: 1, shrink: true, minW: 0, clip: true });
const STAGE_CULPRIT_ROW = Object.freeze({ gap: 4, align: "center", grow: 1, shrink: true, minW: 0 });
const STAGE_CACHE_WRAP = Object.freeze({ w: "full", gap: 5, shrink: false });
const SPACER_2X1 = Object.freeze({ w: 2, h: 1, shrink: false });
const RT_LED_WRAP = Object.freeze({ pb: 2, center: true });
const RT_ACT_WRAP = Object.freeze({ pt: 1, center: true });
const TRAY_INNER_R = Object.freeze({
    1: Object.freeze({ w: "full", h: "full", grow: 1, minH: 0, minW: 0, radius: 1, clip: true }),
    2: Object.freeze({ w: "full", h: "full", grow: 1, minH: 0, minW: 0, radius: 2, clip: true }),
    3: Object.freeze({ w: "full", h: "full", grow: 1, minH: 0, minW: 0, radius: 3, clip: true }),
});
const SPARK_HELP = Object.freeze({
    privateWs: "Private WS (solid) and live heap (dashed). Matches Windows Task Manager Memory.",
    footprint: "Physical footprint (solid), peak (dashed), and live heap (dashed).",
    rss: "RSS working set (solid), peak (dashed), and live heap (dashed).",
});

// 6 known stage groups including `host` (`Runtime` + `Redraw`), plus optional residual `other`.
const STAGE_DEFS = Object.freeze([
    { key: "host", label: "Runtime", rampIndex: 5 },
    { key: "text", label: "Text", rampIndex: 4 },
    { key: "layout", label: "Layout", rampIndex: 3 },
    { key: "paint", label: "Paint", rampIndex: 2 },
    { key: "view", label: "View", rampIndex: 1 },
    { key: "encodeSubmit", label: "Encode", rampIndex: 0 },
]);

const STAGE_PRETTY = Object.freeze({
    systemFontFallback: "Font fallback",
    glyphAtlas: "Glyph atlas",
    textWarm: "Text warm",
    text: "Text",
    layout: "Layout",
    apply: "Apply",
    paint: "Paint",
    view: "View",
    commit: "Commit",
    encode: "Encode",
    submit: "Submit",
    upload: "Upload",
    runtime: "Runtime",
    redraw: "Redraw",
    displayLink: "Display link",
    acquire: "Acquire",
    present: "Present",
    other: "Other",
});

const STAGE_TO_GROUP = Object.freeze({
    runtime: "host",
    redraw: "host",
    text: "text",
    glyphAtlas: "text",
    textWarm: "text",
    systemFontFallback: "text",
    layout: "layout",
    apply: "layout",
    paint: "paint",
    view: "view",
    commit: "view",
    upload: "encodeSubmit",
    encode: "encodeSubmit",
    submit: "encodeSubmit",
    displayLink: "pacing",
    acquire: "pacing",
    present: "pacing",
    other: "other",
});

const GROUP_LABEL = Object.freeze({
    host: "Runtime",
    text: "Text",
    layout: "Layout",
    paint: "Paint",
    view: "View",
    encodeSubmit: "Encode",
    pacing: "Pacing",
    other: "Other",
    unattributed: "Unattributed",
});

// ---- Minimal semantic helpers ------------------------------------------------------------------

let _palDark = null;
let _palLight = null;

function getPalette(dark) {
    const cached = dark ? _palDark : _palLight;
    if (cached) return cached;
    const vermilion = ui.hex(dark ? "#f17471ff" : "#b82d35ff");
    const amber = ui.hex(dark ? "#e0b868ff" : "#9a6b1aff");
    const ledCalm = ui.hex(dark ? "#7a7a7aff" : "#808080ff");
    const ramp = dark ? STAGE_RAMPS.dark : STAGE_RAMPS.light;
    const stageSwatchBoxes = Object.freeze(
        ramp.map((c) => Object.freeze({ w: 5, h: 5, radius: 1.5, fill: ui.hex(c + "ff"), shrink: false }))
    );
    const pal = Object.freeze({
        vermilion,
        amber,
        ledCalm,
        splitTrack: ui.hex(dark ? "#ffffff1a" : "#00000016"),
        splitLive: ui.hex(dark ? "#e8e8e8a8" : "#161616a8"),
        splitSlack: ui.hex(dark ? "#ffffff4d" : "#00000059"),
        stageSwatchBoxes,
        stageSwatchCulprit: Object.freeze({ w: 5, h: 5, radius: 1.5, fill: vermilion, shrink: false }),
        stageSwatchFallback: Object.freeze({ w: 5, h: 5, radius: 1.5, fill: ui.hex("#8f8f8fff"), shrink: false }),
        btStageDot: Object.freeze({ w: 4.5, h: 4.5, radius: 1.5, fill: vermilion, shrink: false }),
        rtStageDot: Object.freeze({ w: 4, h: 4, radius: 1, fill: vermilion, shrink: false }),
        metaMedAmber: Object.freeze({ ...META_MED, color: amber }),
        metaAmberMed: Object.freeze({ ...META, color: amber, weight: "medium" }),
        microAmberMed: Object.freeze({ ...MICRO, color: amber, weight: "medium" }),
        ghostTextAmber: Object.freeze({ ...GHOST_TEXT_ACTIVE, color: amber }),
        rtMemAmber: Object.freeze({ ...RT_MEM_TEXT, color: amber }),
    });
    if (dark) _palDark = pal;
    else _palLight = pal;
    return pal;
}

function ledDot(key, dark, verdict, activityKind) {
    const pal = getPalette(dark);
    const fill =
        verdict === "breach"
            ? pal.vermilion
            : activityKind === "phantomWake"
              ? pal.amber
              : pal.ledCalm;
    return ui.box({ key, w: 5, h: 5, radius: 2.5, fill, shrink: false });
}

function sepDot(key) {
    return ui.row({ key, w: 3, h: 12, center: true, shrink: false }, [ui.box(SEP_DOT_INNER)]);
}

function hRule(key) {
    return ui.box({ key, w: "full", h: 0.5, fill: "border-weak", shrink: false });
}

function vRule(key) {
    return ui.box({ key, w: 0.5, h: "full", fill: "border-weak", shrink: false });
}

function rightCell(w, child, key) {
    return ui.row({ key, w, justify: "end", align: "center", shrink: false }, [child]);
}

function fmt1(v) {
    if (typeof v !== "number" || !isFinite(v)) return "—";
    const s = v.toFixed(1);
    return s === "-0.0" ? "0.0" : s;
}

function fmt2(v) {
    if (typeof v !== "number" || !isFinite(v)) return "—";
    const s = v.toFixed(2);
    return s === "-0.00" ? "0.00" : s;
}

// Formats a signed MB/s slope without IEEE 754 negative zero (`-0.0 MB/s` -> `0.0 MB/s`).
function fmtSignedRate(mbPerSec, digits) {
    if (typeof mbPerSec !== "number" || !isFinite(mbPerSec)) return "—";
    const d = digits === 2 ? 2 : 1;
    const raw = mbPerSec.toFixed(d);
    const zero = d === 2 ? "0.00" : "0.0";
    if (raw === zero || raw === `-${zero}`) {
        return `${zero} MB/s`;
    }
    return `${mbPerSec > 0 ? "+" : ""}${raw} MB/s`;
}

// Short percentile formatter: NEVER rounds a sub-budget value `[budget - 0.05, budget)` up to `"5.0"`.
function fmtBinShort(bin, budgetMs) {
    if (!bin || typeof bin.lowerMs !== "number" || !isFinite(bin.lowerMs)) return "—";
    if (bin.upperExclusiveMs == null) return `≥${Math.round(bin.lowerMs)}`;
    const budget = typeof budgetMs === "number" && budgetMs > 0 ? budgetMs : BUDGET_MS;
    const v = bin.lowerMs;
    if (v < budget && Number(v.toFixed(1)) >= budget) {
        return v.toFixed(2);
    }
    return v.toFixed(1);
}

function fmtBinRange(bin) {
    if (!bin || typeof bin.lowerMs !== "number" || !isFinite(bin.lowerMs)) return "none";
    if (bin.upperExclusiveMs == null) return `>=${bin.lowerMs.toFixed(2)} ms`;
    return `[${bin.lowerMs.toFixed(2)}, ${bin.upperExclusiveMs.toFixed(2)}) ms`;
}

function fmtMb(bytes, compact) {
    if (typeof bytes !== "number" || !isFinite(bytes)) return "—";
    const mb = bytes / (1024 * 1024);
    if (mb >= 1024) return compact ? `${(mb / 1024).toFixed(1)}G` : `${(mb / 1024).toFixed(2)} GB`;
    return compact ? `${Math.round(mb)}M` : `${Math.round(mb)} MB`;
}

function resolveCeil(win, budget) {
    if (win && typeof win.ceilMs === "number" && isFinite(win.ceilMs) && win.ceilMs >= budget) {
        return win.ceilMs;
    }
    return Math.max(CEIL_MS, budget * 1.6);
}

function fmtAllocMean(meanBytes) {
    if (typeof meanBytes !== "number" || !isFinite(meanBytes) || meanBytes < 0) return "—";
    const kb = meanBytes / 1024;
    if (kb >= 1024) return `${(kb / 1024).toFixed(1)} MB/f`;
    return `${Math.round(kb)} KB/f`;
}

function latestInputMs(win) {
    const v = win && win.latestInputMs;
    return typeof v === "number" && isFinite(v) ? v : null;
}

function fmtActivity(act, compact) {
    if (!act) return "—";
    switch (act.kind) {
        case "rest":
            return "Rest";
        case "idle":
            return "Idle";
        case "active": {
            const hz =
                typeof act.drawnHz === "number" && isFinite(act.drawnHz)
                    ? Math.round(act.drawnHz)
                    : 0;
            return compact ? `${hz}Hz` : `${hz} Hz`;
        }
        case "phantomWake": {
            const hz =
                typeof act.unchangedHz === "number" && isFinite(act.unchangedHz)
                    ? Math.round(act.unchangedHz)
                    : 0;
            return compact ? `!${hz}Hz` : `Wake ${hz} Hz`;
        }
        default:
            return compact ? "…" : "Warming";
    }
}

function fmtCachePct(counts, integerOnly) {
    if (!counts) return { text: "—", cold: false, total: 0 };
    const total = (counts.hits || 0) + (counts.misses || 0);
    if (total <= 0 || typeof counts.hitRate !== "number" || !isFinite(counts.hitRate)) {
        return { text: "—", cold: false, total: 0 };
    }
    const pct = Math.max(0, Math.min(100, counts.hitRate * 100));
    const cold = total >= 50 && pct < 85;
    return {
        text: integerOnly ? `${Math.round(pct)}%` : `${pct.toFixed(1)}%`,
        cold,
        total,
    };
}

// ---- Data-Accounting Fix #1: Honest `Runtime` (`host`) + `Other` residual stage rows -----------

function breachAttribution(win) {
    const isBreach = !!(win.latency && win.latency.verdict === "breach");
    const stage = typeof win.dominantBreachStage === "string" ? win.dominantBreachStage : null;
    if (!isBreach || !stage) {
        return { isBreach, stage: null, groupKey: null, pretty: null };
    }
    const groupKey = STAGE_TO_GROUP[stage] || null;
    const pretty = STAGE_PRETTY[stage] || stage;
    return { isBreach: true, stage, groupKey, pretty };
}

// Extracts all 6 known stage groups plus optional `pacing` (only when non-zero and contained inside
// `refWorkMs` so post-encode `present` waits never exceed 100%), sorted descending, followed by
// distinct `Other` (`groupMs.other`) and `Unattributed` (`refWorkMs - measuredSum >= 0.05 ms`) rows.
// When all measured stage timings are zero, no synthetic `100% Unattributed` slice is emitted.
function extractSlices(stagesObj, refWorkMs) {
    const grp = stagesObj && stagesObj.groupMs ? stagesObj.groupMs : null;
    const slices = [];
    let knownSum = 0;
    for (let i = 0; i < STAGE_DEFS.length; i++) {
        const def = STAGE_DEFS[i];
        const raw =
            grp && typeof grp[def.key] === "number" && isFinite(grp[def.key]) ? grp[def.key] : 0;
        const ms = Math.max(0, raw);
        knownSum += ms;
        slices.push({ key: def.key, label: def.label, rampIndex: def.rampIndex, ms });
    }

    const explicitOther =
        grp && typeof grp.other === "number" && isFinite(grp.other) ? Math.max(0, grp.other) : 0;
    const rawPacing =
        grp && typeof grp.pacing === "number" && isFinite(grp.pacing) ? Math.max(0, grp.pacing) : 0;
    let pacingMs = 0;
    if (
        rawPacing >= 0.005 &&
        typeof refWorkMs === "number" &&
        isFinite(refWorkMs) &&
        knownSum + explicitOther + rawPacing <= refWorkMs + RESIDUAL_EPS_MS
    ) {
        pacingMs = rawPacing;
        slices.push({ key: "pacing", label: "Pacing", rampIndex: 6, ms: pacingMs });
    }
    slices.sort((a, b) => b.ms - a.ms);

    const measuredSum = knownSum + pacingMs + explicitOther;
    let total = knownSum + pacingMs;
    if (explicitOther >= 0.005) {
        slices.push({ key: "other", label: "Other", rampIndex: 7, ms: explicitOther });
        total += explicitOther;
    }
    const unattributed =
        measuredSum > 0 && typeof refWorkMs === "number" && isFinite(refWorkMs) && refWorkMs > 0
            ? Math.max(0, refWorkMs - total)
            : 0;
    if (unattributed >= RESIDUAL_EPS_MS) {
        slices.push({ key: "unattributed", label: "Unattributed", rampIndex: 8, ms: unattributed });
        total += unattributed;
    }
    return { slices, total, measuredSum };
}

// Pick the true worst captured frame strictly by highest `workMs` across `heldPeak` and `worst`.
// Never prefer a smaller attributed frame over a larger unattributed peak.
function pickWorstSpike(win) {
    const a = win.heldPeak || null;
    const b = win.worst || null;
    if (!a) return b;
    if (!b) return a;
    const aw = typeof a.workMs === "number" && isFinite(a.workMs) ? a.workMs : -1;
    const bw = typeof b.workMs === "number" && isFinite(b.workMs) ? b.workMs : -1;
    if (bw > aw) return b;
    if (aw > bw) return a;
    return a.stages ? a : b;
}

function resolveStageData(win, mode) {
    if (mode === "spike") {
        const spikeFrame = pickWorstSpike(win);
        if (!spikeFrame || !spikeFrame.stages) {
            return {
                mode: "spike",
                available: false,
                slices: [],
                total: 0,
                centerMs: null,
                spikeSeq: null,
                culpritGroup: null,
                culpritPretty: null,
                emptyReason: spikeFrame ? "Spike attribution unavailable" : "No spike captured",
            };
        }
        const refWork =
            typeof spikeFrame.workMs === "number" && isFinite(spikeFrame.workMs)
                ? spikeFrame.workMs
                : null;
        const { slices, total, measuredSum } = extractSlices(spikeFrame.stages, refWork);
        const centerMs = refWork !== null ? refWork : total;
        // Drive BOTH heading and vermilion arc/swatch from verified `largestWorkStage` only;
        // never accuse an inferred `Other` or `Unattributed` residual.
        const rawStage =
            typeof spikeFrame.stages.largestWorkStage === "string"
                ? spikeFrame.stages.largestWorkStage
                : null;
        const mapped = rawStage ? STAGE_TO_GROUP[rawStage] || null : null;
        const hasVerifiedGroup = !!(
            mapped &&
            mapped !== "other" &&
            mapped !== "unattributed" &&
            slices.some((s) => s.key === mapped && s.ms > 0)
        );
        const spikeSeq =
            typeof spikeFrame.seq === "string" && spikeFrame.seq.length > 0 ? spikeFrame.seq : null;
        return {
            mode: "spike",
            available: measuredSum > 0 && total > 0,
            slices,
            total,
            centerMs,
            spikeSeq,
            culpritGroup: hasVerifiedGroup ? mapped : null,
            culpritPretty: hasVerifiedGroup ? STAGE_PRETTY[rawStage] || rawStage : null,
            emptyReason: "No stage timing",
        };
    }
    if (!win.meanStages) {
        return {
            mode: "avg",
            available: false,
            slices: [],
            total: 0,
            centerMs: null,
            spikeSeq: null,
            culpritGroup: null,
            culpritPretty: null,
            emptyReason: "Waiting for stage samples",
        };
    }
    const meanMs =
        typeof win.latency?.meanMs === "number" && isFinite(win.latency.meanMs)
            ? win.latency.meanMs
            : null;
    const { slices, total, measuredSum } = extractSlices(win.meanStages, meanMs);
    const centerMs = total > 0 ? total : meanMs !== null ? meanMs : 0;
    const attr = breachAttribution(win);
    const avgGroup =
        attr.isBreach &&
        attr.groupKey &&
        attr.groupKey !== "other" &&
        attr.groupKey !== "unattributed" &&
        slices.some((s) => s.key === attr.groupKey && s.ms > 0)
            ? attr.groupKey
            : null;
    return {
        mode: "avg",
        available: measuredSum > 0 && total > 0,
        slices,
        total,
        centerMs,
        spikeSeq: null,
        culpritGroup: avgGroup,
        culpritPretty: attr.isBreach ? attr.pretty : null,
        emptyReason: "Waiting for stage samples",
    };
}

function tapeStageSummary(win) {
    const attr = breachAttribution(win);
    const meanMs =
        typeof win.latency?.meanMs === "number" && isFinite(win.latency.meanMs)
            ? win.latency.meanMs
            : null;
    const avg = win.meanStages ? extractSlices(win.meanStages, meanMs) : { slices: [], total: 0 };
    if (attr.isBreach && attr.stage) {
        if (attr.groupKey && avg.total > 0) {
            const found = avg.slices.find((s) => s.key === attr.groupKey);
            const pct = found && found.ms > 0 ? Math.round((found.ms / avg.total) * 100) : null;
            const grpName = GROUP_LABEL[attr.groupKey] || attr.pretty;
            return {
                label: pct != null ? `${grpName} ${pct}%` : grpName,
                shortLabel: grpName,
                shortPct: pct != null ? `${pct}%` : "",
                highlight: true,
            };
        }
        return {
            label: attr.pretty,
            shortLabel: attr.pretty,
            shortPct: "",
            highlight: true,
        };
    }
    if (avg.total > 0 && avg.slices[0] && avg.slices[0].ms > 0) {
        const top = avg.slices[0];
        const pct = Math.round((top.ms / avg.total) * 100);
        return {
            label: `${top.label} ${pct}%`,
            shortLabel: top.label,
            shortPct: `${pct}%`,
            highlight: false,
        };
    }
    return { label: "—", shortLabel: "—", shortPct: "", highlight: false };
}

// ---- Data-Accounting Fix #2: Strict apples-to-apples primary & peak memory pairing -------------

function finiteNum(v) {
    return typeof v === "number" && isFinite(v) ? v : null;
}

function primaryMemory(sample, platform) {
    if (!sample) {
        return {
            kind: "rss",
            label: "RSS",
            bytes: null,
            peakLabel: "Peak",
            peakBytes: null,
            rssBytes: null,
            sharedBytes: null,
            commitBytes: null,
            anonBytes: null,
            heapBytes: null,
            allocCommitBytes: null,
            allocReservedBytes: null,
            secondary: { label: "Commit", bytes: null },
        };
    }
    const rssBytes = finiteNum(sample.residentBytes);
    const heapBytes = finiteNum(sample.heapLiveBytes);
    const allocCommitBytes = finiteNum(sample.allocatorCommittedBytes);
    const allocReservedBytes = finiteNum(sample.allocatorReservedBytes);
    // macOS (`footprintBytes != null`): checked before `platform` so macOS behavior and macOS
    // seeded scenes stay exact on every host. Pair STRICTLY with `footprintPeakBytes`.
    const footprintBytes = finiteNum(sample.footprintBytes);
    if (footprintBytes !== null) {
        return {
            kind: "footprint",
            label: "Footprint",
            bytes: footprintBytes,
            peakLabel: "Peak",
            peakBytes: finiteNum(sample.footprintPeakBytes),
            rssBytes,
            sharedBytes: null,
            commitBytes: null,
            anonBytes: null,
            heapBytes,
            allocCommitBytes,
            allocReservedBytes,
            secondary: { label: "RSS", bytes: rssBytes },
        };
    }
    const peakBytes = finiteNum(sample.residentPeakBytes);
    const commitBytes = finiteNum(sample.privateCommitBytes);
    const anonBytes = finiteNum(sample.anonymousResidentBytes);
    // Windows (`PROCESS_MEMORY_COUNTERS_EX2`): `anonymousResidentBytes` is Task Manager's exact
    // `PrivateWorkingSetSize`. Keep total `RSS`, `RSS peak` (`PeakWorkingSetSize` — Windows EX2
    // does not expose peak Private WS), `Shared WS ≈ RSS − Private WS`, and `Commit` visible.
    if (platform === "windows" && anonBytes !== null) {
        const sharedBytes = rssBytes !== null && rssBytes >= anonBytes ? rssBytes - anonBytes : null;
        return {
            kind: "privateWs",
            label: "Private WS",
            bytes: anonBytes,
            peakLabel: "RSS peak",
            peakBytes,
            rssBytes,
            sharedBytes,
            commitBytes,
            anonBytes,
            heapBytes,
            allocCommitBytes,
            allocReservedBytes,
            secondary: { label: "RSS", bytes: rssBytes },
        };
    }
    // Windows pre-Sep-2023 fallback (`anonymousResidentBytes == null`) & Linux: lead with RSS
    // paired STRICTLY with `residentPeakBytes` (never mix `residentBytes` with `footprintPeakBytes`).
    const secondary =
        commitBytes !== null
            ? { label: "Commit", bytes: commitBytes }
            : anonBytes !== null
              ? { label: "Anon RSS", bytes: anonBytes }
              : { label: "Commit", bytes: null };
    return {
        kind: "rss",
        label: "RSS",
        bytes: rssBytes,
        peakLabel: "Peak",
        peakBytes,
        rssBytes,
        sharedBytes: null,
        commitBytes,
        anonBytes,
        heapBytes,
        allocCommitBytes,
        allocReservedBytes,
        secondary,
    };
}

const HEAP_EXCEEDS_WS_NOTE = "Live heap exceeds resident WS (pages trimmed/paged out)";

function isHeapExceedingPrimary(pm) {
    return !!(pm && pm.bytes !== null && pm.bytes > 0 && pm.heapBytes !== null && pm.heapBytes > pm.bytes);
}

// Extracts allocator commit/reserved figures independently of whether resident WS exceeds heap.
function allocatorCommitInfo(pm) {
    if (!pm) return null;
    const allocCommitBytes =
        pm.allocCommitBytes !== null && pm.allocCommitBytes >= 0 ? pm.allocCommitBytes : null;
    const allocReservedBytes =
        pm.allocReservedBytes !== null && pm.allocReservedBytes >= 0 ? pm.allocReservedBytes : null;
    if (allocCommitBytes === null && allocReservedBytes === null) return null;
    // Omit slack when `heapBytes > allocCommitBytes` (for example relaxed-atomic or partial-slice
    // commit accounting skew in `arena.c:1095`) instead of manufacturing a `0 MB` value.
    const allocatorGapBytes =
        allocCommitBytes !== null && pm.heapBytes !== null && pm.heapBytes >= 0 && allocCommitBytes >= pm.heapBytes
            ? allocCommitBytes - pm.heapBytes
            : null;
    const nonAllocCommitBytes =
        allocCommitBytes !== null && pm.commitBytes !== null && pm.commitBytes >= allocCommitBytes
            ? pm.commitBytes - allocCommitBytes
            : null;
    return { allocCommitBytes, allocReservedBytes, allocatorGapBytes, nonAllocCommitBytes };
}

function formatAllocatorParts(alloc) {
    const out = [];
    if (!alloc) return out;
    if (alloc.allocCommitBytes !== null) {
        const details = [];
        if (alloc.allocatorGapBytes !== null) {
            details.push(`≈ ${fmtMb(alloc.allocatorGapBytes, false)} alloc slack`);
        }
        if (alloc.allocReservedBytes !== null) {
            details.push(`${fmtMb(alloc.allocReservedBytes, false)} reserved`);
        }
        const suffix = details.length > 0 ? ` (${details.join(", ")})` : "";
        out.push(`Mimalloc commit ${fmtMb(alloc.allocCommitBytes, false)}${suffix}`);
        if (alloc.nonAllocCommitBytes !== null) {
            out.push(`Non-alloc commit ${fmtMb(alloc.nonAllocCommitBytes, false)} (GPU, stacks, OS heap)`);
        }
    } else if (alloc.allocReservedBytes !== null) {
        out.push(`Mimalloc reserved ${fmtMb(alloc.allocReservedBytes, false)}`);
    }
    return out;
}

// Honest live-heap vs non-heap breakdown; returns `null` when `heapBytes > primaryBytes` (after
// OS working-set trim / pageout) so the UI omits the bar & percentages rather than printing `100%`.
function memoryBreakdown(pm) {
    if (
        !pm ||
        pm.bytes === null ||
        pm.bytes <= 0 ||
        pm.heapBytes === null ||
        pm.heapBytes < 0 ||
        pm.heapBytes > pm.bytes
    ) {
        return null;
    }
    const primaryBytes = pm.bytes;
    const heapBytes = pm.heapBytes;
    const nonHeapPrivateBytes = primaryBytes - heapBytes;
    const heapPct = Math.round((heapBytes / primaryBytes) * 100);
    const overheadPct = 100 - heapPct;
    const alloc = allocatorCommitInfo(pm);
    const allocCommitBytes = alloc ? alloc.allocCommitBytes : null;
    const allocReservedBytes = alloc ? alloc.allocReservedBytes : null;
    const allocatorGapBytes = alloc ? alloc.allocatorGapBytes : null;
    const nonAllocCommitBytes = alloc ? alloc.nonAllocCommitBytes : null;
    const barLiveFrac = heapBytes / primaryBytes;
    // Approximate split when `allocCommitBytes <= primaryBytes` and `allocatorGapBytes > 0`:
    // mimalloc commit-on-demand subtracts partial slices in `arena.c:1095` before OS decommit, and
    // live allocations may be partially paged out, so tooltip labels use `≈` rather than strict bounds.
    const barHasSlack =
        pm.kind === "privateWs" &&
        allocCommitBytes !== null &&
        allocCommitBytes <= primaryBytes &&
        allocatorGapBytes !== null &&
        allocatorGapBytes > 0;
    const barSlackFrac = barHasSlack ? allocatorGapBytes / primaryBytes : 0;
    const barOtherFrac = Math.max(0, 1 - barLiveFrac - barSlackFrac);
    const approxOtherResidentBytes = barHasSlack ? primaryBytes - allocCommitBytes : null;
    return {
        primaryBytes,
        heapBytes,
        nonHeapPrivateBytes,
        heapPct,
        overheadPct,
        allocCommitBytes,
        allocReservedBytes,
        allocatorGapBytes,
        nonAllocCommitBytes,
        barHasSlack,
        barLiveFrac,
        barSlackFrac,
        barOtherFrac,
        approxOtherResidentBytes,
    };
}

function formatBreakdownParts(pm, bd) {
    const out = [];
    const gapLabel = pm.kind === "privateWs" ? "Non-heap private" : "Overhead";
    const gapSources =
        pm.kind === "rss" ? "alloc, GPU, stacks, shared files" : "alloc, GPU, stacks";
    out.push(`Heap live ${fmtMb(bd.heapBytes, false)} (${bd.heapPct}%)`);
    if (bd.allocCommitBytes !== null) {
        out.push(`${gapLabel} ${fmtMb(bd.nonHeapPrivateBytes, false)} (${bd.overheadPct}%)`);
        out.push(...formatAllocatorParts(bd));
    } else {
        out.push(`${gapLabel} ${fmtMb(bd.nonHeapPrivateBytes, false)} (${bd.overheadPct}%: ${gapSources})`);
        out.push(...formatAllocatorParts(bd));
    }
    return out;
}

function appendHeapOrTrimmedParts(parts, pm, bd) {
    if (bd) {
        parts.push(...formatBreakdownParts(pm, bd));
        return;
    }
    if (pm.heapBytes !== null) {
        parts.push(`Heap live ${fmtMb(pm.heapBytes, false)}`);
        if (isHeapExceedingPrimary(pm)) {
            parts.push(HEAP_EXCEEDS_WS_NOTE);
        }
    }
    parts.push(...formatAllocatorParts(allocatorCommitInfo(pm)));
}

function memorySplitTooltip(pm, bd) {
    const parts = [`${pm.label} ${fmtMb(pm.bytes, false)}`];
    parts.push(...formatBreakdownParts(pm, bd));
    if (bd.barHasSlack && bd.approxOtherResidentBytes !== null) {
        parts.push(
            `Bar: live ≈ ${bd.heapPct}%, alloc slack ≈ ${fmtMb(bd.allocatorGapBytes, false)}, other ≈ ${fmtMb(bd.approxOtherResidentBytes, false)}`
        );
    }
    return parts.join(" · ");
}

function memorySplitBar(key, dark, pm, bd) {
    if (!bd) return null;
    const pal = getPalette(dark);
    const trackFill = pal.splitTrack;
    const liveFill = pal.splitLive;
    const slackFill = pal.splitSlack;
    const segs = [];
    if (bd.barLiveFrac > 0.001) {
        segs.push(ui.box({ key: `${key}-live`, h: 3, grow: bd.barLiveFrac, fill: liveFill }));
    }
    if (bd.barHasSlack && bd.barSlackFrac > 0.001) {
        segs.push(ui.box({ key: `${key}-slack`, h: 3, grow: bd.barSlackFrac, fill: slackFill }));
    }
    if (bd.barOtherFrac > 0.001) {
        segs.push(ui.box({ key: `${key}-other`, h: 3, grow: bd.barOtherFrac }));
    }
    return ui.row(
        {
            key,
            w: "full",
            h: 3,
            radius: 1.5,
            fill: trackFill,
            clip: true,
            shrink: false,
            help: memorySplitTooltip(pm, bd),
            helpSide: "top",
        },
        segs
    );
}

function memoryTooltip(pm, mem, preBreakdown) {
    if (!mem || !mem.latest || !pm) return undefined;
    const bd = preBreakdown !== undefined ? preBreakdown : memoryBreakdown(pm);
    const parts = [];
    if (pm.kind === "privateWs") {
        parts.push(`Private WS ${fmtMb(pm.bytes, false)} (Task Manager)`);
        appendHeapOrTrimmedParts(parts, pm, bd);
        if (pm.rssBytes !== null) {
            const shared =
                pm.sharedBytes !== null ? ` (≈ ${fmtMb(pm.sharedBytes, false)} shared WS)` : "";
            parts.push(`RSS ${fmtMb(pm.rssBytes, false)}${shared}`);
        }
        if (pm.peakBytes !== null) parts.push(`RSS peak ${fmtMb(pm.peakBytes, false)}`);
        if (pm.commitBytes !== null) parts.push(`Commit ${fmtMb(pm.commitBytes, false)}`);
    } else if (pm.kind === "footprint") {
        parts.push(`Footprint ${fmtMb(pm.bytes, false)}`);
        if (pm.peakBytes !== null) parts.push(`Peak ${fmtMb(pm.peakBytes, false)}`);
        if (pm.rssBytes !== null) parts.push(`RSS ${fmtMb(pm.rssBytes, false)}`);
        appendHeapOrTrimmedParts(parts, pm, bd);
    } else {
        parts.push(`RSS ${fmtMb(pm.bytes, false)}`);
        if (pm.peakBytes !== null) parts.push(`Peak ${fmtMb(pm.peakBytes, false)}`);
        if (pm.commitBytes !== null) parts.push(`Commit ${fmtMb(pm.commitBytes, false)}`);
        if (pm.anonBytes !== null) parts.push(`Anon RSS ${fmtMb(pm.anonBytes, false)}`);
        appendHeapOrTrimmedParts(parts, pm, bd);
    }
    if (mem.slopeMbS !== null) {
        const prefix = pm.kind === "rss" ? "Slope" : "RSS slope";
        parts.push(`${prefix} ${fmtSignedRate(mem.slopeMbS, 1)}`);
    }
    if (mem.restDropMb !== null) {
        const prefix = pm.kind === "rss" ? "Rest" : "RSS rest";
        parts.push(`${prefix} ${mem.restDropMb > 0 ? "-" : "+"}${Math.abs(mem.restDropMb)} MB`);
    }
    return parts.join(" · ");
}

function summarizeMemory(proc) {
    if (!proc || proc.status === "unsupported") {
        return { supported: false, waiting: false, latest: null, slopeMbS: null, restDropMb: null, restAtMs: null };
    }
    const latest =
        proc.latest && typeof proc.latest === "object"
            ? proc.latest
            : Array.isArray(proc.samples) && proc.samples.length > 0
              ? proc.samples[proc.samples.length - 1]
              : null;
    if (proc.status === "waiting" || !latest) {
        return { supported: true, waiting: true, latest: null, slopeMbS: null, restDropMb: null, restAtMs: null };
    }
    const slopeMbS =
        typeof proc.rssBytesPerSecond === "number" && isFinite(proc.rssBytesPerSecond)
            ? proc.rssBytesPerSecond / (1024 * 1024)
            : null;
    const rawDropMb =
        typeof proc.lastRestRssDropBytes === "number" && isFinite(proc.lastRestRssDropBytes)
            ? proc.lastRestRssDropBytes / (1024 * 1024)
            : null;
    const restDropMb = rawDropMb !== null && Math.round(rawDropMb) !== 0 ? Math.round(rawDropMb) : null;
    const restAtMs =
        typeof proc.lastRestReclaimAtMs === "number" && isFinite(proc.lastRestReclaimAtMs)
            ? proc.lastRestReclaimAtMs
            : null;
    return { supported: true, waiting: false, latest, slopeMbS, restDropMb, restAtMs };
}

// Revision-keyed per-window cache skipping redundant memory decoding between 1 Hz OS samples.
// Clears on `rev === 0` so a `24 -> 0 -> 24` reset never returns stale data, and checks sample
// timestamp/counters so distinct seeded presets sharing a revision also invalidate.
function cachedMemoryState(env, proc) {
    const rev = proc && typeof proc.revision === "number" ? proc.revision : 0;
    const status = proc ? proc.status : null;
    if (rev <= 0) {
        if (env) env._memCache = null;
        const mem = summarizeMemory(proc);
        const pm =
            mem.supported && !mem.waiting
                ? primaryMemory(mem.latest, env.platform)
                : primaryMemory(null, env.platform);
        const bd = mem.supported && !mem.waiting ? memoryBreakdown(pm) : null;
        return { rev, status, platform: env.platform, mem, pm, bd };
    }
    const rawLatest =
        proc && proc.latest && typeof proc.latest === "object"
            ? proc.latest
            : proc && Array.isArray(proc.samples) && proc.samples.length > 0
              ? proc.samples[proc.samples.length - 1]
              : null;
    const atMs = rawLatest ? rawLatest.atMs : null;
    const rss = rawLatest ? rawLatest.residentBytes : null;
    const anon = rawLatest ? rawLatest.anonymousResidentBytes : null;
    const heap = rawLatest ? rawLatest.heapLiveBytes : null;
    const cached = env && env._memCache;
    if (
        cached &&
        cached.rev === rev &&
        cached.status === status &&
        cached.platform === env.platform &&
        cached.atMs === atMs &&
        cached.rss === rss &&
        cached.anon === anon &&
        cached.heap === heap
    ) {
        return cached;
    }
    const mem = summarizeMemory(proc);
    const pm =
        mem.supported && !mem.waiting
            ? primaryMemory(mem.latest, env.platform)
            : primaryMemory(null, env.platform);
    const bd = mem.supported && !mem.waiting ? memoryBreakdown(pm) : null;
    const entry = { rev, status, platform: env.platform, atMs, rss, anon, heap, mem, pm, bd };
    if (env) {
        env._memCache = entry;
    }
    return entry;
}

function cachedMemoryTooltip(ms) {
    if (!ms) return undefined;
    if (ms._tipComputed) return ms._tip;
    ms._tip = memoryTooltip(ms.pm, ms.mem, ms.bd);
    ms._tipComputed = true;
    return ms._tip;
}

// Revision-keyed per-window cache skipping stage slice allocation/sorting on 1 Hz memory-only ticks.
// Clears on `rev === 0` and checks frame/spike identity so distinct seeded presets never collide.
function cachedStageData(env, win, mode) {
    const rev = win && typeof win.revision === "number" ? win.revision : 0;
    if (rev <= 0) {
        if (env) env._stageCache = null;
        return resolveStageData(win, mode);
    }
    const capture = win ? win.capture : null;
    const count = win && win.latency ? win.latency.count : null;
    const elig = win ? win.eligibleStageFrames : null;
    const worstSeq = win && win.worst ? win.worst.seq : null;
    const cached = env && env._stageCache;
    if (
        cached &&
        cached.rev === rev &&
        cached.mode === mode &&
        cached.capture === capture &&
        cached.count === count &&
        cached.elig === elig &&
        cached.worstSeq === worstSeq
    ) {
        return cached.data;
    }
    const data = resolveStageData(win, mode);
    if (env) {
        env._stageCache = { rev, mode, capture, count, elig, worstSeq, data };
    }
    return data;
}

function buildCopyReport(snap, platform) {
    const w = snap.window;
    const l = w.latency;
    const p = snap.process;
    const mem = summarizeMemory(p);
    const memoC = fmtCachePct(w.caches && w.caches.memo, false).text;
    const paintC = fmtCachePct(w.caches && w.caches.paint, false).text;
    const appC = fmtCachePct(w.caches && w.caches.app, false).text;
    const lines = [
        "OpenCode Performance Snapshot",
        `verdict: ${l.verdict} (${l.breaches}/${l.count} >= ${fmt1(l.budgetMs)} ms, min ${l.minimumSamples})`,
        `capture: ${w.capture} | activity: ${fmtActivity(w.activity, false)}`,
        `p50: ${fmtBinRange(l.p50)} | p95: ${fmtBinRange(l.p95)} | p99: ${fmtBinRange(l.p99)} | p99.5: ${fmtBinRange(l.p995)}`,
        `mean: ${fmt2(l.meanMs)} ms | max: ${fmt2(l.maxMs)} ms | alloc: ${fmtAllocMean(w.meanAllocBytes)}`,
        `caches: memo ${memoC} | paint ${paintC} | app ${appC}`,
        `dominantBreachStage: ${w.dominantBreachStage || "none"} (eligible ${w.eligibleStageFrames})`,
    ];
    if (!mem.supported) {
        lines.push("process: unsupported (web)");
    } else if (mem.waiting) {
        lines.push("process: waiting");
    } else {
        const s = mem.latest;
        const pm = primaryMemory(s, platform);
        const bd = memoryBreakdown(pm);
        const heap = bd ? `${fmtMb(s.heapLiveBytes, false)} (${bd.heapPct}%)` : fmtMb(s.heapLiveBytes, false);
        const slope = mem.slopeMbS !== null ? fmtSignedRate(mem.slopeMbS, 2) : "n/a";
        const nonRssPrimary = pm.kind !== "rss";
        const parts = [`${pm.label.toLowerCase()} ${fmtMb(pm.bytes, false)}`];
        if (pm.kind === "privateWs") {
            parts.push(`rss ${fmtMb(pm.rssBytes, false)}`);
            if (pm.peakBytes != null) {
                parts.push(`rssPeak ${fmtMb(pm.peakBytes, false)}`);
            }
            if (pm.sharedBytes != null) {
                parts.push(`sharedWs ~${fmtMb(pm.sharedBytes, false)}`);
            }
            if (pm.commitBytes != null) {
                parts.push(`commit ${fmtMb(pm.commitBytes, false)}`);
            }
        } else {
            if (pm.peakBytes != null) {
                parts.push(`peak ${fmtMb(pm.peakBytes, false)}`);
            }
            parts.push(`${pm.secondary.label.toLowerCase()} ${fmtMb(pm.secondary.bytes, false)}`);
        }
        parts.push(`heap ${heap}`);
        if (bd) {
            const gapKey = pm.kind === "privateWs" ? "nonHeapPrivate" : "overhead";
            parts.push(`${gapKey} ${fmtMb(bd.nonHeapPrivateBytes, false)} (${bd.overheadPct}%)`);
        } else if (isHeapExceedingPrimary(pm)) {
            parts.push("heapExceedsResident true");
        }
        const alloc = bd || allocatorCommitInfo(pm);
        if (alloc) {
            if (alloc.allocCommitBytes !== null) {
                parts.push(`allocCommit ${fmtMb(alloc.allocCommitBytes, false)}`);
                if (alloc.allocatorGapBytes !== null) {
                    parts.push(`allocSlack ~${fmtMb(alloc.allocatorGapBytes, false)}`);
                }
                if (alloc.nonAllocCommitBytes !== null) {
                    parts.push(`nonAllocCommit ${fmtMb(alloc.nonAllocCommitBytes, false)}`);
                }
            }
            if (alloc.allocReservedBytes !== null) {
                parts.push(`allocReserved ${fmtMb(alloc.allocReservedBytes, false)}`);
            }
        }
        parts.push(`${nonRssPrimary ? "rssSlope" : "slope"} ${slope}`);
        if (mem.restDropMb !== null) {
            parts.push(
                `${nonRssPrimary ? "rssRest" : "rest"} ${mem.restDropMb > 0 ? "-" : "+"}${Math.abs(mem.restDropMb)} MB`
            );
        }
        lines.push(`process: ${parts.join(" | ")}`);
    }
    return lines.join("\n");
}

// ---- Whisper-ghost controls (`anomaly-design` §4.4) --------------------------------------------

function ghostLink(key, label, active, onPress, help, activeTextStyle) {
    const textStyle = active ? activeTextStyle || GHOST_TEXT_ACTIVE : GHOST_TEXT_IDLE;
    return ui.row(
        {
            key,
            role: "button",
            label,
            help: help || label,
            h: 18,
            px: 4,
            radius: 3,
            align: "center",
            hover: "surface-hover",
            press: "surface-press",
            hoverTransition: "instant",
            shrink: false,
            onPress,
        },
        [ui.text(label, textStyle)]
    );
}

function captureControls(env, snap, dark, tight, canExport, exportSaving, hasFrames) {
    const cap = snap.window.capture;
    const armed = cap === "armed";
    const frozen = cap === "frozen";
    const items = [
        ghostLink(
            "ctl-trig",
            armed ? "Armed" : "Trig",
            armed,
            () => env.Diagnostics.PerfControl("capture", armed ? "live" : "armed"),
            armed ? "Disarm breach freeze trigger" : "Arm freeze on next frame >= 5.0 ms",
            armed ? getPalette(dark).ghostTextAmber : undefined
        ),
    ];
    if (!tight) items.push(sepDot("ctl-sep-1"));
    items.push(
        ghostLink(
            "ctl-pause",
            frozen ? "Resume" : "Pause",
            frozen,
            () => env.Diagnostics.PerfControl("capture", frozen ? "live" : "frozen"),
            frozen ? "Resume live capture" : "Freeze window capture and memory view"
        )
    );
    if (!tight) items.push(sepDot("ctl-sep-2"));
    items.push(
        ghostLink(
            "ctl-reset",
            "Reset",
            false,
            () => env.Diagnostics.PerfControl("clear"),
            "Clear rolling latency window and stage averages"
        )
    );
    if (!tight) items.push(sepDot("ctl-sep-3"));
    items.push(
        ghostLink(
            "ctl-copy",
            "Copy",
            false,
            () => {
                // Read the latest published snapshot so Copy stays fresh across 1 Hz memory
                // updates even when the frame section subtree is served from `v.Memo`.
                const txt = buildCopyReport(env.latestSnap || snap, env.platform);
                if (env.System && typeof env.System.CopyText === "function") {
                    env.System.CopyText(txt);
                }
                if (env.Toast && typeof env.Toast.Show === "function") {
                    env.Toast.Show({ message: "Performance snapshot copied", tone: "info" });
                }
            },
            "Copy plain-text performance summary"
        )
    );
    if (canExport) {
        items.push(exportButton("ctl-export", env, hasFrames, false, undefined, exportSaving));
    }
    return ui.row({ key: "perf-controls", gap: tight ? 1 : 2, align: "center", shrink: false }, items);
}

function snapHasFrames(snap) {
    const w = snap && snap.window;
    if (!w) return false;
    return w.hasFrames === true || (w.latency && w.latency.count > 0);
}

function exportButton(key, env, hasFrames, compact, sizeOverride, exportSaving) {
    const saving = exportSaving !== undefined ? !!exportSaving : env.getExportState() === "saving";
    const disabled = saving || !hasFrames;
    const size = sizeOverride != null ? sizeOverride : compact ? 20 : 18;
    const props = {
        key,
        role: "button",
        label: "Export performance trace",
        help: saving
            ? "Exporting performance trace…"
            : !hasFrames
              ? "No frame samples captured yet"
              : "Export JSON performance trace",
        w: size,
        h: size,
        radius: compact ? 4 : 3,
        center: true,
        shrink: false,
        disabled,
        onPress: disabled ? null : () => { env.exportTrace(); },
    };
    if (disabled) {
        props.opacity = 0.4;
    } else {
        props.hover = "surface-hover";
        props.press = "surface-press";
        props.hoverTransition = "instant";
    }
    return ui.row(props, [ui.icon("download", compact ? ICON_DL_13 : ICON_DL_12)]);
}

function closeButton(key, env, size) {
    const s = size != null ? size : 18;
    return ui.row(
        {
            key,
            role: "button",
            label: "Close Performance",
            help: "Hide Performance monitor (Ctrl/Cmd+Shift+F3)",
            w: s,
            h: s,
            radius: 4,
            center: true,
            hover: "surface-hover",
            press: "surface-press",
            hoverTransition: "instant",
            shrink: false,
            onPress: () => env.hide(),
        },
        [ui.icon("close", ICON_CLOSE_12)]
    );
}

// Persistent pinned `[chevron] [×]` overlay rendered directly inside the outer edge card (outside
// mode-switched `v.Memo` bodies) so toggling `Tape <-> Full` keeps node identity and smoothly
// springs `rotate: 0 <-> 180`. Rune mirrors `pin.right` and `ui.row` order automatically under
// `Flow::Rtl` for default flowing pins (`crates/rune/src/runtime/anchor.rs`).
function pinnedCardControls(edgeKey, iconName, env, compact, forcedCompact, pinPos, size, iconSize) {
    const items = [];
    if (!forcedCompact) {
        items.push(
            ui.row(
                {
                    key: `${edgeKey}-toggle`,
                    role: "button",
                    label: compact ? "Expand Performance" : "Collapse Performance to Tape",
                    help: compact
                        ? "Expand full performance monitor"
                        : "Collapse to compact tape",
                    w: size,
                    h: size,
                    radius: 4,
                    center: true,
                    hover: "surface-hover",
                    press: "surface-press",
                    hoverTransition: "instant",
                    shrink: false,
                    onPress: () => env.setCompact(!compact),
                },
                [
                    ui.box(
                        {
                            key: `${edgeKey}-toggle-glyph`,
                            w: iconSize,
                            h: iconSize,
                            center: true,
                            rotate: compact ? 0 : 180,
                            origin: { x: 0.5, y: 0.5 },
                        },
                        [ui.icon(iconName, { size: iconSize, color: "icon-weak" })]
                    ),
                ]
            )
        );
    }
    items.push(closeButton(`${edgeKey}-close`, env, size));
    return ui.row(
        {
            key: `${edgeKey}-controls`,
            pin: pinPos,
            gap: 2,
            align: "center",
            shrink: false,
        },
        items
    );
}

function slotActions(keyPrefix, env, targetEdge, compactLabel, reserveW) {
    const label = targetEdge === "right" ? (compactLabel ? "Right" : "Dock right") : "Bottom";
    const help =
        targetEdge === "right"
            ? "Move Performance monitor to trailing right edge"
            : "Move Performance monitor to bottom edge";
    const items = [
        ghostLink(`${keyPrefix}-flip`, label, false, () => env.setEdge(targetEdge), help),
    ];
    if (reserveW > 0) {
        items.push(ui.box({ w: reserveW, h: 1, shrink: false }));
    }
    return ui.row({ key: `${keyPrefix}-actions`, gap: 4, align: "center", shrink: false }, items);
}

// ---- Recessed `surface-1` chart tray (`anomaly-design` §4.2) -----------------------------------

function chartTray(key, opts, child) {
    const pad = opts.pad != null ? opts.pad : 3;
    const px = opts.px != null ? opts.px : pad;
    const py = opts.py != null ? opts.py : pad;
    const outerR = opts.radius != null ? opts.radius : 6;
    const innerR = Math.max(1, outerR - Math.min(px, py));
    const props = {
        key,
        fill: "surface-1",
        border: "border-weak",
        borderWidth: 0.5,
        radius: outerR,
        px,
        py,
        clip: true,
    };
    if (opts.w != null) props.w = opts.w;
    if (opts.h != null) props.h = opts.h;
    if (opts.grow != null) props.grow = opts.grow;
    if (opts.shrink != null) props.shrink = opts.shrink;
    if (opts.minH != null) props.minH = opts.minH;
    if (opts.minW != null) props.minW = opts.minW;
    if (opts.help != null) props.help = opts.help;
    if (opts.helpSide != null) props.helpSide = opts.helpSide;
    const innerProps =
        TRAY_INNER_R[innerR] || { w: "full", h: "full", grow: 1, minH: 0, minW: 0, radius: innerR, clip: true };
    return ui.col(props, [ui.col(innerProps, [child])]);
}

// ---- Memo helpers ------------------------------------------------------------------------------

function memo(v, key, version, build) {
    return v && typeof v.Memo === "function" ? v.Memo(key, version, build) : build();
}

function stageRingKey(data, mode, rs, themeTag, activeCulpritKey) {
    const center = data.centerMs != null ? data.centerMs.toFixed(2) : "n";
    if (!data.available) {
        return `${mode}:empty:${center}:${rs}:${themeTag}`;
    }
    const parts = [];
    for (let i = 0; i < data.slices.length; i++) {
        const sl = data.slices[i];
        if (sl.ms > 0) {
            parts.push(`${sl.key}=${sl.ms.toFixed(2)}`);
        }
    }
    if (mode === "spike" && data.spikeSeq) {
        return `spike:${data.spikeSeq}:${center}:${rs}:${themeTag}:${activeCulpritKey || "none"}:${parts.join(",")}`;
    }
    return `${mode}:${center}:${rs}:${themeTag}:${activeCulpritKey || "none"}:${parts.join(",")}`;
}

// ---- Reusable sections -------------------------------------------------------------------------

function renderFrameSection(env, v, snap, dark, themeId, plotW, plotH, allocH, opts, keyPrefix, seeded) {
    const w = snap.window;
    const l = w.latency;
    const budget = l.budgetMs || BUDGET_MS;
    const ceil = resolveCeil(w, budget);
    const exactPlotH = Math.max(34, Math.round(plotH));
    const ah = Math.max(12, Math.round(allocH));
    const themeTag = dark ? "d" : "l";

    const stacked = !!opts.stacked;
    const hasActions = !!opts.trailingActions;
    const actionsKey = opts.actionsKey || (hasActions ? "1" : "0");
    // Read all host/env state outside `v.Memo` callbacks so subscriptions remain active on hits.
    const hasExport = env.canExport();
    const exportSaving = hasExport && env.getExportState() === "saving";
    const hasFrames = snapHasFrames(snap);
    const exportPad = hasExport ? 22 : 0;
    const exportKey = hasExport ? `${exportSaving ? 1 : 0}:${hasFrames ? 1 : 0}` : "0";
    const tightCtl = plotW < 280 + exportPad;
    const narrowTitle = plotW < 210;
    const showAct = stacked ? plotW >= 210 : plotW >= (hasActions ? 360 : 240) + exportPad;
    const showStatus = !stacked && plotW >= (hasActions ? 470 : 350) + exportPad;
    const showP50P95 = !stacked || plotW >= 250;
    const showP99 = plotW >= 285;
    const showInput = !stacked && plotW >= 390;
    const showStackedStatus = plotW >= 230;
    const tightStackedCtl = plotW < 230 + (hasExport ? 26 : 0);

    const p995 = fmtBinShort(l.p995, budget);
    const p50 = showP50P95 ? fmtBinShort(l.p50, budget) : "";
    const p95 = showP50P95 ? fmtBinShort(l.p95, budget) : "";
    const p99 = showP99 ? fmtBinShort(l.p99, budget) : "";
    const inputMs = showInput ? latestInputMs(w) : null;
    const inputStr = inputMs !== null ? fmt1(inputMs) : "";
    const allocStr = fmtAllocMean(w.meanAllocBytes);
    const actKind = w.activity ? w.activity.kind || "" : "";
    const actText = showAct ? fmtActivity(w.activity, false) : "";
    const showAnyStatus = showStatus || (stacked && showStackedStatus);
    const statusText = showAnyStatus
        ? w.capture === "frozen"
            ? "Frozen"
            : w.capture === "armed"
              ? "Armed"
              : l.verdict === "warming"
                ? `${l.count}/${l.minimumSamples}`
                : l.breaches > 0
                  ? `${l.breaches} over`
                  : "Within budget"
        : "";
    const statusMuted = showAnyStatus && (l.breaches > 0 || w.capture !== "live");

    const budgetLabel = Number.isInteger(budget) ? String(budget) : budget.toFixed(1);
    const axisW = budgetLabel.length >= 3 ? 21 : ceil >= 10 ? 17 : 14;
    const seedTag = seeded ? `s:${seeded}:${w.revision}` : "live";

    const hdrKey =
        `${actKind}|${actText}|${l.verdict}|${w.capture}|` +
        `${showStatus ? `${statusText}:${statusMuted ? 1 : 0}` : ""}|` +
        `${stacked ? 1 : 0}${tightCtl ? 1 : 0}${narrowTitle ? 1 : 0}${showAct ? 1 : 0}${showStatus ? 1 : 0}|` +
        `${actionsKey}|${stacked ? "0" : exportKey}|${themeId}|${themeTag}`;
    const headerRow = memo(v, `${keyPrefix}-hdr-m`, hdrKey, () => {
        const trailingActions =
            typeof opts.trailingActions === "function" ? opts.trailingActions() : opts.trailingActions || null;
        const headerLeft = [
            ledDot(`${keyPrefix}-led`, dark, l.verdict, actKind),
            ui.text(narrowTitle ? "Frame" : "Frame time", SECTION_TITLE),
        ];
        if (showAct) {
            headerLeft.push(sepDot(`${keyPrefix}-s0`), ui.text(actText, META));
        }
        if (showStatus) {
            headerLeft.push(
                sepDot(`${keyPrefix}-s1`),
                ui.text(statusText, statusMuted ? MICRO_MUTED : MICRO)
            );
        }
        const headerRight = stacked
            ? trailingActions || ui.row(EMPTY_ROW_PROPS)
            : ui.row(GAP6_ROW, [
                  captureControls(env, snap, dark, tightCtl || hasActions, hasExport, exportSaving, hasFrames),
                  trailingActions || ui.row(EMPTY_ROW_PROPS),
              ]);
        return ui.row(
            { key: `${keyPrefix}-hdr`, w: "full", h: 18, align: "center", justify: "between", gap: 6, shrink: false },
            [ui.row(HDR_LEFT_ROW, headerLeft), headerRight]
        );
    });

    const kpiKey =
        `${p995}|${p50}|${p95}|${p99}|${inputStr}|` +
        `${showP50P95 ? 1 : 0}${showP99 ? 1 : 0}${showInput ? 1 : 0}|${themeId}|${themeTag}`;
    const kpiRow = memo(v, `${keyPrefix}-kpi-m`, kpiKey, () => {
        const kpiItems = [
            ui.text(`${p995} ms`, KPI_HERO),
            ui.text("p99.5", MICRO),
        ];
        if (showP50P95) {
            kpiItems.push(
                sepDot(`${keyPrefix}-ks1`),
                ui.text("p50", MICRO),
                ui.text(p50, META_MED),
                sepDot(`${keyPrefix}-ks2`),
                ui.text("p95", MICRO),
                ui.text(p95, META_MED)
            );
        }
        if (showP99) {
            kpiItems.push(sepDot(`${keyPrefix}-ks3`), ui.text("p99", MICRO), ui.text(p99, META_MED));
        }
        if (showInput && inputStr !== "") {
            kpiItems.push(sepDot(`${keyPrefix}-ks4`), ui.text("Input", MICRO), ui.text(`${inputStr} ms`, META));
        }
        return ui.row({ key: `${keyPrefix}-kpi`, w: "full", gap: 5, align: "center", shrink: false }, kpiItems);
    });

    // Structural chart memos: never keyed on 1 Hz KPI text (`allocStr`, `p995`, `actText`, etc.)
    // so live `histogram` and `alloc` `ui.perfChart` nodes stay mounted and repaint solely via
    // passive `drawn_gen` inside paint. Explicit chart `key` stays wrapped inside `chartTray`
    // because `v.Memo` overwrites its root element's key.
    const plotKey = `${seedTag}|${budget}|${ceil}|${exactPlotH}|${themeId}|${themeTag}`;
    const plotRow = memo(v, `${keyPrefix}-plot-m`, plotKey, () => {
        // Exact pinned Y-axis ticks matching native `ui.perfChart` `y_budget` coordinates:
        // trayPad(3) + padTop(3) + max(10, exactPlotH - 4) * (1 - budget / ceil) - labelH(11) / 2.
        const topLabel = String(Math.round(ceil));
        const trayH = exactPlotH + 6;
        const innerPlotH = Math.max(10, exactPlotH - 4);
        const budgetTop = 3 + 3 + innerPlotH * (1 - budget / ceil) - 5.5;
        const showBudgetTick = budgetTop >= 14 && budgetTop <= trayH - 23;
        const axisChildren = [
            ui.box({ key: `${keyPrefix}-ax-top`, pin: { top: 3, right: 0 } }, [
                rightCell(axisW, ui.text(topLabel, AXIS_TEXT)),
            ]),
        ];
        if (showBudgetTick) {
            axisChildren.push(
                ui.box({ key: `${keyPrefix}-ax-bgt`, pin: { top: budgetTop, right: 0 } }, [
                    rightCell(axisW, ui.text(budgetLabel, AXIS_TEXT_MUTED)),
                ])
            );
        }
        axisChildren.push(
            ui.box({ key: `${keyPrefix}-ax-bot`, pin: { top: Math.max(14, trayH - 11), right: 0 } }, [
                rightCell(axisW, ui.text("0", AXIS_TEXT)),
            ])
        );
        const axisCol = ui.box({ key: `${keyPrefix}-axis`, w: axisW, h: "full", shrink: false }, axisChildren);
        const histImg = ui.perfChart({
            key: `${keyPrefix}-hist-chart`,
            kind: "histogram",
            ceilMs: ceil,
            w: "full",
            h: "full",
        });
        return ui.row({ key: `${keyPrefix}-plot-row`, w: "full", grow: 1, minH: 40, gap: 6, align: "stretch" }, [
            axisCol,
            chartTray(`${keyPrefix}-tray`, { grow: 1, minW: 48, h: "full", radius: 6, pad: 3 }, histImg),
        ]);
    });

    const allocChartKey = `${seedTag}|${axisW}|${ah}|${themeId}|${themeTag}`;
    const allocRow = memo(v, `${keyPrefix}-alloc-m`, allocChartKey, () => {
        const allocImg = ui.perfChart({
            key: `${keyPrefix}-alloc-chart`,
            kind: "alloc",
            w: "full",
            h: "full",
        });
        return ui.row({ key: `${keyPrefix}-alloc-row`, w: "full", h: ah + 4, gap: 6, align: "center", shrink: false }, [
            ui.box({ w: axisW, shrink: false }),
            chartTray(`${keyPrefix}-alloc-tray`, { grow: 1, minW: 48, h: ah + 4, radius: 4, px: 3, py: 2 }, allocImg),
        ]);
    });

    const allocMetaRow = memo(v, `${keyPrefix}-alloc-meta-m`, `${allocStr}|${axisW}|${themeId}|${themeTag}`, () =>
        ui.row(
            { key: `${keyPrefix}-alloc-meta`, w: "full", h: 13, pl: axisW + 6, align: "center", justify: "between", shrink: false },
            [ui.text("UI allocations", MICRO), ui.text(`avg ${allocStr}`, MICRO_MUTED)]
        )
    );

    const rows = [headerRow, kpiRow];
    if (stacked) {
        const ctlKey =
            `${w.capture}|${showStackedStatus ? `${statusText}:${statusMuted ? 1 : 0}` : ""}|` +
            `${tightStackedCtl ? 1 : 0}|${exportKey}|${themeId}|${themeTag}`;
        rows.push(
            memo(v, `${keyPrefix}-ctl-m`, ctlKey, () =>
                ui.row(
                    { key: `${keyPrefix}-ctl-row`, w: "full", h: 18, align: "center", justify: "between", gap: 4, shrink: false },
                    [
                        captureControls(env, snap, dark, tightStackedCtl, hasExport, exportSaving, hasFrames),
                        showStackedStatus
                            ? ui.text(statusText, statusMuted ? MICRO_MUTED : MICRO)
                            : ui.row(EMPTY_ROW_PROPS),
                    ]
                )
            )
        );
    }
    rows.push(plotRow, allocRow, allocMetaRow);

    return ui.col({ key: `${keyPrefix}-col`, w: "full", h: "full", grow: 1, minH: 0, gap: 5 }, rows);
}

function renderStageSection(env, v, snap, dark, themeId, ringSize, showInlineCaches, keyPrefix, preMode, preData, trailingReserve, sectionW, seeded) {
    const w = snap.window;
    // Read stage mode outside `v.Memo` so any host state subscriptions stay active on memo hits.
    const mode = preMode || (env.getStageMode() === "spike" ? "spike" : "avg");
    const data = preData || cachedStageData(env, w, mode);
    const isBreach = !!(w.latency && w.latency.verdict === "breach");
    const activeCulpritKey = isBreach && data.available ? data.culpritGroup : null;
    const headingCulprit = isBreach ? data.culpritPretty : null;
    const themeTag = dark ? "d" : "l";
    const reserveW = trailingReserve > 0 ? trailingReserve : 0;
    const availW = typeof sectionW === "number" && sectionW > 0 ? sectionW : 320;
    const showCulprit = !!(headingCulprit && (reserveW > 0 ? availW >= 250 : availW >= 205));
    const narrowRows = availW < 235;

    const rs = Math.max(54, Math.round(ringSize));
    const sw = rs >= 78 ? 7.5 : 6.5;
    const centerStr = data.centerMs != null ? fmt1(data.centerMs) : "—";
    // Match `renderStageRing` denominator so percentages never exceed 100% or disagree with arcs.
    const denom = Math.max(data.centerMs > 0 ? data.centerMs : 0, data.total > 0 ? data.total : 0);

    const hdrKey = `${mode}|${showCulprit ? headingCulprit : ""}|${reserveW}|${themeId}|${themeTag}`;
    const headerRow = memo(v, `${keyPrefix}-st-hdr-m`, hdrKey, () => {
        const rightBtns = [
            ghostLink(
                `${keyPrefix}-avg`,
                "Avg",
                mode === "avg",
                () => env.setStageMode("avg"),
                "Rolling mean stage durations"
            ),
            sepDot(`${keyPrefix}-ms`),
            ghostLink(
                `${keyPrefix}-spike`,
                "Spike",
                mode === "spike",
                () => env.setStageMode("spike"),
                "Worst captured frame stage breakdown"
            ),
        ];
        if (reserveW > 0) {
            rightBtns.push(ui.box({ w: reserveW, h: 1, shrink: false }));
        }
        return ui.row(
            { key: `${keyPrefix}-hdr`, w: "full", h: 18, align: "center", justify: "between", gap: 6, shrink: false },
            [
                ui.row(STAGE_HDR_LEFT_ROW, [
                    ui.text("Stages", SECTION_TITLE_NOSHRINK),
                    showCulprit
                        ? ui.row(STAGE_CULPRIT_ROW, [
                              sepDot(`${keyPrefix}-cs`),
                              ui.text(headingCulprit, MICRO_CULPRIT),
                          ])
                        : ui.row(EMPTY_ROW_PROPS),
                ]),
                ui.row(GAP2_ROW, rightBtns),
            ]
        );
    });

    // Structural chart memo: live `stageRing` updates in place inside paint via passive `stage_gen`,
    // never keyed on `ms.toFixed(2)` / `centerMs.toFixed(2)`. Wrapped in `ui.box` so `v.Memo` does
    // not overwrite the inner `ui.perfChart`'s explicit `key`.
    const ringChartKey =
        `${seeded ? `s:${seeded}:${w.revision}:${stageRingKey(data, mode, rs, themeTag, activeCulpritKey)}` : "live"}|` +
        `${mode}|${rs}|${sw}|${activeCulpritKey || "none"}|${themeTag}`;
    const ringChartEl = memo(v, `${keyPrefix}-ring-chart-m`, ringChartKey, () =>
        ui.box({ w: rs, h: rs }, [
            ui.perfChart({
                key: `${keyPrefix}-ring-chart`,
                kind: "stageRing",
                stageMode: mode,
                strokeWidth: sw,
                culpritKey: activeCulpritKey || undefined,
                w: rs,
                h: rs,
            }),
        ])
    );

    const ringCenterEl = memo(
        v,
        `${keyPrefix}-ring-ctr-m`,
        `${centerStr}|${rs >= 78 ? 1 : 0}|${themeId}|${themeTag}`,
        () =>
            ui.col(RING_CENTER_PIN, [
                ui.text(centerStr, rs >= 78 ? RING_CENTER_LG : RING_CENTER_SM),
                ui.text("ms", AXIS_TEXT_9),
            ])
    );

    const ringEl = ui.box({ key: `${keyPrefix}-ring-box`, w: rs, h: rs, shrink: false }, [
        ringChartEl,
        ringCenterEl,
    ]);

    let rowsKey;
    if (!data.available) {
        rowsKey = `empty|${data.emptyReason}|${themeId}|${themeTag}`;
    } else {
        const parts = new Array(data.slices.length);
        for (let i = 0; i < data.slices.length; i++) {
            const sl = data.slices[i];
            const pct = denom > 0 ? Math.round((sl.ms / denom) * 100) : 0;
            parts[i] = `${sl.key}:${fmt2(sl.ms)}:${pct}`;
        }
        rowsKey = `${activeCulpritKey || ""}|${narrowRows ? 1 : 0}|${themeId}|${themeTag}|${parts.join(",")}`;
    }
    const rowsEl = memo(v, `${keyPrefix}-st-rows-m`, rowsKey, () => {
        if (!data.available) {
            return ui.col({ key: `${keyPrefix}-empty`, grow: 1, minW: 0, center: true, py: 8 }, [
                ui.text(data.emptyReason, MICRO),
            ]);
        }
        const pal = getPalette(dark);
        const rowH = data.slices.length >= 8 ? 13 : data.slices.length >= 7 ? 14 : 15;
        const rowGap = data.slices.length >= 7 ? 1.5 : 2.5;
        const rowGapX = narrowRows ? 4 : 6;
        const valW = narrowRows ? 42 : 48;
        const pctW = narrowRows ? 22 : 27;
        const styleSet = STAGE_ROW_STYLES[rowH][narrowRows ? 1 : 0];
        const rowNodes = new Array(data.slices.length);
        for (let idx = 0; idx < data.slices.length; idx++) {
            const sl = data.slices[idx];
            const isCulprit = !!(activeCulpritKey && sl.key === activeCulpritKey);
            const swatchProps = isCulprit
                ? pal.stageSwatchCulprit
                : pal.stageSwatchBoxes[sl.rampIndex] || pal.stageSwatchFallback;
            const pct = denom > 0 ? Math.round((sl.ms / denom) * 100) : 0;
            // Positional key prevents live rank swaps from mid-spring overlapping text.
            rowNodes[idx] = ui.row(
                { key: `${keyPrefix}-r-${idx}`, w: "full", h: rowH, align: "center", gap: rowGapX },
                [
                    ui.box(swatchProps),
                    ui.row(STAGE_LABEL_WRAP, [
                        ui.text(sl.label, isCulprit ? styleSet.labelCulprit : styleSet.labelNormal),
                    ]),
                    rightCell(valW, ui.text(`${fmt2(sl.ms)} ms`, styleSet.value)),
                    rightCell(pctW, ui.text(`${pct}%`, styleSet.pct)),
                ]
            );
        }
        return ui.col({ key: `${keyPrefix}-rows`, grow: 1, minW: 0, gap: rowGap, justify: "center" }, rowNodes);
    });

    const children = [
        headerRow,
        ui.row({ key: `${keyPrefix}-body`, w: "full", grow: 1, minH: 0, gap: narrowRows ? 8 : 12, align: "center" }, [
            ringEl,
            rowsEl,
        ]),
    ];

    if (showInlineCaches) {
        const memoCache = fmtCachePct(w.caches?.memo, false);
        const paintCache = fmtCachePct(w.caches?.paint, false);
        const appCache = fmtCachePct(w.caches?.app, false);
        const cacheKey =
            `${memoCache.text}:${memoCache.cold ? 1 : 0}|` +
            `${paintCache.text}:${paintCache.cold ? 1 : 0}|` +
            `${appCache.text}:${appCache.cold ? 1 : 0}|${themeId}|${themeTag}`;
        children.push(
            memo(v, `${keyPrefix}-st-cache-m`, cacheKey, () => {
                const pal = getPalette(dark);
                const cItem = (label, res, k) =>
                    ui.row({ key: k, gap: 4, align: "center", shrink: false }, [
                        ui.text(label, MICRO),
                        ui.text(res.text, res.cold ? pal.metaMedAmber : META_MED),
                    ]);
                return ui.col(STAGE_CACHE_WRAP, [
                    hRule(`${keyPrefix}-cr`),
                    ui.row(
                        { key: `${keyPrefix}-caches`, w: "full", h: 17, align: "center", justify: "between", gap: 6, shrink: false },
                        [
                            ui.text("Cache", MICRO_MUTED),
                            ui.row(GAP6_ROW, [
                                cItem("Memo", memoCache, `${keyPrefix}-cm`),
                                sepDot(`${keyPrefix}-cs1`),
                                cItem("Paint", paintCache, `${keyPrefix}-cp`),
                                sepDot(`${keyPrefix}-cs2`),
                                cItem("App", appCache, `${keyPrefix}-ca`),
                            ]),
                        ]
                    ),
                ]);
            })
        );
    }

    return ui.col({ key: `${keyPrefix}-col`, w: "full", h: "full", grow: 1, minH: 0, gap: 5 }, children);
}

function renderMemoryHeader(keyPrefix, dark, nonRssPrimary, showRestInline, restDropMb, showSlopeInline, slopeText, climbing, trailingActions) {
    const headerRight = [];
    if (showRestInline) {
        const restPrefix = nonRssPrimary ? "RSS rest " : "Rest ";
        headerRight.push(
            ui.text(`${restPrefix}${restDropMb > 0 ? "-" : "+"}${Math.abs(restDropMb)} MB`, MICRO_MUTED),
            sepDot(`${keyPrefix}-rs`)
        );
    }
    if (showSlopeInline) {
        headerRight.push(ui.text(slopeText, climbing ? getPalette(dark).metaAmberMed : META_FAINT));
    }
    if (trailingActions) {
        const actionNode = typeof trailingActions === "function" ? trailingActions() : trailingActions;
        if (headerRight.length > 0) headerRight.push(ui.box(SPACER_2X1));
        headerRight.push(actionNode);
    }
    return ui.row(
        { key: `${keyPrefix}-hdr`, w: "full", h: 18, align: "center", justify: "between", gap: 6, shrink: false },
        [ui.text("Memory", SECTION_TITLE), ui.row(GAP5_ROW, headerRight)]
    );
}

function renderMemorySection(env, v, snap, dark, themeId, sparkW, sparkH, keyPrefix, trailingActions, actionsKey, seeded) {
    const p = snap.process;
    const ms = cachedMemoryState(env, p);
    const mem = ms.mem;
    const themeTag = dark ? "d" : "l";
    const pm = mem.supported && !mem.waiting ? ms.pm : null;
    const bd = ms.bd;
    const nonRssPrimary = !!(pm && pm.kind !== "rss");
    const hasActions = !!trailingActions;
    const actKey = actionsKey || (hasActions ? "1" : "0");
    const showRestInline = mem.restDropMb !== null && (!hasActions || sparkW >= 340);
    const showSlopeInline = !hasActions || sparkW >= (nonRssPrimary ? 275 : 255);

    if (!mem.supported || mem.waiting) {
        const idleKey = `${mem.supported ? "wait" : "unavail"}|${showSlopeInline ? 1 : 0}|${actKey}|${themeId}|${themeTag}`;
        return memo(v, `${keyPrefix}-mem-idle-m`, idleKey, () => {
            const headerRow = renderMemoryHeader(
                keyPrefix,
                dark,
                false,
                false,
                null,
                showSlopeInline,
                "—",
                false,
                trailingActions
            );
            const trayKey = mem.supported ? `${keyPrefix}-wait` : `${keyPrefix}-unavail`;
            const msg = mem.supported ? "Waiting for memory sample" : "Process memory unavailable on web";
            return ui.col({ key: `${keyPrefix}-col`, w: "full", h: "full", grow: 1, minH: 0, gap: 5 }, [
                headerRow,
                chartTray(trayKey, { w: "full", grow: 1, minH: 48, radius: 6, pad: 8 }, ui.col(FULL_CENTER_COL, [ui.text(msg, MICRO)])),
            ]);
        });
    }

    // Preserve `chartTray` `minH: 48` by only showing the 3 pt split bar + 3 pt gap when `sparkH >= 54`.
    const showSplitBar = !!bd && sparkH >= 54;
    const effSparkH = showSplitBar ? sparkH - 6 : sparkH;
    const rowBudgetTier = effSparkH >= 72 ? 4 : effSparkH >= 56 ? 3 : 2;
    // Keep "RSS peak" explicit beside Private WS; omit from hero (still in tooltip) when too narrow.
    const showHeroPeak = !(pm.kind === "privateWs" && sparkW < 224);

    const climbing = mem.slopeMbS !== null && mem.slopeMbS >= 0.25;
    const slopePrefix = nonRssPrimary ? "RSS " : "";
    const slopeText = mem.slopeMbS === null ? "—" : `${slopePrefix}${fmtSignedRate(mem.slopeMbS, 1)}`;
    const hdrKey =
        `${showRestInline ? `${nonRssPrimary ? 1 : 0}:${mem.restDropMb}` : ""}|` +
        `${showSlopeInline ? `${slopeText}:${climbing ? 1 : 0}` : ""}|${actKey}|${themeId}|${themeTag}`;
    const headerRow = memo(v, `${keyPrefix}-mem-hdr-m`, hdrKey, () =>
        renderMemoryHeader(
            keyPrefix,
            dark,
            nonRssPrimary,
            showRestInline,
            mem.restDropMb,
            showSlopeInline,
            slopeText,
            climbing,
            trailingActions
        )
    );

    const s = mem.latest;
    const isPrivateWs = pm.kind === "privateWs";
    const heapTrimmed = isHeapExceedingPrimary(pm);
    const alloc = bd || allocatorCommitInfo(pm);
    const priStr = fmtMb(pm.bytes, false);
    const peakStr = pm.peakBytes != null ? fmtMb(pm.peakBytes, false) : "";
    const heapStr = fmtMb(s.heapLiveBytes, false);
    const nonHeapStr = bd ? fmtMb(bd.nonHeapPrivateBytes, false) : "";
    const approxOtherStr = bd && bd.barHasSlack && bd.approxOtherResidentBytes !== null ? fmtMb(bd.approxOtherResidentBytes, false) : "";
    const allocKey = alloc
        ? `${alloc.allocCommitBytes !== null ? fmtMb(alloc.allocCommitBytes, false) : ""}:` +
          `${alloc.allocatorGapBytes !== null ? fmtMb(alloc.allocatorGapBytes, false) : ""}:` +
          `${alloc.allocReservedBytes !== null ? fmtMb(alloc.allocReservedBytes, false) : ""}:` +
          `${alloc.nonAllocCommitBytes !== null ? fmtMb(alloc.nonAllocCommitBytes, false) : ""}`
        : "";

    const heroKey =
        `${pm.kind}|${priStr}|${showHeroPeak ? 1 : 0}|${peakStr}|${heapStr}|` +
        `${bd ? `${bd.heapPct}:${bd.overheadPct}:${nonHeapStr}:${approxOtherStr}` : ""}|` +
        `${heapTrimmed ? 1 : 0}|${allocKey}|${themeId}|${themeTag}`;
    const heroRow = memo(v, `${keyPrefix}-mem-hero-m`, heroKey, () => {
        const trimmedHeroHelp = heapTrimmed
            ? `${pm.label} ${priStr} · Heap live ${heapStr} · ${HEAP_EXCEEDS_WS_NOTE}`
            : null;
        const baseHeroPriHelp = bd
            ? `${memorySplitTooltip(pm, bd)} · Task Manager Memory`
            : trimmedHeroHelp
              ? `${trimmedHeroHelp} · Task Manager Memory`
              : "Private WS = Task Manager Memory; RSS adds shareable working set (DLLs, mapped files, and shared memory).";
        const heroPriHelp =
            !showHeroPeak && pm.peakBytes !== null ? `${baseHeroPriHelp} · RSS peak ${peakStr}` : baseHeroPriHelp;
        const nonPrivateHeroHelp = bd ? memorySplitTooltip(pm, bd) : trimmedHeroHelp;
        const heroItems =
            isPrivateWs || nonPrivateHeroHelp
                ? [
                      ui.row(
                          {
                              key: `${keyPrefix}-hero-pri`,
                              gap: 5,
                              align: "center",
                              shrink: false,
                              help: isPrivateWs ? heroPriHelp : nonPrivateHeroHelp,
                              helpSide: "top",
                          },
                          [ui.text(priStr, KPI_HERO), ui.text(pm.label, MICRO)]
                      ),
                  ]
                : [ui.text(priStr, KPI_HERO), ui.text(pm.label, MICRO)];

        if (pm.peakBytes != null && showHeroPeak) {
            heroItems.push(sepDot(`${keyPrefix}-pk`));
            if (isPrivateWs) {
                heroItems.push(
                    ui.row(
                        {
                            key: `${keyPrefix}-hero-pk`,
                            gap: 5,
                            align: "center",
                            shrink: false,
                            help: "Peak total working set (RSS); Windows does not report peak Private WS.",
                            helpSide: "top",
                        },
                        [ui.text(pm.peakLabel, MICRO), ui.text(peakStr, META)]
                    )
                );
            } else {
                heroItems.push(ui.text(pm.peakLabel, MICRO), ui.text(peakStr, META));
            }
        }
        return ui.row({ key: `${keyPrefix}-hero`, w: "full", gap: 5, align: "center", shrink: false }, heroItems);
    });

    // Structural chart memo: live `memorySpark` updates in place inside paint via passive `mem_gen`,
    // never keyed on monotonic 1 Hz `p.revision` or `memTip`. Staying passive intentionally lets
    // quiet sub-MB noise (identical rounded labels) preserve idle-paint skips and `App::on_rest`.
    const sparkKey = `${seeded ? `s:${seeded}:${p ? p.revision : 0}` : "live"}|${pm.kind}|${themeId}|${themeTag}`;
    const sparkTrayEl = memo(v, `${keyPrefix}-mem-spark-m`, sparkKey, () =>
        chartTray(
            `${keyPrefix}-tray`,
            {
                w: "full",
                grow: 1,
                minH: 48,
                radius: 6,
                pad: 3,
                help: SPARK_HELP[pm.kind] || SPARK_HELP.rss,
                helpSide: "top",
            },
            ui.perfChart({ key: `${keyPrefix}-spark-chart`, kind: "memorySpark", w: "full", h: "full" })
        )
    );

    const visualBlock = showSplitBar
        ? ui.col({ key: `${keyPrefix}-vis`, w: "full", grow: 1, minH: 54, gap: 3 }, [
              sparkTrayEl,
              memo(
                  v,
                  `${keyPrefix}-mem-split-m`,
                  `${pm.kind}|${priStr}|${heapStr}|${nonHeapStr}|${bd.heapPct}|` +
                      `${Math.round(bd.barLiveFrac * 1000)}|` +
                      `${bd.barHasSlack ? `${Math.round(bd.barSlackFrac * 1000)}:${approxOtherStr}` : "0"}|` +
                      `${allocKey}|${themeId}|${themeTag}`,
                  () => memorySplitBar(`${keyPrefix}-split`, dark, pm, bd)
              ),
          ])
        : sparkTrayEl;

    const rssStr = isPrivateWs ? fmtMb(pm.rssBytes, false) : "";
    const sharedStr = isPrivateWs && pm.sharedBytes !== null ? fmtMb(pm.sharedBytes, false) : "";
    const commitStr = isPrivateWs && rowBudgetTier >= 3 ? fmtMb(pm.commitBytes, false) : "";
    const secStr = !isPrivateWs ? fmtMb(pm.secondary.bytes, false) : "";
    const rowsKey =
        `${pm.kind}|${isPrivateWs ? `${rssStr}:${sharedStr}:${commitStr}` : `${pm.secondary.label}:${secStr}`}|` +
        `${peakStr}|${heapStr}|${bd ? `${bd.heapPct}:${bd.overheadPct}:${nonHeapStr}` : ""}|` +
        `${heapTrimmed ? 1 : 0}|${allocKey}|${rowBudgetTier}|${showHeroPeak ? 1 : 0}|${themeId}|${themeTag}`;
    const rowsEl = memo(v, `${keyPrefix}-mem-rows-m`, rowsKey, () => {
        const heapSub = bd ? `${bd.heapPct}%` : null;
        const heapHelp = bd
            ? `Counted allocator live heap bytes (${bd.heapPct}% of ${pm.label}; ${nonHeapStr} / ${bd.overheadPct}% ${isPrivateWs ? "non-heap private" : "overhead"})`
            : heapTrimmed
              ? `Counted allocator live heap bytes · ${HEAP_EXCEEDS_WS_NOTE}`
              : "Counted allocator live heap bytes";

        const metricDefs = [];
        if (isPrivateWs) {
            const baseRssHelp =
                pm.sharedBytes !== null
                    ? `Total working set (Private WS + ≈ ${sharedStr} shareable WS: DLLs, mapped files, and shared memory)`
                    : "Total working set (includes shareable DLLs, mapped files, and shared memory)";
            const rssHelp =
                !showHeroPeak && pm.peakBytes !== null ? `${baseRssHelp} · RSS peak ${peakStr}` : baseRssHelp;
            metricDefs.push({ key: `${keyPrefix}-rss`, label: "RSS", value: rssStr, help: rssHelp });
            if (rowBudgetTier >= 4 && pm.sharedBytes !== null) {
                metricDefs.push({
                    key: `${keyPrefix}-shared`,
                    label: "Shared WS",
                    value: `≈ ${sharedStr}`,
                    help: "Approximate shareable working set (RSS − Private WS): shared DLLs, mapped files, and shared memory",
                });
            }
            if (rowBudgetTier >= 3) {
                let commitHelp = "Private committed virtual memory (PrivateUsage)";
                if (alloc && alloc.allocCommitBytes !== null) {
                    const resNote =
                        alloc.allocReservedBytes !== null
                            ? `, ${fmtMb(alloc.allocReservedBytes, false)} reserved`
                            : "";
                    const otherNote =
                        alloc.nonAllocCommitBytes !== null
                            ? ` + Non-alloc ${fmtMb(alloc.nonAllocCommitBytes, false)} (GPU, stacks, OS heap)`
                            : "";
                    commitHelp =
                        alloc.allocatorGapBytes !== null && pm.heapBytes !== null
                            ? `${commitHelp}: Heap live ${heapStr} + Mimalloc slack ≈ ${fmtMb(alloc.allocatorGapBytes, false)} (commit ${fmtMb(alloc.allocCommitBytes, false)}${resNote})${otherNote}`
                            : `${commitHelp}: Mimalloc commit ${fmtMb(alloc.allocCommitBytes, false)}${resNote}${otherNote}`;
                }
                metricDefs.push({
                    key: `${keyPrefix}-commit`,
                    label: "Commit",
                    value: commitStr,
                    help: commitHelp,
                });
            }
            metricDefs.push({
                key: `${keyPrefix}-heap`,
                label: "Heap live",
                sub: heapSub,
                value: heapStr,
                help: heapHelp,
            });
        } else {
            const secHelp =
                pm.secondary.label === "Anon RSS"
                    ? "Anonymous resident memory (RssAnon); excludes file-backed mappings"
                    : undefined;
            metricDefs.push({
                key: `${keyPrefix}-sec`,
                label: pm.secondary.label,
                value: secStr,
                help: secHelp,
            });
            metricDefs.push({
                key: `${keyPrefix}-heap`,
                label: "Heap live",
                sub: heapSub,
                value: heapStr,
                help: heapHelp,
            });
        }

        const dense = metricDefs.length >= 3;
        const rowH = dense ? 14 : 15;
        const rowGap = dense ? 1.5 : 2;
        const valW = metricDefs.length >= 4 ? 68 : 62;
        const labelStyle = dense ? ROW_LABEL_DENSE : ROW_LABEL;
        const valueStyle = dense ? ROW_VALUE_DENSE : ROW_VALUE;
        const metricRows = metricDefs.map((d) => {
            const rowProps = { key: d.key, w: "full", h: rowH, align: "center", justify: "between", gap: 6 };
            if (d.help) {
                rowProps.help = d.help;
                rowProps.helpSide = "top";
            }
            const leftNode = d.sub
                ? ui.row(MEM_SUB_ROW, [ui.text(d.label, labelStyle), ui.text(d.sub, MICRO)])
                : ui.text(d.label, labelStyle);
            return ui.row(rowProps, [leftNode, rightCell(valW, ui.text(d.value, valueStyle))]);
        });
        return ui.col({ key: `${keyPrefix}-rows`, w: "full", gap: rowGap, shrink: false }, metricRows);
    });

    return ui.col({ key: `${keyPrefix}-col`, w: "full", h: "full", grow: 1, minH: 0, gap: 5 }, [
        headerRow,
        heroRow,
        visualBlock,
        rowsEl,
    ]);
}

// ---- Layout 1: Bottom · Full (`h: 224` card in `window.bottom`) --------------------------------

// Pinned `[chevron] [×]` on `perf-bottom-card`: two 20x20 buttons (`gap: 2` = 42 pt) at `right: 12`.
const BOTTOM_CTL_SIZE = 20;
const BOTTOM_CTL_ICON = 13;
const BOTTOM_CTL_RIGHT = 12;
const BOTTOM_CTL_PAIR_W = BOTTOM_CTL_SIZE * 2 + 2;

function renderBottomFullBody(env, v, snap, winW, cardH, dark, themeId, seeded) {
    const cardW = Math.max(240, winW - 16);
    const innerH = cardH - 20;
    const allocH = 14;
    // Exact fixed siblings + gaps + tray pads: 79 + allocH = 93 (unstacked), + 23 = 116 (stacked).
    const unstackedPlotH = Math.max(34, innerH - 93);
    const stackedPlotH = Math.max(34, innerH - 116);
    const sparkH = Math.max(40, innerH - 89);
    // Card has `px: 14`; pinned pair covers `[W - 54, W - 12]` -> reserve `54 - 14 = 40 pt`.
    const fullReserve = BOTTOM_CTL_RIGHT + BOTTOM_CTL_PAIR_W - 14;

    // Exact horizontal chrome: px(14)*2 = 28; each divider adds 2*gap(14) + rule(0.5) = 28.5.
    const showMem = cardW >= 720;
    const showStages = cardW >= 540;

    const cols = [];
    if (showMem && showStages) {
        const avail = Math.max(240, cardW - 85);
        // Continuous monotonic clamp (<= 340 pt on ultrawide); extra room goes to Frame time.
        const stageW = Math.min(340, Math.max(210, Math.floor(avail * 0.27)));
        const memW = Math.min(340, Math.max(200, Math.floor(avail * 0.24)));
        const frameW = Math.max(180, avail - stageW - memW);
        const ringSize = Math.min(86, Math.max(54, Math.floor(Math.min(innerH - 56, stageW * 0.31))));
        const tightAct = memW < 280;
        const actions = () => slotActions("bf", env, "right", tightAct, fullReserve);
        const stacked3 = env.canExport() && frameW < 268;
        cols.push(
            ui.col({ key: "bf-c1", grow: 1, minW: 0, h: "full" }, [
                renderFrameSection(
                    env,
                    v,
                    snap,
                    dark,
                    themeId,
                    frameW - 32,
                    stacked3 ? stackedPlotH : unstackedPlotH,
                    allocH,
                    { stacked: stacked3 },
                    "bf",
                    seeded
                ),
            ]),
            vRule("bf-div-1"),
            ui.col({ key: "bf-c2", w: stageW, shrink: false, h: "full" }, [
                renderStageSection(env, v, snap, dark, themeId, ringSize, stageW >= 245 && innerH >= 170, "bf", null, null, 0, stageW, seeded),
            ]),
            vRule("bf-div-2"),
            ui.col({ key: "bf-c3", w: memW, shrink: false, h: "full" }, [
                renderMemorySection(env, v, snap, dark, themeId, memW - 10, sparkH, "bf", actions, `r:${tightAct ? 1 : 0}:${fullReserve}`, seeded),
            ])
        );
    } else if (showStages) {
        const avail = Math.max(200, cardW - 57);
        const stageW = Math.min(270, Math.max(200, Math.floor(avail * 0.40)));
        const frameW = Math.max(160, avail - stageW);
        const ringSize = Math.min(74, Math.max(54, Math.floor(Math.min(innerH - 56, stageW * 0.30))));
        const actions = () => slotActions("bf", env, "right", true, 0);
        const stacked = frameW < (env.canExport() ? 364 : 340);
        cols.push(
            ui.col({ key: "bf-c1", grow: 1, minW: 0, h: "full" }, [
                renderFrameSection(
                    env,
                    v,
                    snap,
                    dark,
                    themeId,
                    frameW - 32,
                    stacked ? stackedPlotH : unstackedPlotH,
                    allocH,
                    { stacked, trailingActions: actions, actionsKey: "r:1:0" },
                    "bf",
                    seeded
                ),
            ]),
            vRule("bf-div-1"),
            ui.col({ key: "bf-c2", w: stageW, shrink: false, h: "full" }, [
                renderStageSection(env, v, snap, dark, themeId, ringSize, false, "bf", null, null, fullReserve + 2, stageW, seeded),
            ])
        );
    } else {
        const frameW = Math.max(160, cardW - 28);
        const actions = () => slotActions("bf", env, "right", true, fullReserve);
        const stacked = frameW < (env.canExport() ? 444 : 420);
        cols.push(
            ui.col({ key: "bf-c1", grow: 1, minW: 0, h: "full" }, [
                renderFrameSection(
                    env,
                    v,
                    snap,
                    dark,
                    themeId,
                    frameW - 32,
                    stacked ? stackedPlotH : unstackedPlotH,
                    allocH,
                    { stacked, trailingActions: actions, actionsKey: `r:1:${fullReserve}` },
                    "bf",
                    seeded
                ),
            ])
        );
    }

    return ui.row(
        {
            key: "perf-bottom-full",
            w: "full",
            h: "full",
            px: 14,
            py: 10,
            gap: 14,
            align: "stretch",
        },
        cols
    );
}

// ---- Layout 2: Bottom · Tape (default chromeless `46 pt` seismograph card) ---------------------

function renderBottomTapeBody(env, v, snap, winW, dark, themeId, forcedCompact, seeded) {
    const cardW = Math.max(240, winW - 16);
    const w = snap.window;
    const l = w.latency;
    const p = snap.process;
    const budget = l.budgetMs || BUDGET_MS;
    const ceil = resolveCeil(w, budget);
    const ms = cachedMemoryState(env, p);
    const mem = ms.mem;
    const climbing = mem.slopeMbS !== null && mem.slopeMbS >= 0.25;

    const innerW = Math.max(0, cardW - BOTTOM_CTL_RIGHT * 2);
    const ctlReserve = forcedCompact ? BOTTOM_CTL_SIZE : BOTTOM_CTL_PAIR_W;
    const showStage = cardW >= 520;
    const showMem = cardW >= 440;
    const showSlope = climbing && cardW >= 660;
    const showAct = cardW >= 290;
    const canExport = env.canExport();
    // Conservative left KPI width (`led + p99.5 + label [+ activity]`) so ultra-narrow tape rows
    // never push `bt-export` underneath the pinned `[chevron] [×]` controls.
    const leftEstW = showAct ? 156 : 108;
    const showExport = canExport && innerW - ctlReserve - BOTTOM_CTL_SIZE - 12 >= 100;
    const exportReserve = showExport ? BOTTOM_CTL_SIZE + 2 : 0;
    const showTray = showMem || innerW - leftEstW - exportReserve - ctlReserve - 20 >= 48;
    const hasFrames = snapHasFrames(snap);
    const exportSaving = showExport && env.getExportState() === "saving";
    const exportKey = showExport ? `${exportSaving ? 1 : 0}:${hasFrames ? 1 : 0}` : "0";
    const tapeH = 26;
    const themeTag = dark ? "d" : "l";

    const pm = ms.pm;
    const p995 = fmtBinShort(l.p995, budget);
    const actKind = w.activity ? w.activity.kind || "" : "";
    const act = showAct ? fmtActivity(w.activity, false) : "";
    const stage = showStage ? tapeStageSummary(w) : null;
    const stageKey = stage ? `${stage.label}:${stage.highlight ? 1 : 0}` : "";
    const showMemBlock = showMem && mem.supported;
    const memStr = showMemBlock ? (mem.latest ? fmtMb(pm.bytes, false) : "—") : "";
    const memTip = showMemBlock ? cachedMemoryTooltip(ms) : undefined;
    const slopeStr =
        showMemBlock && showSlope
            ? `${pm.kind === "privateWs" ? "RSS " : ""}${fmtSignedRate(mem.slopeMbS, 1)}`
            : "";

    const leftEl = memo(
        v,
        "bt-left-m",
        `${p995}|${actKind}|${act}|${l.verdict}|${showAct ? 1 : 0}|${showTray ? 1 : 0}|${themeId}|${themeTag}`,
        () => {
            const leftItems = [
                ledDot("bt-led", dark, l.verdict, actKind),
                ui.text(`${p995} ms`, KPI_VALUE_13),
                ui.text("p99.5", MICRO),
            ];
            if (showAct) {
                leftItems.push(sepDot("bt-s0"), ui.text(act, META));
            }
            return ui.row(
                { key: "bt-left", gap: 6, align: "center", shrink: !showTray, minW: 0, clip: !showTray },
                leftItems
            );
        }
    );

    const rowChildren = [leftEl];
    if (showTray) {
        // Structural chart memo: live `tapeH` updates inside paint via passive `drawn_gen`,
        // never remounted when 1 Hz KPI text (`p995`, `act`, `stageKey`, `memStr`, `memTip`) changes.
        const trayKey = `${seeded ? `s:${seeded}:${w.revision}` : "live"}|${ceil}|${tapeH}|${themeId}|${themeTag}`;
        rowChildren.push(
            memo(v, "bt-tray-m", trayKey, () =>
                chartTray(
                    "bt-tray",
                    { grow: 1, minW: 48, h: tapeH + 4, radius: 5, pad: 2 },
                    ui.perfChart({ key: "bt-tape-chart", kind: "tapeH", ceilMs: ceil, w: "full", h: tapeH })
                )
            )
        );
    }

    const rightItems = [];
    if (stage) {
        rightItems.push(
            memo(v, "bt-stg-m", `${stageKey}|${themeId}|${themeTag}`, () =>
                ui.row({ key: "bt-stg", gap: 4, align: "center", shrink: false }, [
                    stage.highlight ? ui.box(getPalette(dark).btStageDot) : ui.row(EMPTY_ROW_PROPS),
                    ui.text(stage.label, stage.highlight ? META_STAGE_HI : META_STAGE_LO),
                ])
            )
        );
    }
    if (showMemBlock) {
        if (rightItems.length > 0) rightItems.push(sepDot("bt-s2"));
        rightItems.push(
            memo(
                v,
                "bt-mem-m",
                `${memStr}|${showSlope ? slopeStr : ""}|${memTip || ""}|${themeId}|${themeTag}`,
                () => {
                    const memProps = { key: "bt-mem", gap: 4, align: "center", shrink: false };
                    if (memTip) {
                        memProps.help = memTip;
                        memProps.helpSide = "top";
                    }
                    return ui.row(memProps, [
                        ui.text(memStr, META_MED),
                        showSlope
                            ? ui.text(slopeStr, getPalette(dark).microAmberMed)
                            : ui.row(EMPTY_ROW_PROPS),
                    ]);
                }
            )
        );
    }
    // Export aligns cleanly beside the persistent pinned `[chevron] [×]` controls (2 pt gap).
    rightItems.push(
        memo(v, "bt-act-m", `${exportKey}|${ctlReserve}|${showExport ? 1 : 0}|${themeId}|${themeTag}`, () => {
            const reserveSpacer = ui.box({ w: ctlReserve, h: 1, shrink: false });
            const tailBtns = showExport
                ? [exportButton("bt-export", env, hasFrames, true, BOTTOM_CTL_SIZE, exportSaving), reserveSpacer]
                : [reserveSpacer];
            return ui.row({ key: "bt-act", gap: 2, align: "center", shrink: false }, tailBtns);
        })
    );
    rowChildren.push(ui.row({ key: "bt-right", gap: 7, align: "center", shrink: false }, rightItems));

    return ui.row(
        {
            key: "perf-bottom-tape",
            w: "full",
            h: "full",
            px: BOTTOM_CTL_RIGHT,
            gap: 10,
            align: "center",
            justify: showTray ? "start" : "between",
            clip: true,
        },
        rowChildren
    );
}

function renderBottomSlot(env, v, snap, winW, availH, dark, themeId, compact, seeded) {
    const forcedCompact = typeof availH === "number" && availH > 0 && availH < 340;
    const effectiveCompact = compact || forcedCompact;
    const cardH = effectiveCompact
        ? BOTTOM_TAPE_H
        : typeof availH === "number" && availH > 0
          ? Math.min(BOTTOM_FULL_H, Math.max(156, Math.floor(availH * 0.48)))
          : BOTTOM_FULL_H;
    const pinTop = effectiveCompact ? (BOTTOM_TAPE_H - BOTTOM_CTL_SIZE) / 2 : 9;
    const body = effectiveCompact
        ? renderBottomTapeBody(env, v, snap, winW, dark, themeId, forcedCompact, seeded)
        : renderBottomFullBody(env, v, snap, winW, cardH, dark, themeId, seeded);

    return ui.col({ key: "perf-bottom-slot", w: "full", px: 8, pb: 8, shrink: false }, [
        ui.box(
            {
                key: "perf-bottom-card",
                w: "full",
                h: cardH,
                radius: 10,
                fill: "bg-base",
                border: "border-base",
                borderWidth: 0.5,
                clip: true,
            },
            [
                body,
                memo(
                    v,
                    "perf-bottom-pin",
                    `${effectiveCompact ? 1 : 0}:${forcedCompact ? 1 : 0}:${pinTop}:${dark ? 1 : 0}:${themeId}`,
                    () =>
                        pinnedCardControls(
                            "perf-bottom",
                            "chevron-up",
                            env,
                            effectiveCompact,
                            forcedCompact,
                            { top: pinTop, right: BOTTOM_CTL_RIGHT },
                            BOTTOM_CTL_SIZE,
                            BOTTOM_CTL_ICON
                        )
                ),
            ]
        ),
    ]);
}

// ---- Layout 3: Right · Full (`w: clamp(300..340)` in `window.right`) ---------------------------

// Pinned `[chevron] [×]` on `perf-right-card`: two 18x18 buttons (`gap: 2` = 38 pt) at the exact
// same `(top: 10, right: 7)` inside both `52 pt` Tape and `300..340 pt` Full (zero cursor shift).
const RIGHT_CTL_SIZE = 18;
const RIGHT_CTL_ICON = 12;
const RIGHT_CTL_TOP = 10;
const RIGHT_CTL_RIGHT = 7;
const RIGHT_CTL_PAIR_W = RIGHT_CTL_SIZE * 2 + 2;

function rightFullCardWidth(availWinW) {
    // Always preserve >= 280 pt usable space in `window-main` (even in a 420x360 Settings window!).
    const maxForMain = Math.max(120, Math.floor(availWinW - MAIN_MIN_W - 8));
    const preferred = availWinW >= 1200 ? 340 : 300;
    return Math.min(preferred, maxForMain);
}

function renderRightFullBody(env, v, snap, cardW, availH, dark, themeId, seeded) {
    const cardH = Math.max(200, availH - 8);
    const innerW = Math.max(160, cardW - 28);
    const innerH = Math.max(176, cardH - 20);
    // Card has `px: 14`; pinned pair covers `[W - 45, W - 7]` -> reserve `45 - 14 = 31 pt`.
    const fullReserve = RIGHT_CTL_RIGHT + RIGHT_CTL_PAIR_W - 14;

    const showStages = innerH >= 280;
    const showMem = showStages && innerH >= 420;

    const hasLower = showStages || showMem;
    const frameH = showMem
        ? Math.max(185, Math.min(285, Math.floor(innerH * 0.37)))
        : showStages
          ? Math.max(150, Math.floor(innerH * 0.50))
          : innerH;
    const allocH = 15;
    // Exact fixed siblings + gaps + tray pads (stacked, allocH = 15): 79 + 15 + 18 + 5 = 117.
    const plotH = Math.max(34, frameH - 117);
    const ringSize = innerW >= 300 ? 84 : innerW >= 230 ? 68 : 54;
    const stageMode = showStages ? (env.getStageMode() === "spike" ? "spike" : "avg") : null;
    const stageData = showStages ? cachedStageData(env, snap.window, stageMode) : null;
    const stageRows = stageData ? Math.max(6, stageData.slices.length) : 6;
    const stagesH = Math.max(ringSize + 68, stageRows * 16 + 72);
    const memAvailH = Math.max(120, innerH - frameH - stagesH - 49);
    const sparkH = Math.max(40, memAvailH - 89);

    const actions = () => slotActions("rf", env, "bottom", true, fullReserve);
    const s1Props = hasLower
        ? { key: "rf-s1", w: "full", h: frameH, shrink: false }
        : { key: "rf-s1", w: "full", grow: 1, minH: 0, shrink: false };
    const sections = [
        ui.col(s1Props, [
            renderFrameSection(
                env,
                v,
                snap,
                dark,
                themeId,
                innerW - 26,
                plotH,
                allocH,
                { stacked: true, trailingActions: actions, actionsKey: `b:1:${fullReserve}` },
                "rf",
                seeded
            ),
        ]),
    ];
    if (showStages) {
        const s2Props = showMem
            ? { key: "rf-s2", w: "full", h: stagesH, shrink: false }
            : { key: "rf-s2", w: "full", grow: 1, minH: 0, shrink: false };
        sections.push(
            hRule("rf-div-1"),
            ui.col(s2Props, [
                renderStageSection(env, v, snap, dark, themeId, ringSize, innerW >= 230, "rf", stageMode, stageData, 0, innerW, seeded),
            ])
        );
    }
    if (showMem) {
        sections.push(
            hRule("rf-div-2"),
            ui.col({ key: "rf-s3", w: "full", grow: 1, minH: 130 }, [
                renderMemorySection(env, v, snap, dark, themeId, innerW - 8, sparkH, "rf", null, "0", seeded),
            ])
        );
    }

    return ui.col(
        {
            key: "perf-right-full",
            w: "full",
            h: "full",
            px: 14,
            py: RIGHT_CTL_TOP,
            gap: 12,
        },
        sections
    );
}

// ---- Layout 4: Right · Tape (chromeless `52 pt` full-height vertical strip) --------------------

function renderRightTapeBody(env, v, snap, availH, dark, themeId, seeded) {
    const cardH = Math.max(200, availH - 8);
    const w = snap.window;
    const l = w.latency;
    const p = snap.process;
    const budget = l.budgetMs || BUDGET_MS;
    const ceil = resolveCeil(w, budget);
    const ms = cachedMemoryState(env, p);
    const mem = ms.mem;
    const pm = ms.pm;
    const themeTag = dark ? "d" : "l";

    const showMiniSpark = mem.supported && !mem.waiting && cardH >= 360;
    const showExport = env.canExport() && cardH >= 280;
    const hasFrames = snapHasFrames(snap);
    const exportSaving = showExport && env.getExportState() === "saving";
    const exportKey = showExport ? `${exportSaving ? 1 : 0}:${hasFrames ? 1 : 0}` : "0";
    const trackW = Math.max(24, Math.min(36, RIGHT_TAPE_W - 14));

    const p995 = fmtBinShort(l.p995, budget);
    const actKind = w.activity ? w.activity.kind || "" : "";
    const act = fmtActivity(w.activity, true);
    const headKey = `${p995}|${actKind}|${act}|${l.verdict}|${themeId}|${themeTag}`;
    const headEl = memo(v, "rt-head-memo", headKey, () =>
        ui.col({ key: "rt-head", align: "center", gap: 1.5, shrink: false }, [
            ui.box(RT_LED_WRAP, [ledDot("rt-led", dark, l.verdict, actKind)]),
            ui.text(p995, RT_HERO_TEXT),
            ui.text("ms", AXIS_TEXT_9_LH10),
            ui.box(RT_ACT_WRAP, [ui.text(act, AXIS_TEXT_9_5_MUTED)]),
        ])
    );

    // Structural chart memo: live `tapeV` updates inside paint via passive `drawn_gen` (including
    // the triggering breach frame on armed freeze and `Clear` resets).
    const trayKey = `${seeded ? `s:${seeded}:${w.revision}` : "live"}:${ceil}:${themeId}:${themeTag}:${trackW}`;
    const trayEl = memo(v, "rt-tray-memo", trayKey, () =>
        chartTray(
            "rt-tray",
            { w: trackW + 4, grow: 1, minH: 48, radius: 5, pad: 2 },
            ui.perfChart({ key: "rt-tape-chart", kind: "tapeV", ceilMs: ceil, w: "full", h: "full" })
        )
    );

    const stage = tapeStageSummary(w);
    const stageKey = `${stage.shortLabel}|${stage.shortPct}|${stage.highlight ? 1 : 0}|${themeId}|${themeTag}`;
    const stageEl = memo(v, "rt-stg-memo", stageKey, () =>
        ui.col({ key: "rt-stg", align: "center", gap: 1, shrink: false }, [
            ui.row(GAP3_ROW, [
                stage.highlight ? ui.box(getPalette(dark).rtStageDot) : ui.row(EMPTY_ROW_PROPS),
                ui.text(stage.shortLabel, stage.highlight ? RT_STAGE_LABEL_HI : RT_STAGE_LABEL),
            ]),
            stage.shortPct ? ui.text(stage.shortPct, AXIS_TEXT_9_5) : ui.row(EMPTY_ROW_PROPS),
        ])
    );

    // Isolate `memorySparkMini` inside its own structural `v.Memo` (updates via passive `mem_gen`
    // inside paint) so 1 Hz `p.revision` / `memTip` updates never remount the chart node.
    const memShort = mem.supported ? (mem.latest ? fmtMb(pm.bytes, true) : "—") : "";
    const memTip = mem.supported ? cachedMemoryTooltip(ms) : undefined;
    const climbing = mem.supported && mem.slopeMbS !== null && mem.slopeMbS >= 0.25;
    let memEl = null;
    if (mem.supported) {
        const memItems = [
            memo(v, "rt-mem-txt-m", `${memShort}|${climbing ? 1 : 0}|${themeId}|${themeTag}`, () =>
                ui.text(memShort, climbing ? getPalette(dark).rtMemAmber : RT_MEM_TEXT)
            ),
        ];
        if (showMiniSpark) {
            const miniKey = `${seeded ? `s:${seeded}:${p ? p.revision : 0}` : "live"}|${pm.kind}|${trackW}|${themeId}|${themeTag}`;
            memItems.push(
                memo(v, "rt-mem-chart-m", miniKey, () =>
                    chartTray(
                        "rt-mem-tray",
                        { w: trackW + 4, h: 24, radius: 4, pad: 2, shrink: false },
                        ui.perfChart({ key: "rt-mem-chart", kind: "memorySparkMini", w: trackW, h: 20 })
                    )
                )
            );
        }
        const colProps = { key: "rt-mem", align: "center", gap: 4, shrink: false };
        if (memTip) {
            colProps.help = memTip;
            // Rune mirrors `El::help_side` automatically under `Flow::Rtl` (`flatten.rs`).
            colProps.helpSide = "left";
        }
        memEl = ui.col(colProps, memItems);
    }

    const footItems = [stageEl, hRule("rt-fr-1")];
    if (memEl) footItems.push(memEl);
    if (showExport) {
        footItems.push(
            memo(v, "rt-exp-memo", `${exportKey}:${themeId}:${themeTag}`, () =>
                exportButton("rt-export", env, hasFrames, true, 22, exportSaving)
            )
        );
    }

    return ui.col(
        {
            key: "perf-right-tape",
            w: "full",
            h: "full",
            px: 5,
            pt: RIGHT_CTL_TOP + RIGHT_CTL_SIZE + 6,
            pb: 8,
            gap: 6,
            align: "center",
        },
        [
            headEl,
            trayEl,
            ui.col({ key: "rt-foot", w: "full", align: "center", gap: 5, shrink: false }, footItems),
        ]
    );
}

function renderRightSlot(env, v, snap, availWinW, availH, dark, themeId, rtl, compact, seeded) {
    const fullW = rightFullCardWidth(availWinW);
    const forcedCompact = fullW < 220;
    const effectiveCompact = compact || forcedCompact;
    const cardW = effectiveCompact ? RIGHT_TAPE_W : fullW;
    const body = effectiveCompact
        ? renderRightTapeBody(env, v, snap, availH, dark, themeId, seeded)
        : renderRightFullBody(env, v, snap, cardW, availH, dark, themeId, seeded);

    // Rune's `pr` is logical and auto-mirrors under `Flow::Rtl` — do not swap to `pl`.
    return ui.row({ key: "perf-right-slot", h: "full", pr: 8, pb: 8, shrink: false }, [
        ui.box(
            {
                key: "perf-right-card",
                w: cardW,
                h: "full",
                radius: 10,
                fill: "bg-base",
                border: "border-base",
                borderWidth: 0.5,
                clip: true,
            },
            [
                body,
                memo(
                    v,
                    "perf-right-pin",
                    `${effectiveCompact ? 1 : 0}:${forcedCompact ? 1 : 0}:${rtl ? 1 : 0}:${dark ? 1 : 0}:${themeId}`,
                    () =>
                        pinnedCardControls(
                            "perf-right",
                            rtl ? "chevron-right" : "chevron-left",
                            env,
                            effectiveCompact,
                            forcedCompact,
                            { top: RIGHT_CTL_TOP, right: RIGHT_CTL_RIGHT },
                            RIGHT_CTL_SIZE,
                            RIGHT_CTL_ICON
                        )
                ),
            ]
        ),
    ]);
}

// ---- Entrypoint --------------------------------------------------------------------------------

function renderSlot(env, v, props, edge, compact) {
    const dark = typeof env.Theme.IsDark === "function" ? !!env.Theme.IsDark() : true;
    const themeId = typeof env.Theme.Current === "function" ? env.Theme.Current()?.id || "" : "";
    const snap = typeof env.Diagnostics.PerfSummary === "function" ? env.Diagnostics.PerfSummary() : null;
    if (!snap || !snap.window) {
        return null;
    }
    env.latestSnap = snap;

    const availW = props && typeof props.width === "number" && props.width > 0 ? props.width : 1280;
    const availH = props && typeof props.height === "number" && props.height > 0 ? props.height : 760;
    const seedInfo =
        env.Diagnostics && typeof env.Diagnostics.Get === "function"
            ? env.Diagnostics.Get("perf.seed")
            : null;
    const seeded =
        seedInfo && typeof seedInfo === "object"
            ? typeof seedInfo.rev === "number" && seedInfo.rev > 0
                ? seedInfo.rev
                : 1
            : 0;
    const dir =
        env.Diagnostics.Get("direction") ||
        (env.I18n && typeof env.I18n.Direction === "function" ? env.I18n.Direction() : "ltr");
    const rtl = dir === "rtl";

    if (edge === "bottom") {
        return renderBottomSlot(env, v, snap, availW, availH, dark, themeId, compact, seeded);
    }
    return renderRightSlot(env, v, snap, availW, availH, dark, themeId, rtl, compact, seeded);
}

module.exports = { renderSlot };
