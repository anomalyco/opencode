// Adaptive Anomaly (`oc-2`) live performance monitor layouts for `plugins/perf/`:
//   1. Bottom · Full  — Clean 3-column instrument deck (Frame time | Stages | Memory)
//   2. Bottom · Tape  — Chromeless 46 pt horizontal 0-8 ms seismograph card
//   3. Right  · Full  — Stacked vertical column (Frame time -> Stages -> Memory)
//   4. Right  · Tape  — Chromeless 52 pt full-height vertical 0-8 ms strip
//
// Strict `anomaly-design` discipline:
//   - Inter sentence-case typography with `tabular: true` (zero ALL-CAPS mono chrome).
//   - Pure achromatic `oc-2` semantic tokens (`bg-base`, `surface-1`, `border-weak`, `text-chrome`,
//     `text-muted`, `text-faint`) and `0.5 px` hairline dividers.
//   - Recessed `surface-1` chart trays (`radius: 6`, `pad: 3`, concentric inner `radius: 3`).
//   - Whisper-ghost inline controls (zero heavy pill boxes).
//   - Vermilion ONLY on: (1) 5 px LED when `verdict === "breach"`, (2) bar pixels strictly > 5.0 ms
//     (in `charts.js`), and (3) #1 verified breach culprit arc & 5 px swatch.

const ui = require("@opencode/ui");
const charts = require("./charts");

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

const STAGE_DEFS = Object.freeze([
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
});

const GROUP_LABEL = Object.freeze({
    text: "Text",
    layout: "Layout",
    paint: "Paint",
    view: "View",
    encodeSubmit: "Encode",
});

// ---- Minimal semantic helpers ------------------------------------------------------------------

function vermilionHex(dark) {
    return ui.hex(dark ? "#f17471ff" : "#b82d35ff");
}

function mutedAmberHex(dark) {
    return ui.hex(dark ? "#e0b868ff" : "#9a6b1aff");
}

function ledDot(key, dark, verdict, activityKind) {
    const fill =
        verdict === "breach"
            ? vermilionHex(dark)
            : activityKind === "phantomWake"
              ? mutedAmberHex(dark)
              : ui.hex(dark ? "#7a7a7aff" : "#808080ff");
    return ui.box({ key, w: 5, h: 5, radius: 2.5, fill, shrink: false });
}

function sepDot(key) {
    return ui.row({ key, w: 3, h: 12, center: true, shrink: false }, [
        ui.box({ w: 1.5, h: 1.5, radius: 0.75, fill: "icon-weak" }),
    ]);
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
    return typeof v === "number" && isFinite(v) ? v.toFixed(1) : "—";
}

function fmt2(v) {
    return typeof v === "number" && isFinite(v) ? v.toFixed(2) : "—";
}

// Short percentile formatter: NEVER rounds a sub-budget value `[budget - 0.05, budget)` (e.g.
// `[4.95, 5.00)`) up to `"5.0"`, preventing calm bins from looking like a breach.
function fmtBinShort(bin, budgetMs) {
    if (!bin || typeof bin.lowerMs !== "number" || !isFinite(bin.lowerMs)) return "—";
    if (bin.upperExclusiveMs == null) return `≥${Math.round(bin.lowerMs)}`;
    const budget = typeof budgetMs === "number" && budgetMs > 0 ? budgetMs : charts.BUDGET_MS;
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

function fmtAllocMean(frames) {
    if (!Array.isArray(frames) || frames.length === 0) return "—";
    let sum = 0;
    let count = 0;
    for (let i = 0; i < frames.length; i++) {
        const b = frames[i]?.uiAllocBytes;
        if (typeof b === "number" && isFinite(b)) {
            sum += b;
            count++;
        }
    }
    if (count === 0) return "—";
    const kb = sum / count / 1024;
    if (kb >= 1024) return `${(kb / 1024).toFixed(1)} MB/f`;
    return `${Math.round(kb)} KB/f`;
}

function latestInputMs(frames) {
    if (!Array.isArray(frames)) return null;
    for (let i = frames.length - 1; i >= 0; i--) {
        const v = frames[i]?.inputToFrameMs;
        if (typeof v === "number" && isFinite(v)) return v;
    }
    return null;
}

function fmtActivity(act, compact) {
    if (!act) return "—";
    switch (act.kind) {
        case "rest":
            return compact ? "Rest" : "Rest";
        case "idle":
            return compact ? "Idle" : "Idle";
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

// Strict culprit attribution: reads `dominantBreachStage` strictly, NEVER invents a composite
// label like `"Text · Runtime"` and NEVER falls back to highlighting a mean stage on breach when
// `dominantBreachStage` is absent.
function breachAttribution(win) {
    const isBreach = win.latency && win.latency.verdict === "breach";
    const stage = typeof win.dominantBreachStage === "string" ? win.dominantBreachStage : null;
    if (!isBreach || !stage) {
        return { isBreach, stage: null, groupKey: null, pretty: null };
    }
    const groupKey = STAGE_TO_GROUP[stage] || null;
    const pretty = STAGE_PRETTY[stage] || stage;
    return { isBreach: true, stage, groupKey, pretty };
}

function extractSlices(stagesObj) {
    const grp = stagesObj && stagesObj.groupMs ? stagesObj.groupMs : null;
    const slices = [];
    let total = 0;
    for (let i = 0; i < STAGE_DEFS.length; i++) {
        const def = STAGE_DEFS[i];
        const raw = grp && typeof grp[def.key] === "number" && isFinite(grp[def.key]) ? grp[def.key] : 0;
        const ms = Math.max(0, raw);
        total += ms;
        slices.push({ key: def.key, label: def.label, rampIndex: def.rampIndex, ms });
    }
    slices.sort((a, b) => b.ms - a.ms);
    return { slices, total };
}

// Honest stage dataset selection: when `mode === "spike"`, NEVER fall back to showing `meanStages`
// under a `"Spike"` label if the spike frame has no valid attribution.
function resolveStageData(win, mode) {
    if (mode === "spike") {
        const spikeFrame = win.heldPeak || win.worst || null;
        if (!spikeFrame || !spikeFrame.stages) {
            return {
                mode: "spike",
                available: false,
                slices: [],
                total: 0,
                centerMs: null,
                emptyReason: spikeFrame ? "Spike attribution unavailable" : "No spike captured",
            };
        }
        const { slices, total } = extractSlices(spikeFrame.stages);
        const centerMs =
            typeof spikeFrame.workMs === "number" && isFinite(spikeFrame.workMs)
                ? spikeFrame.workMs
                : total;
        return { mode: "spike", available: total > 0, slices, total, centerMs, emptyReason: "No stage timing" };
    }
    if (!win.meanStages) {
        return {
            mode: "avg",
            available: false,
            slices: [],
            total: 0,
            centerMs: null,
            emptyReason: "Waiting for stage samples",
        };
    }
    const { slices, total } = extractSlices(win.meanStages);
    const centerMs =
        total > 0
            ? total
            : typeof win.latency?.meanMs === "number" && isFinite(win.latency.meanMs)
              ? win.latency.meanMs
              : 0;
    return { mode: "avg", available: total > 0, slices, total, centerMs, emptyReason: "Waiting for stage samples" };
}

// Honest single-tag summary for `Tape` bars (never invents a culprit).
function tapeStageSummary(win) {
    const attr = breachAttribution(win);
    const avg = win.meanStages ? extractSlices(win.meanStages) : { slices: [], total: 0 };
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
        // Unmapped breach stage such as `"runtime"` or `"other"`: report strictly by name!
        return {
            label: attr.pretty,
            shortLabel: attr.pretty,
            shortPct: "",
            highlight: false,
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

// Honest secondary memory counter: ONE ordered branch so label and value can never disagree.
function secondaryMemoryCounter(sample) {
    if (!sample) return { label: "Commit", bytes: null };
    if (typeof sample.footprintBytes === "number" && isFinite(sample.footprintBytes)) {
        return { label: "Footprint", bytes: sample.footprintBytes };
    }
    if (typeof sample.privateCommitBytes === "number" && isFinite(sample.privateCommitBytes)) {
        return { label: "Commit", bytes: sample.privateCommitBytes };
    }
    if (typeof sample.anonymousResidentBytes === "number" && isFinite(sample.anonymousResidentBytes)) {
        return { label: "Anon RSS", bytes: sample.anonymousResidentBytes };
    }
    return { label: "Commit", bytes: null };
}

function summarizeMemory(proc) {
    if (!proc || proc.status === "unsupported") {
        return { supported: false, waiting: false, latest: null, slopeMbS: null, restDropMb: null, restAtMs: null };
    }
    const samples = Array.isArray(proc.samples) ? proc.samples : [];
    if (proc.status === "waiting" || samples.length === 0) {
        return { supported: true, waiting: true, latest: null, slopeMbS: null, restDropMb: null, restAtMs: null };
    }
    const latest = samples[samples.length - 1];
    const slopeMbS =
        typeof proc.rssBytesPerSecond === "number" && isFinite(proc.rssBytesPerSecond)
            ? proc.rssBytesPerSecond / (1024 * 1024)
            : null;
    const rawDropMb =
        typeof proc.lastRestRssDropBytes === "number" && isFinite(proc.lastRestRssDropBytes)
            ? proc.lastRestRssDropBytes / (1024 * 1024)
            : null;
    // Skip zero-rounded rest deltas (never display `"rest -0M"`).
    const restDropMb = rawDropMb !== null && Math.round(rawDropMb) !== 0 ? Math.round(rawDropMb) : null;
    const restAtMs =
        typeof proc.lastRestReclaimAtMs === "number" && isFinite(proc.lastRestReclaimAtMs)
            ? proc.lastRestReclaimAtMs
            : null;
    return { supported: true, waiting: false, latest, slopeMbS, restDropMb, restAtMs };
}

function buildCopyReport(snap) {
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
        `mean: ${fmt2(l.meanMs)} ms | max: ${fmt2(l.maxMs)} ms | alloc: ${fmtAllocMean(w.frames)}`,
        `caches: memo ${memoC} | paint ${paintC} | app ${appC}`,
        `dominantBreachStage: ${w.dominantBreachStage || "none"} (eligible ${w.eligibleStageFrames})`,
    ];
    if (!mem.supported) {
        lines.push("process: unsupported (web)");
    } else if (mem.waiting) {
        lines.push("process: waiting");
    } else {
        const s = mem.latest;
        const primaryLabel = s.residentBytes != null ? "rss" : "footprint";
        const primaryVal = fmtMb(s.residentBytes ?? s.footprintBytes, false);
        const peak = fmtMb(s.residentPeakBytes ?? s.footprintPeakBytes, false);
        const heap = fmtMb(s.heapLiveBytes, false);
        const sec = secondaryMemoryCounter(s);
        const secPart =
            s.residentBytes != null || sec.label !== "Footprint"
                ? `${sec.label.toLowerCase()} ${fmtMb(sec.bytes, false)}`
                : null;
        const slope =
            mem.slopeMbS !== null
                ? `${mem.slopeMbS >= 0 ? "+" : ""}${mem.slopeMbS.toFixed(2)} MB/s`
                : "n/a";
        const parts = [`${primaryLabel} ${primaryVal}`, `heap ${heap}`];
        if (secPart) parts.push(secPart);
        parts.push(`peak ${peak}`, `slope ${slope}`);
        if (mem.restDropMb !== null) {
            parts.push(`rest ${mem.restDropMb > 0 ? "-" : "+"}${Math.abs(mem.restDropMb)} MB`);
        }
        lines.push(`process: ${parts.join(" | ")}`);
    }
    return lines.join("\n");
}

// ---- Whisper-ghost controls (`anomaly-design` §4.4) --------------------------------------------

function ghostLink(key, label, active, onPress, help, activeColor) {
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
        [
            ui.text(label, {
                size: 11,
                weight: active ? "medium" : "regular",
                lineHeight: 14,
                tracking: -0.02,
                color: active ? activeColor || "text-chrome" : "text-muted",
                opacity: active ? 0.98 : 0.82,
                noWrap: true,
                dir: "ltr",
            }),
        ]
    );
}

function controlStrip(env, snap, dark, showCompact, tight, compactMini) {
    const cap = snap.window.capture;
    const armed = cap === "armed";
    const frozen = cap === "frozen";
    const items = [];

    // Compact button is rendered separately via `compactButton` in the panel's top-right corner
    // (or inline here for `Right · Full` when `canCompact` is passed as an icon name).

    items.push(
        ghostLink(
            "ctl-trig",
            armed ? "Armed" : "Trig",
            armed,
            () => env.Diagnostics.PerfControl("capture", armed ? "live" : "armed"),
            armed ? "Disarm breach freeze trigger" : "Arm freeze on next frame >= 5.0 ms",
            armed ? mutedAmberHex(dark) : undefined
        )
    );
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
                const txt = buildCopyReport(snap);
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

    if (showCompact) {
        items.push(ui.row({ w: tight ? 1 : 4, h: 1 }));
        items.push(compactButton("ctl-compact", env, !!compactMini));
    }

    return ui.row({ key: "perf-controls", gap: tight ? 1 : 2, align: "center", shrink: false }, items);
}

// Distinct `Tape` chip (no `chevron-down` icon that would visually double up under the native
// bottom-dock `⌄` hide button).
function compactButton(key, env, mini) {
    return ui.row(
        {
            key,
            role: "button",
            label: "Tape view",
            help: "Shrink to compact chromeless seismograph tape",
            h: 18,
            px: mini ? 5 : 7,
            radius: 4,
            fill: "surface-2",
            border: "border-base",
            borderWidth: 0.5,
            align: "center",
            center: true,
            hover: "surface-hover",
            press: "surface-press",
            hoverTransition: "instant",
            shrink: false,
            onPress: () => env.setCompact(true),
        },
        [
            ui.text(mini ? "Tape" : "Tape mode", {
                size: 10.5,
                weight: "medium",
                lineHeight: 12,
                tracking: -0.02,
                color: "text-chrome",
                noWrap: true,
                dir: "ltr",
            }),
        ]
    );
}

function expandButton(key, iconName, env) {
    return ui.row(
        {
            key,
            role: "button",
            label: "Expand Performance",
            help: "Expand Performance monitor",
            w: 24,
            h: 24,
            radius: 4,
            center: true,
            hover: "surface-hover",
            press: "surface-press",
            hoverTransition: "instant",
            shrink: false,
            onPress: () => env.setCompact(false),
        },
        [ui.icon(iconName, { size: 14, color: "icon-weak" })]
    );
}

// ---- Recessed `surface-1` chart tray (`anomaly-design` §4.2) -----------------------------------

function chartTray(key, opts, child) {
    const pad = opts.pad != null ? opts.pad : 3;
    const outerR = opts.radius != null ? opts.radius : 6;
    const innerR = Math.max(1, outerR - pad);
    const props = {
        key,
        fill: "surface-1",
        border: "border-weak",
        borderWidth: 0.5,
        radius: outerR,
        px: pad,
        py: pad,
        clip: true,
    };
    if (opts.w != null) props.w = opts.w;
    if (opts.h != null) props.h = opts.h;
    if (opts.grow != null) props.grow = opts.grow;
    if (opts.shrink != null) props.shrink = opts.shrink;
    if (opts.minH != null) props.minH = opts.minH;
    if (opts.minW != null) props.minW = opts.minW;
    return ui.col(props, [
        ui.col({ w: "full", h: "full", grow: 1, minH: 0, minW: 0, radius: innerR, clip: true }, [child]),
    ]);
}

// ---- Reusable sections -------------------------------------------------------------------------

function renderFrameSection(env, snap, dark, plotW, plotH, allocH, canCompact, showControls, keyPrefix) {
    const w = snap.window;
    const l = w.latency;
    const budget = l.budgetMs || charts.BUDGET_MS;
    const p50 = fmtBinShort(l.p50, budget);
    const p95 = fmtBinShort(l.p95, budget);
    const p99 = fmtBinShort(l.p99, budget);
    const p995 = fmtBinShort(l.p995, budget);
    const inputMs = latestInputMs(w.frames);
    const allocStr = fmtAllocMean(w.frames);

    const bw = charts.bucketDim(plotW, 8, 88);
    const bh = Math.max(40, Math.round(plotH));
    const ah = Math.max(12, Math.round(allocH));
    const themeTag = dark ? "d" : "l";

    const histId = env.cache.get(
        `${keyPrefix}-hist`,
        `${w.revision}:${bw}:${bh}:${themeTag}:${budget}`,
        () => charts.buildFrameHistogramSvg(w.frames, budget, bw, bh, dark)
    );
    const allocId = env.cache.get(
        `${keyPrefix}-alloc`,
        `${w.revision}:${bw}:${ah}:${themeTag}`,
        () => charts.buildAllocLaneSvg(w.frames, bw, ah, dark)
    );

    const inlineCompact = !!canCompact;
    const extraW = inlineCompact ? 76 : 0;
    const tightCtl = plotW < 280 + extraW;
    const compactMini = plotW < 420;
    const showActivityInline = !showControls || plotW >= 250 + (inlineCompact ? 46 : 0);
    const showStatusInline = !showControls || plotW >= 360 + extraW;
    const statusText =
        w.capture === "frozen"
            ? "Frozen"
            : w.capture === "armed"
              ? "Armed"
              : l.verdict === "warming"
                ? `${l.count}/${l.minimumSamples}`
                : l.breaches > 0
                  ? `${l.breaches} over`
                  : "Within budget";
    const headerLeft = [
        ledDot(`${keyPrefix}-led`, dark, l.verdict, w.activity?.kind),
        ui.text(tightCtl && inlineCompact && plotW < 290 ? "Frame" : "Frame time", SECTION_TITLE),
    ];
    if (showActivityInline) {
        headerLeft.push(sepDot(`${keyPrefix}-s0`), ui.text(fmtActivity(w.activity, false), META));
    }
    if (showStatusInline) {
        headerLeft.push(
            sepDot(`${keyPrefix}-s1`),
            ui.text(statusText, {
                ...MICRO,
                color: l.breaches > 0 || w.capture !== "live" ? "text-muted" : "text-faint",
            })
        );
    }
    const headerRow = ui.row(
        { key: `${keyPrefix}-hdr`, w: "full", h: 18, align: "center", justify: "between", gap: 6, shrink: false },
        [
            ui.row({ gap: 5, align: "center", shrink: true, minW: 0 }, headerLeft),
            showControls
                ? controlStrip(env, snap, dark, inlineCompact, tightCtl, compactMini)
                : ui.row({ w: 0, h: 0 }),
        ]
    );

    const kpiItems = [
        ui.text(`${p995} ms`, KPI_HERO),
        ui.text("p99.5", MICRO),
        sepDot(`${keyPrefix}-ks1`),
        ui.text("p50", MICRO),
        ui.text(p50, META_MED),
        sepDot(`${keyPrefix}-ks2`),
        ui.text("p95", MICRO),
        ui.text(p95, META_MED),
    ];
    if (plotW >= 290) {
        kpiItems.push(sepDot(`${keyPrefix}-ks3`), ui.text("p99", MICRO), ui.text(p99, META_MED));
    }
    if (plotW >= 390 && inputMs !== null) {
        kpiItems.push(sepDot(`${keyPrefix}-ks4`), ui.text("Input", MICRO), ui.text(`${fmt1(inputMs)} ms`, META));
    }

    // Place `5` at exact `(8 - 5) / 8 = 37.5%` from top so it aligns directly with the 5.0 ms budget hairline.
    const axisCol = ui.col(
        { key: `${keyPrefix}-axis`, w: 14, h: "full", shrink: false, py: 3 },
        [
            rightCell(14, ui.text("8", AXIS_TEXT)),
            ui.box({ grow: 3, minH: 0 }),
            rightCell(14, ui.text("5", { ...AXIS_TEXT, color: "text-muted" })),
            ui.box({ grow: 5, minH: 0 }),
            rightCell(14, ui.text("0", AXIS_TEXT)),
        ]
    );

    const histImg =
        histId != null
            ? ui.image({ key: `${keyPrefix}-hist-img`, image: histId, w: "full", h: "full", fit: "fill" })
            : ui.box({ w: "full", h: "full", fill: "surface-1" });

    const allocImg =
        allocId != null
            ? ui.image({ key: `${keyPrefix}-alloc-img`, image: allocId, w: "full", h: "full", fit: "fill" })
            : ui.box({ w: "full", h: "full", fill: "surface-1" });

    return ui.col({ key: `${keyPrefix}-col`, w: "full", h: "full", grow: 1, minH: 0, gap: 6 }, [
        headerRow,
        ui.row({ key: `${keyPrefix}-kpi`, w: "full", gap: 5, align: "center", shrink: false }, kpiItems),
        ui.row({ key: `${keyPrefix}-plot-row`, w: "full", grow: 1, minH: bh + 6, gap: 6, align: "stretch" }, [
            axisCol,
            chartTray(
                `${keyPrefix}-tray`,
                { grow: 1, minW: 60, h: "full", radius: 6, pad: 3 },
                histImg
            ),
        ]),
        ui.row({ key: `${keyPrefix}-alloc-row`, w: "full", h: ah + 4, gap: 6, align: "center", shrink: false }, [
            ui.box({ w: 14, shrink: false }),
            chartTray(`${keyPrefix}-alloc-tray`, { grow: 1, minW: 60, h: ah + 4, radius: 4, pad: 2 }, allocImg),
        ]),
        ui.row({ key: `${keyPrefix}-alloc-meta`, w: "full", h: 13, pl: 20, align: "center", justify: "between", shrink: false }, [
            ui.text("UI allocations", MICRO),
            ui.text(`avg ${allocStr}`, { ...MICRO, color: "text-muted" }),
        ]),
    ]);
}

function renderStageSection(env, snap, dark, ringSize, showInlineCaches, keyPrefix) {
    const w = snap.window;
    const mode = env.stageMode.Get() === "spike" ? "spike" : "avg";
    const data = resolveStageData(w, mode);
    const attr = breachAttribution(w);
    const activeCulpritKey =
        mode === "spike" && attr.isBreach && data.available && data.slices.length > 0 && data.slices[0].ms > 0
            ? data.slices[0].key
            : attr.groupKey;
    const ramp = dark ? charts.STAGE_RAMPS.dark : charts.STAGE_RAMPS.light;
    const themeTag = dark ? "d" : "l";

    const rs = Math.max(54, Math.round(ringSize));
    const sw = rs >= 78 ? 7.5 : 6.5;
    const ringId = env.cache.get(
        `${keyPrefix}-ring`,
        `${w.revision}:${mode}:${rs}:${themeTag}:${activeCulpritKey || "none"}:${data.available ? 1 : 0}`,
        () => charts.buildStageRingSvg(data.slices, rs, sw, dark, activeCulpritKey)
    );

    const headerRow = ui.row(
        { key: `${keyPrefix}-hdr`, w: "full", h: 18, align: "center", justify: "between", gap: 6, shrink: false },
        [
            ui.row({ gap: 6, align: "center", shrink: true, minW: 0 }, [
                ui.text("Stages", SECTION_TITLE),
                attr.isBreach && attr.pretty
                    ? ui.row({ gap: 4, align: "center", shrink: true, minW: 0 }, [
                          sepDot(`${keyPrefix}-cs`),
                          ui.text(attr.pretty, {
                              ...MICRO,
                              color: "text-muted",
                              weight: "medium",
                          }),
                      ])
                    : ui.row({ w: 0, h: 0 }),
            ]),
            ui.row({ gap: 2, align: "center", shrink: false }, [
                ghostLink(
                    `${keyPrefix}-avg`,
                    "Avg",
                    mode === "avg",
                    () => env.stageMode.Set("avg"),
                    "Rolling mean stage durations"
                ),
                sepDot(`${keyPrefix}-ms`),
                ghostLink(
                    `${keyPrefix}-spike`,
                    "Spike",
                    mode === "spike",
                    () => env.stageMode.Set("spike"),
                    "Peak frame stage breakdown"
                ),
            ]),
        ]
    );

    const ringEl = ui.box({ key: `${keyPrefix}-ring-box`, w: rs, h: rs, shrink: false }, [
        ringId != null
            ? ui.image({ key: `${keyPrefix}-ring-img`, image: ringId, w: rs, h: rs, fit: "fill" })
            : ui.box({ w: rs, h: rs }),
        ui.col({ pin: { top: 0, left: 0, right: 0, bottom: 0 }, center: true, gap: 0 }, [
            ui.text(data.centerMs != null ? fmt1(data.centerMs) : "—", {
                size: rs >= 78 ? 14 : 12.5,
                weight: "medium",
                lineHeight: rs >= 78 ? 16 : 14,
                tracking: -0.04,
                tabular: true,
                color: "text-chrome",
                noWrap: true,
                dir: "ltr",
            }),
            ui.text("ms", { ...AXIS_TEXT, size: 9 }),
        ]),
    ]);

    const rowsEl = data.available
        ? ui.col(
              { key: `${keyPrefix}-rows`, grow: 1, minW: 0, gap: 3, justify: "center" },
              data.slices.map((sl, idx) => {
                  const isCulprit = !!(activeCulpritKey && sl.key === activeCulpritKey);
                  const swatch = isCulprit
                      ? vermilionHex(dark)
                      : ui.hex((ramp[sl.rampIndex] || "#8f8f8f") + "ff");
                  const pct = data.total > 0 ? Math.round((sl.ms / data.total) * 100) : 0;
                  // Positional key prevents live 4 Hz rank swaps from mid-spring overlapping text.
                  return ui.row(
                      { key: `${keyPrefix}-r-${idx}`, w: "full", h: 16, align: "center", gap: 6 },
                      [
                          ui.box({ w: 5, h: 5, radius: 1.5, fill: swatch, shrink: false }),
                          ui.row({ grow: 1, minW: 0, align: "center" }, [
                              ui.text(sl.label, {
                                  ...ROW_LABEL,
                                  color: isCulprit ? "text-chrome" : "text-muted",
                                  weight: isCulprit ? "medium" : "regular",
                              }),
                          ]),
                          rightCell(48, ui.text(`${fmt2(sl.ms)} ms`, ROW_VALUE)),
                          rightCell(28, ui.text(`${pct}%`, MICRO)),
                      ]
                  );
              })
          )
        : ui.col({ key: `${keyPrefix}-empty`, grow: 1, minW: 0, center: true, py: 8 }, [
              ui.text(data.emptyReason, MICRO),
          ]);

    const children = [
        headerRow,
        ui.row({ key: `${keyPrefix}-body`, w: "full", grow: 1, minH: 0, gap: 12, align: "center" }, [
            ringEl,
            rowsEl,
        ]),
    ];

    if (showInlineCaches) {
        const memo = fmtCachePct(w.caches?.memo, false);
        const paint = fmtCachePct(w.caches?.paint, false);
        const app = fmtCachePct(w.caches?.app, false);
        const cItem = (label, res, k) =>
            ui.row({ key: k, gap: 4, align: "center", shrink: false }, [
                ui.text(label, MICRO),
                ui.text(res.text, {
                    ...META_MED,
                    color: res.cold ? mutedAmberHex(dark) : "text-chrome",
                }),
            ]);
        children.push(hRule(`${keyPrefix}-cr`));
        children.push(
            ui.row(
                { key: `${keyPrefix}-caches`, w: "full", h: 18, align: "center", justify: "between", gap: 6, shrink: false },
                [
                    ui.text("Cache", { ...MICRO, color: "text-muted" }),
                    ui.row({ gap: 6, align: "center", shrink: false }, [
                        cItem("Memo", memo, `${keyPrefix}-cm`),
                        sepDot(`${keyPrefix}-cs1`),
                        cItem("Paint", paint, `${keyPrefix}-cp`),
                        sepDot(`${keyPrefix}-cs2`),
                        cItem("App", app, `${keyPrefix}-ca`),
                    ]),
                ]
            )
        );
    }

    return ui.col({ key: `${keyPrefix}-col`, w: "full", h: "full", grow: 1, minH: 0, gap: 6 }, children);
}

function renderMemorySection(env, snap, dark, sparkW, sparkH, keyPrefix, showCompactBtn) {
    const p = snap.process;
    const mem = summarizeMemory(p);
    const themeTag = dark ? "d" : "l";

    const climbing = mem.slopeMbS !== null && mem.slopeMbS >= 0.25;
    const slopeText =
        mem.slopeMbS === null
            ? "—"
            : `${mem.slopeMbS >= 0 ? "+" : ""}${mem.slopeMbS.toFixed(1)} MB/s`;

    const headerRow = ui.row(
        { key: `${keyPrefix}-hdr`, w: "full", h: 18, align: "center", justify: "between", gap: 6, shrink: false },
        [
            ui.text("Memory", SECTION_TITLE),
            ui.row({ gap: 5, align: "center", shrink: false }, [
                mem.restDropMb !== null && (!showCompactBtn || sparkW >= 300)
                    ? ui.row({ gap: 5, align: "center", shrink: false }, [
                          ui.text(
                              `Rest ${mem.restDropMb > 0 ? "-" : "+"}${Math.abs(mem.restDropMb)} MB`,
                              { ...MICRO, color: "text-muted" }
                          ),
                          sepDot(`${keyPrefix}-rs`),
                      ])
                    : ui.row({ w: 0, h: 0 }),
                ui.text(slopeText, {
                    ...META,
                    color: climbing ? mutedAmberHex(dark) : "text-faint",
                    weight: climbing ? "medium" : "regular",
                }),
                showCompactBtn
                    ? ui.row({ pl: 4, shrink: false }, [
                          compactButton(`${keyPrefix}-compact`, env, sparkW < 250),
                      ])
                    : ui.row({ w: 0, h: 0 }),
            ]),
        ]
    );

    if (!mem.supported) {
        return ui.col({ key: `${keyPrefix}-col`, w: "full", h: "full", grow: 1, minH: 0, gap: 6 }, [
            headerRow,
            chartTray(
                `${keyPrefix}-unavail`,
                { w: "full", grow: 1, minH: 48, radius: 6, pad: 8 },
                ui.col({ w: "full", h: "full", center: true }, [
                    ui.text("Process memory unavailable on web", MICRO),
                ])
            ),
        ]);
    }

    if (mem.waiting) {
        return ui.col({ key: `${keyPrefix}-col`, w: "full", h: "full", grow: 1, minH: 0, gap: 6 }, [
            headerRow,
            chartTray(
                `${keyPrefix}-wait`,
                { w: "full", grow: 1, minH: 48, radius: 6, pad: 8 },
                ui.col({ w: "full", h: "full", center: true }, [
                    ui.text("Waiting for memory sample", MICRO),
                ])
            ),
        ]);
    }

    const s = mem.latest;
    const rssBytes = s.residentBytes ?? s.footprintBytes;
    const peakBytes = s.residentPeakBytes ?? s.footprintPeakBytes;
    const sec = secondaryMemoryCounter(s);

    const bw = charts.bucketDim(sparkW, 8, 72);
    const bh = Math.max(36, Math.round(sparkH));
    const restKey = mem.restAtMs != null ? Math.round(mem.restAtMs) : "none";
    const sparkId = env.cache.get(
        `${keyPrefix}-spark`,
        `${p.revision}:${bw}:${bh}:${themeTag}:${restKey}`,
        () => charts.buildMemorySparkSvg(p.samples, mem.restAtMs, bw, bh, dark, false)
    );

    const sparkImg =
        sparkId != null
            ? ui.image({ key: `${keyPrefix}-spark-img`, image: sparkId, w: "full", h: "full", fit: "fill" })
            : ui.box({ w: "full", h: "full", fill: "surface-1" });

    const metricRow = (k, label, value) =>
        ui.row({ key: k, w: "full", h: 15, align: "center", justify: "between", gap: 6 }, [
            ui.text(label, ROW_LABEL),
            rightCell(62, ui.text(value, ROW_VALUE)),
        ]);

    return ui.col({ key: `${keyPrefix}-col`, w: "full", h: "full", grow: 1, minH: 0, gap: 6 }, [
        headerRow,
        ui.row({ key: `${keyPrefix}-hero`, w: "full", gap: 6, align: "center", shrink: false }, [
            ui.text(fmtMb(rssBytes, false), KPI_HERO),
            ui.text(s.residentBytes != null ? "RSS" : "Footprint", MICRO),
            peakBytes != null
                ? ui.row({ gap: 5, align: "center", shrink: false }, [
                      sepDot(`${keyPrefix}-pk`),
                      ui.text("Peak", MICRO),
                      ui.text(fmtMb(peakBytes, false), META),
                  ])
                : ui.row({ w: 0, h: 0 }),
        ]),
        chartTray(
            `${keyPrefix}-tray`,
            { w: "full", grow: 1, minH: 48, radius: 6, pad: 3 },
            sparkImg
        ),
        ui.col({ key: `${keyPrefix}-rows`, w: "full", gap: 2, shrink: false }, [
            metricRow(`${keyPrefix}-sec`, sec.label, fmtMb(sec.bytes, false)),
            metricRow(`${keyPrefix}-heap`, "Heap live", fmtMb(s.heapLiveBytes, false)),
        ]),
    ]);
}

// ---- Layout 1: Bottom · Full (3-column deck) ---------------------------------------------------

function renderBottomFull(env, snap, width, height, dark, canCompact) {
    const innerH = Math.max(120, height - 20);
    const plotH = Math.max(48, innerH - 92);
    const allocH = 14;
    const sparkH = Math.max(56, innerH - 94);

    // Exact horizontal chrome: px(14)*2 = 28; each divider adds 2*gap(14) + rule(0.5) = 28.5.
    const showMem = width >= 680;
    const showStages = width >= 540;
    const keepSlots = ["bf-hist", "bf-alloc"];
    if (showStages) keepSlots.push("bf-ring");
    if (showMem) keepSlots.push("bf-spark");
    env.cache.prune(keepSlots);

    const cols = [];
    if (showMem && showStages) {
        const avail = Math.max(240, width - 85);
        // Single continuous monotonic clamp (no jump at 1180 pt); extra ultrawide room goes to Frame time.
        const stageW = Math.min(340, Math.max(200, Math.floor(avail * 0.27)));
        const memW = Math.min(340, Math.max(170, Math.floor(avail * 0.23)));
        const frameW = Math.max(180, avail - stageW - memW);
        const ringSize = Math.min(86, Math.max(60, Math.floor(Math.min(innerH - 56, stageW * 0.32))));
        cols.push(
            ui.col({ key: "bf-c1", grow: 1, minW: 0, h: "full" }, [
                renderFrameSection(env, snap, dark, frameW - 30, plotH, allocH, false, true, "bf"),
            ]),
            vRule("bf-div-1"),
            ui.col({ key: "bf-c2", w: stageW, shrink: false, h: "full" }, [
                renderStageSection(env, snap, dark, ringSize, stageW >= 240, "bf"),
            ]),
            vRule("bf-div-2"),
            ui.col({ key: "bf-c3", w: memW, shrink: false, h: "full" }, [
                renderMemorySection(env, snap, dark, memW - 10, sparkH, "bf", canCompact),
            ])
        );
    } else if (showStages) {
        const avail = Math.max(200, width - 57);
        const stageW = Math.min(260, Math.max(190, Math.floor(avail * 0.40)));
        const frameW = Math.max(160, avail - stageW);
        const ringSize = Math.min(72, Math.max(54, Math.floor(Math.min(innerH - 56, stageW * 0.30))));
        cols.push(
            ui.col({ key: "bf-c1", grow: 1, minW: 0, h: "full" }, [
                renderFrameSection(env, snap, dark, frameW - 30, plotH, allocH, canCompact, true, "bf"),
            ]),
            vRule("bf-div-1"),
            ui.col({ key: "bf-c2", w: stageW, shrink: false, h: "full" }, [
                renderStageSection(env, snap, dark, ringSize, false, "bf"),
            ])
        );
    } else {
        const frameW = Math.max(160, width - 28);
        cols.push(
            ui.col({ key: "bf-c1", grow: 1, minW: 0, h: "full" }, [
                renderFrameSection(env, snap, dark, frameW - 30, plotH, allocH, canCompact, true, "bf"),
            ])
        );
    }

    return ui.row(
        {
            key: "perf-bottom-full",
            w: "full",
            h: "full",
            fill: "bg-base",
            px: 14,
            py: 10,
            gap: 14,
            align: "stretch",
        },
        cols
    );
}

// ---- Layout 2: Bottom · Tape (chromeless 46 pt single-row seismograph card) --------------------

function renderBottomTape(env, snap, width, height, dark) {
    env.cache.prune(["bt-tape"]);

    const w = snap.window;
    const l = w.latency;
    const budget = l.budgetMs || charts.BUDGET_MS;
    const p995 = fmtBinShort(l.p995, budget);
    const act = fmtActivity(w.activity, false);
    const stage = tapeStageSummary(w);
    const mem = summarizeMemory(snap.process);
    const rssStr = mem.latest ? fmtMb(mem.latest.residentBytes ?? mem.latest.footprintBytes, false) : "—";
    const climbing = mem.slopeMbS !== null && mem.slopeMbS >= 0.25;

    const showStage = width >= 500;
    const showMem = width >= 420;
    const showSlope = climbing && width >= 640;

    const reserved =
        160 +
        (showStage ? 86 : 0) +
        (showMem ? 70 : 0) +
        (showSlope ? 68 : 0) +
        44;
    const tapeW = charts.bucketDim(Math.max(96, width - reserved), 8, 96);
    const tapeH = Math.max(20, Math.min(28, Math.round(height - 16)));
    const themeTag = dark ? "d" : "l";

    const tapeId = env.cache.get(
        "bt-tape",
        `${w.revision}:${tapeW}:${tapeH}:${themeTag}:${budget}`,
        () => charts.buildHorizontalTapeSvg(w.frames, budget, tapeW, tapeH, dark)
    );

    const rightItems = [];
    if (showStage) {
        rightItems.push(
            ui.row({ key: "bt-stg", gap: 4, align: "center", shrink: false }, [
                stage.highlight
                    ? ui.box({ w: 4.5, h: 4.5, radius: 1.5, fill: vermilionHex(dark), shrink: false })
                    : ui.row({ w: 0, h: 0 }),
                ui.text(stage.label, {
                    ...META,
                    color: stage.highlight ? "text-chrome" : "text-muted",
                    weight: stage.highlight ? "medium" : "regular",
                }),
            ])
        );
    }
    if (showMem && mem.supported) {
        if (rightItems.length > 0) rightItems.push(sepDot("bt-s2"));
        rightItems.push(
            ui.row({ key: "bt-mem", gap: 4, align: "center", shrink: false }, [
                ui.text(rssStr, META_MED),
                showSlope
                    ? ui.text(`+${mem.slopeMbS.toFixed(1)} MB/s`, {
                          ...MICRO,
                          color: mutedAmberHex(dark),
                          weight: "medium",
                      })
                    : ui.row({ w: 0, h: 0 }),
            ])
        );
    }
    rightItems.push(expandButton("bt-expand", "chevron-up", env));

    return ui.row(
        {
            key: "perf-bottom-tape",
            w: "full",
            h: "full",
            fill: "bg-base",
            px: 12,
            gap: 10,
            align: "center",
        },
        [
            ui.row({ key: "bt-left", gap: 6, align: "center", shrink: false }, [
                ledDot("bt-led", dark, l.verdict, w.activity?.kind),
                ui.text(`${p995} ms`, { ...KPI_VALUE, size: 13 }),
                ui.text("p99.5", MICRO),
                sepDot("bt-s0"),
                ui.text(act, META),
            ]),
            chartTray(
                "bt-tray",
                { grow: 1, minW: 64, h: tapeH + 4, radius: 5, pad: 2 },
                tapeId != null
                    ? ui.image({ key: "bt-tape-img", image: tapeId, w: "full", h: tapeH, fit: "fill" })
                    : ui.box({ w: "full", h: tapeH, fill: "surface-1" })
            ),
            ui.row({ key: "bt-right", gap: 7, align: "center", shrink: false }, rightItems),
        ]
    );
}

// ---- Layout 3: Right · Full (stacked vertical column) ------------------------------------------

function renderRightFull(env, snap, width, height, dark, canCompact) {
    env.cache.prune(["rf-hist", "rf-alloc", "rf-ring", "rf-spark"]);

    const innerW = Math.max(200, width - 28);
    const innerH = Math.max(360, height - 24);
    const frameH = Math.max(180, Math.min(280, Math.floor(innerH * 0.39)));
    const plotH = Math.max(88, frameH - 92);
    const allocH = 16;
    const ringSize = innerW >= 340 ? 92 : 76;
    const stagesH = ringSize + 62;
    const memAvailH = Math.max(130, innerH - frameH - stagesH - 36);
    const sparkH = Math.max(68, memAvailH - 88);

    return ui.col(
        {
            key: "perf-right-full",
            w: "full",
            h: "full",
            fill: "bg-base",
            px: 14,
            py: 12,
            gap: 14,
        },
        [
            ui.col({ key: "rf-s1", w: "full", h: frameH, shrink: false }, [
                renderFrameSection(env, snap, dark, innerW - 26, plotH, allocH, canCompact, true, "rf"),
            ]),
            hRule("rf-div-1"),
            ui.col({ key: "rf-s2", w: "full", h: stagesH, shrink: false }, [
                renderStageSection(env, snap, dark, ringSize, true, "rf"),
            ]),
            hRule("rf-div-2"),
            ui.col({ key: "rf-s3", w: "full", grow: 1, minH: 130 }, [
                renderMemorySection(env, snap, dark, innerW - 8, sparkH, "rf"),
            ]),
        ]
    );
}

// ---- Layout 4: Right · Tape (chromeless 52 pt full-height vertical strip) ----------------------

function renderRightTape(env, snap, width, height, dark) {
    const w = snap.window;
    const l = w.latency;
    const budget = l.budgetMs || charts.BUDGET_MS;
    const p995 = fmtBinShort(l.p995, budget);
    const act = fmtActivity(w.activity, true);
    const stage = tapeStageSummary(w);
    const mem = summarizeMemory(snap.process);
    const rssShort = mem.latest ? fmtMb(mem.latest.residentBytes ?? mem.latest.footprintBytes, true) : "—";
    const themeTag = dark ? "d" : "l";

    const showMiniSpark = mem.supported && !mem.waiting && height >= 360;
    env.cache.prune(showMiniSpark ? ["rt-tape", "rt-mem"] : ["rt-tape"]);

    const trackW = Math.max(24, Math.min(38, Math.round(width - 14)));
    const reservedH = showMiniSpark ? 178 : 146;
    const trackH = charts.bucketDim(Math.max(80, height - reservedH), 8, 80);

    const tapeId = env.cache.get(
        "rt-tape",
        `${w.revision}:${trackW}:${trackH}:${themeTag}:${budget}`,
        () => charts.buildVerticalTapeSvg(w.frames, budget, trackW, trackH, dark)
    );

    const miniSparkId = showMiniSpark
        ? env.cache.get(
              "rt-mem",
              `${snap.process.revision}:${trackW}:20:${themeTag}`,
              () => charts.buildMemorySparkSvg(snap.process.samples, null, trackW, 20, dark, true)
          )
        : null;

    const footItems = [
        ui.col({ key: "rt-stg", align: "center", gap: 1, shrink: false }, [
            ui.row({ gap: 3, align: "center", shrink: false }, [
                stage.highlight
                    ? ui.box({ w: 4, h: 4, radius: 1, fill: vermilionHex(dark), shrink: false })
                    : ui.row({ w: 0, h: 0 }),
                ui.text(stage.shortLabel, {
                    size: 9.5,
                    weight: stage.highlight ? "medium" : "regular",
                    lineHeight: 11,
                    color: stage.highlight ? "text-chrome" : "text-muted",
                    noWrap: true,
                    dir: "ltr",
                }),
            ]),
            stage.shortPct
                ? ui.text(stage.shortPct, { ...AXIS_TEXT, size: 9.5 })
                : ui.row({ w: 0, h: 0 }),
        ]),
        hRule("rt-fr-1"),
    ];

    if (mem.supported) {
        const climbing = mem.slopeMbS !== null && mem.slopeMbS >= 0.25;
        footItems.push(
            ui.text(rssShort, {
                size: 10,
                weight: "medium",
                lineHeight: 12,
                tabular: true,
                color: climbing ? mutedAmberHex(dark) : "text-chrome",
                noWrap: true,
                dir: "ltr",
            })
        );
        if (showMiniSpark && miniSparkId != null) {
            footItems.push(
                chartTray(
                    "rt-mem-tray",
                    { w: trackW + 4, h: 24, radius: 4, pad: 2, shrink: false },
                    ui.image({ key: "rt-mem-img", image: miniSparkId, w: trackW, h: 20, fit: "fill" })
                )
            );
        }
    }

    footItems.push(expandButton("rt-expand", "chevron-left", env));

    return ui.col(
        {
            key: "perf-right-tape",
            w: "full",
            h: "full",
            fill: "bg-base",
            px: 5,
            py: 9,
            gap: 6,
            align: "center",
        },
        [
            ui.col({ key: "rt-head", align: "center", gap: 1.5, shrink: false }, [
                ui.box({ pb: 2, center: true }, [
                    ledDot("rt-led", dark, l.verdict, w.activity?.kind),
                ]),
                ui.text(p995, {
                    size: 13,
                    weight: "medium",
                    lineHeight: 14,
                    tracking: -0.04,
                    tabular: true,
                    color: "text-chrome",
                    noWrap: true,
                    dir: "ltr",
                }),
                ui.text("ms", { ...AXIS_TEXT, size: 9, lineHeight: 10 }),
                ui.box({ pt: 1, center: true }, [
                    ui.text(act, { ...AXIS_TEXT, size: 9.5, color: "text-muted" }),
                ]),
            ]),
            chartTray(
                "rt-tray",
                { w: trackW + 4, grow: 1, minH: 64, radius: 5, pad: 2 },
                tapeId != null
                    ? ui.image({ key: "rt-tape-img", image: tapeId, w: "full", h: "full", fit: "fill" })
                    : ui.box({ w: "full", h: "full", fill: "surface-1" })
            ),
            ui.col({ key: "rt-foot", w: "full", align: "center", gap: 5, shrink: false }, footItems),
        ]
    );
}

// ---- Entrypoint --------------------------------------------------------------------------------

function renderPane(env, _v, props) {
    // Narrow / mobile drawer omits `props.pane`: pause telemetry display cleanly.
    if (!props || !props.pane) {
        env.cache.releaseAll();
        return ui.col(
            { key: "perf-narrow", w: "full", h: "full", center: true, fill: "bg-base", px: 16 },
            [ui.text("Paused in narrow window", META)]
        );
    }

    env.notePane(props.pane, props.compact === true);

    const dark = typeof env.Theme.IsDark === "function" ? !!env.Theme.IsDark() : true;
    const snap = typeof env.Diagnostics.Perf === "function" ? env.Diagnostics.Perf() : null;
    if (!snap || !snap.window) {
        env.cache.releaseAll();
        return ui.col(
            { key: "perf-unavail", w: "full", h: "full", center: true, fill: "bg-base", px: 16 },
            [ui.text("Performance monitor unavailable", META)]
        );
    }

    const pane = props.pane;
    const compact = !!props.compact;
    const canCompact = pane !== "split";
    const width = typeof props.width === "number" && props.width > 0 ? props.width : 640;
    const height = typeof props.height === "number" && props.height > 0 ? props.height : 230;

    if (pane === "bottom") {
        return compact
            ? renderBottomTape(env, snap, width, height, dark)
            : renderBottomFull(env, snap, width, height, dark, canCompact);
    }
    return compact && pane === "side"
        ? renderRightTape(env, snap, width, height, dark)
        : renderRightFull(env, snap, width, height, dark, canCompact);
}

module.exports = { renderPane };