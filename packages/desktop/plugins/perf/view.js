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
//     (in `charts.js`), and (3) #1 verified breach culprit arc & 5 px swatch.

const ui = require("@opencode/ui");
const charts = require("./charts");

const BOTTOM_TAPE_H = 46;
const BOTTOM_FULL_H = 224;
const RIGHT_TAPE_W = 52;
const MAIN_MIN_W = 280;
const RESIDUAL_EPS_MS = 0.05;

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

// Short percentile formatter: NEVER rounds a sub-budget value `[budget - 0.05, budget)` up to `"5.0"`.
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

function primaryMemory(sample) {
    if (!sample) {
        return {
            label: "RSS",
            bytes: null,
            peakBytes: null,
            secondary: { label: "Commit", bytes: null },
        };
    }
    // macOS (`footprintBytes != null`): lead with Footprint paired STRICTLY with `footprintPeakBytes`
    // (matches macOS Activity Monitor, always `current <= peak`), showing `RSS` as secondary row.
    if (typeof sample.footprintBytes === "number" && isFinite(sample.footprintBytes)) {
        const peakBytes =
            typeof sample.footprintPeakBytes === "number" && isFinite(sample.footprintPeakBytes)
                ? sample.footprintPeakBytes
                : null;
        const rssBytes =
            typeof sample.residentBytes === "number" && isFinite(sample.residentBytes)
                ? sample.residentBytes
                : null;
        return {
            label: "Footprint",
            bytes: sample.footprintBytes,
            peakBytes,
            secondary: { label: "RSS", bytes: rssBytes },
        };
    }
    // Windows / Linux (`footprintBytes == null`): lead with RSS paired STRICTLY with
    // `residentPeakBytes` (`null` if absent — NEVER mix `residentBytes` with `footprintPeakBytes`!).
    const rssBytes =
        typeof sample.residentBytes === "number" && isFinite(sample.residentBytes)
            ? sample.residentBytes
            : null;
    const peakBytes =
        typeof sample.residentPeakBytes === "number" && isFinite(sample.residentPeakBytes)
            ? sample.residentPeakBytes
            : null;
    const secondary =
        typeof sample.privateCommitBytes === "number" && isFinite(sample.privateCommitBytes)
            ? { label: "Commit", bytes: sample.privateCommitBytes }
            : typeof sample.anonymousResidentBytes === "number" && isFinite(sample.anonymousResidentBytes)
              ? { label: "Anon RSS", bytes: sample.anonymousResidentBytes }
              : { label: "Commit", bytes: null };
    return { label: "RSS", bytes: rssBytes, peakBytes, secondary };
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
        const pm = primaryMemory(s);
        const heap = fmtMb(s.heapLiveBytes, false);
        const slope =
            mem.slopeMbS !== null
                ? `${mem.slopeMbS >= 0 ? "+" : ""}${mem.slopeMbS.toFixed(2)} MB/s`
                : "n/a";
        const parts = [`${pm.label.toLowerCase()} ${fmtMb(pm.bytes, false)}`];
        if (pm.peakBytes != null) {
            parts.push(`peak ${fmtMb(pm.peakBytes, false)}`);
        }
        const isFootprint = pm.label === "Footprint";
        parts.push(`${pm.secondary.label.toLowerCase()} ${fmtMb(pm.secondary.bytes, false)}`);
        parts.push(`heap ${heap}`, `${isFootprint ? "rssSlope" : "slope"} ${slope}`);
        if (mem.restDropMb !== null) {
            parts.push(
                `${isFootprint ? "rssRest" : "rest"} ${mem.restDropMb > 0 ? "-" : "+"}${Math.abs(mem.restDropMb)} MB`
            );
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

function captureControls(env, snap, dark, tight) {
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
            armed ? mutedAmberHex(dark) : undefined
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
                const txt = buildCopyReport(env.latestSnap || snap);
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
    if (env.canExport()) {
        items.push(exportButton("ctl-export", env, snapHasFrames(snap), false));
    }
    return ui.row({ key: "perf-controls", gap: tight ? 1 : 2, align: "center", shrink: false }, items);
}

function snapHasFrames(snap) {
    const w = snap && snap.window;
    if (!w) return false;
    return (w.latency && w.latency.count > 0) || (Array.isArray(w.frames) && w.frames.length > 0);
}

function exportButton(key, env, hasFrames, compact) {
    const saving = env.getExportState() === "saving";
    const disabled = saving || !hasFrames;
    const size = compact ? 24 : 18;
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
    return ui.row(props, [ui.icon("download", { size: compact ? 13 : 12, color: "icon-weak" })]);
}

function tapeChip(key, env) {
    return ui.row(
        {
            key,
            role: "button",
            label: "Tape",
            help: "Collapse to compact chromeless seismograph tape",
            h: 18,
            px: 6,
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
            ui.text("Tape", {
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

function closeButton(key, env) {
    return ui.row(
        {
            key,
            role: "button",
            label: "Close Performance",
            help: "Hide Performance monitor (Ctrl/Cmd+Shift+F3)",
            w: 18,
            h: 18,
            radius: 4,
            center: true,
            hover: "surface-hover",
            press: "surface-press",
            hoverTransition: "instant",
            shrink: false,
            onPress: () => env.hide(),
        },
        [ui.icon("close", { size: 12, color: "icon-weak" })]
    );
}

function slotActions(keyPrefix, env, targetEdge, compactLabel) {
    const label = targetEdge === "right" ? (compactLabel ? "Right" : "Dock right") : "Bottom";
    const help =
        targetEdge === "right"
            ? "Move Performance monitor to trailing right edge"
            : "Move Performance monitor to bottom edge";
    return ui.row({ key: `${keyPrefix}-actions`, gap: 4, align: "center", shrink: false }, [
        ghostLink(`${keyPrefix}-flip`, label, false, () => env.setEdge(targetEdge), help),
        tapeChip(`${keyPrefix}-tape`, env),
        closeButton(`${keyPrefix}-close`, env),
    ]);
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

// ---- Memo helpers ------------------------------------------------------------------------------

function memo(v, key, version, build) {
    return v && typeof v.Memo === "function" ? v.Memo(key, version, build) : build();
}

function imgToken(env, slot, id) {
    return id != null ? `${id}:${env.cache.isReady(slot) ? 1 : 0}` : "n:0";
}

function activityKey(act) {
    if (!act) return "none";
    if (act.kind === "active") {
        const hz = typeof act.drawnHz === "number" && isFinite(act.drawnHz) ? Math.round(act.drawnHz) : 0;
        return `a:${hz}`;
    }
    if (act.kind === "phantomWake") {
        const hz =
            typeof act.unchangedHz === "number" && isFinite(act.unchangedHz)
                ? Math.round(act.unchangedHz)
                : 0;
        return `p:${hz}`;
    }
    return act.kind || "u";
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

function renderFrameSection(env, v, snap, dark, themeId, plotW, plotH, allocH, opts, keyPrefix) {
    const w = snap.window;
    const l = w.latency;
    const budget = l.budgetMs || charts.BUDGET_MS;
    const ceil = charts.computeFrameCeil(w.frames, budget, l.p995);

    const refPlotW = charts.bucketDim(plotW, 8, 88);
    const bw = charts.barGridDim(plotW);
    const refPlotH = charts.bucketDim(plotH, 8, 36);
    const bh = Math.min(charts.MAX_HIST_H, refPlotH * charts.HI_DPI);
    const exactPlotH = Math.max(34, Math.round(plotH));
    const ah = Math.max(12, Math.round(allocH));
    const ahPx = ah * charts.HI_DPI;
    const themeTag = dark ? "d" : "l";
    const trayHex = env.trayHex || "";

    // Update persistent @2x RGBA surfaces outside `v.Memo` so `Images.State` keeps `Dep::Image` subscribed on hits.
    const histSlot = `${keyPrefix}-hist`;
    const allocSlot = `${keyPrefix}-alloc`;
    const histId = env.cache.getSurface(
        histSlot,
        `${w.revision}:${bw}:${bh}:${refPlotW}:${refPlotH}:${themeTag}:${trayHex}:${budget}:${ceil}`,
        bw,
        bh,
        (entry, sw, sh) => charts.renderFrameHistogram(entry, sw, sh, w.frames, budget, dark, ceil, trayHex, refPlotH, refPlotW)
    );
    const allocId = env.cache.getSurface(
        allocSlot,
        `${w.revision}:${bw}:${ahPx}:${themeTag}:${trayHex}`,
        bw,
        ahPx,
        (entry, sw, sh) => charts.renderAllocLane(entry, sw, sh, w.frames, dark, trayHex, charts.HI_DPI)
    );

    const stacked = !!opts.stacked;
    const hasActions = !!opts.trailingActions;
    const actionsKey = opts.actionsKey || (hasActions ? "1" : "0");
    const hasExport = env.canExport();
    const exportPad = hasExport ? 22 : 0;
    const exportKey = hasExport ? `${env.getExportState()}:${snapHasFrames(snap) ? 1 : 0}` : "0";
    const tightCtl = plotW < 280 + exportPad;
    const narrowTitle = plotW < 210;
    const showAct = stacked ? plotW >= 210 : plotW >= (hasActions ? 360 : 240) + exportPad;
    const showStatus = !stacked && plotW >= (hasActions ? 470 : 350) + exportPad;
    const showP50P95 = !stacked || plotW >= 250;
    const showP99 = plotW >= 285;
    const showInput = !stacked && plotW >= 390;
    const showStackedStatus = plotW >= 230;
    const tightStackedCtl = plotW < 230 + (hasExport ? 26 : 0);

    const layoutFlags =
        `${stacked ? 1 : 0}${tightCtl ? 1 : 0}${narrowTitle ? 1 : 0}${showAct ? 1 : 0}` +
        `${showStatus ? 1 : 0}${showP50P95 ? 1 : 0}${showP99 ? 1 : 0}${showInput ? 1 : 0}` +
        `${showStackedStatus ? 1 : 0}${tightStackedCtl ? 1 : 0}:${actionsKey}:${exportKey}`;
    const memoKey =
        `${w.revision}:${activityKey(w.activity)}:${w.capture}:${l.verdict}:${l.count}:${l.breaches}:${budget}:${ceil}:` +
        `${themeId}:${themeTag}:${bw}:${bh}:${exactPlotH}:${ah}:${layoutFlags}:` +
        `${imgToken(env, histSlot, histId)}:${imgToken(env, allocSlot, allocId)}`;

    return memo(v, `${keyPrefix}-frame`, memoKey, () => {
        const p50 = fmtBinShort(l.p50, budget);
        const p95 = fmtBinShort(l.p95, budget);
        const p99 = fmtBinShort(l.p99, budget);
        const p995 = fmtBinShort(l.p995, budget);
        const inputMs = showInput ? latestInputMs(w.frames) : null;
        const allocStr = fmtAllocMean(w.frames);

        const trailingActions = opts.trailingActions || null;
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
            ui.text(narrowTitle ? "Frame" : "Frame time", SECTION_TITLE),
        ];
        if (showAct) {
            headerLeft.push(sepDot(`${keyPrefix}-s0`), ui.text(fmtActivity(w.activity, false), META));
        }
        if (showStatus) {
            headerLeft.push(
                sepDot(`${keyPrefix}-s1`),
                ui.text(statusText, {
                    ...MICRO,
                    color: l.breaches > 0 || w.capture !== "live" ? "text-muted" : "text-faint",
                })
            );
        }

        const headerRight = stacked
            ? trailingActions || ui.row({ w: 0, h: 0 })
            : ui.row({ gap: 6, align: "center", shrink: false }, [
                  captureControls(env, snap, dark, tightCtl || hasActions),
                  trailingActions || ui.row({ w: 0, h: 0 }),
              ]);

        const headerRow = ui.row(
            { key: `${keyPrefix}-hdr`, w: "full", h: 18, align: "center", justify: "between", gap: 6, shrink: false },
            [ui.row({ gap: 5, align: "center", shrink: true, minW: 0 }, headerLeft), headerRight]
        );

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
        if (showInput && inputMs !== null) {
            kpiItems.push(sepDot(`${keyPrefix}-ks4`), ui.text("Input", MICRO), ui.text(`${fmt1(inputMs)} ms`, META));
        }

        // Exact pinned Y-axis ticks matching `charts.js` `yOf` coordinates against displayed tray height:
        // trayPad(3) + padTop(3) + max(10, exactPlotH - 4) * (1 - budget / ceil) - labelH(11) / 2.
        const topLabel = String(Math.round(ceil));
        const budgetLabel = Number.isInteger(budget) ? String(budget) : budget.toFixed(1);
        const axisW = budgetLabel.length >= 3 ? 21 : ceil >= 10 ? 17 : 14;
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
                    rightCell(axisW, ui.text(budgetLabel, { ...AXIS_TEXT, color: "text-muted" })),
                ])
            );
        }
        axisChildren.push(
            ui.box({ key: `${keyPrefix}-ax-bot`, pin: { top: Math.max(14, trayH - 11), right: 0 } }, [
                rightCell(axisW, ui.text("0", AXIS_TEXT)),
            ])
        );
        const axisCol = ui.box(
            { key: `${keyPrefix}-axis`, w: axisW, h: "full", shrink: false },
            axisChildren
        );

        const histImg =
            histId != null
                ? ui.image({ key: `${keyPrefix}-hist-img`, image: histId, w: "full", h: "full", fit: "fill" })
                : ui.box({ w: "full", h: "full", fill: "surface-1" });

        const allocImg =
            allocId != null
                ? ui.image({ key: `${keyPrefix}-alloc-img`, image: allocId, w: "full", h: "full", fit: "fill" })
                : ui.box({ w: "full", h: "full", fill: "surface-1" });

        const rows = [
            headerRow,
            ui.row({ key: `${keyPrefix}-kpi`, w: "full", gap: 5, align: "center", shrink: false }, kpiItems),
        ];
        if (stacked) {
            rows.push(
                ui.row(
                    { key: `${keyPrefix}-ctl-row`, w: "full", h: 18, align: "center", justify: "between", gap: 4, shrink: false },
                    [
                        captureControls(env, snap, dark, tightStackedCtl),
                        showStackedStatus
                            ? ui.text(statusText, {
                                  ...MICRO,
                                  color: l.breaches > 0 || w.capture !== "live" ? "text-muted" : "text-faint",
                              })
                            : ui.row({ w: 0, h: 0 }),
                    ]
                )
            );
        }
        rows.push(
            ui.row({ key: `${keyPrefix}-plot-row`, w: "full", grow: 1, minH: 40, gap: 6, align: "stretch" }, [
                axisCol,
                chartTray(
                    `${keyPrefix}-tray`,
                    { grow: 1, minW: 48, h: "full", radius: 6, pad: 3 },
                    histImg
                ),
            ]),
            ui.row({ key: `${keyPrefix}-alloc-row`, w: "full", h: ah + 4, gap: 6, align: "center", shrink: false }, [
                ui.box({ w: axisW, shrink: false }),
                chartTray(`${keyPrefix}-alloc-tray`, { grow: 1, minW: 48, h: ah + 4, radius: 4, pad: 2 }, allocImg),
            ]),
            ui.row({ key: `${keyPrefix}-alloc-meta`, w: "full", h: 13, pl: axisW + 6, align: "center", justify: "between", shrink: false }, [
                ui.text("UI allocations", MICRO),
                ui.text(`avg ${allocStr}`, { ...MICRO, color: "text-muted" }),
            ])
        );

        return ui.col({ key: `${keyPrefix}-col`, w: "full", h: "full", grow: 1, minH: 0, gap: 5 }, rows);
    });
}

function renderStageSection(env, v, snap, dark, themeId, ringSize, showInlineCaches, keyPrefix, preMode, preData) {
    const w = snap.window;
    // Read stage mode outside `v.Memo` so any host state subscriptions stay active on memo hits.
    const mode = preMode || (env.getStageMode() === "spike" ? "spike" : "avg");
    const data = preData || resolveStageData(w, mode);
    const isBreach = !!(w.latency && w.latency.verdict === "breach");
    const activeCulpritKey = isBreach && data.available ? data.culpritGroup : null;
    const headingCulprit = isBreach ? data.culpritPretty : null;
    const themeTag = dark ? "d" : "l";

    const rs = Math.max(54, Math.round(ringSize));
    const sw = rs >= 78 ? 7.5 : 6.5;
    const ringSlot = `${keyPrefix}-ring`;
    const ringKey = stageRingKey(data, mode, rs, themeTag, activeCulpritKey);
    const ringPx = rs * charts.HI_DPI;
    const ringId = env.cache.getSurface(
        ringSlot,
        `${ringKey}@${charts.HI_DPI}`,
        ringPx,
        ringPx,
        (entry, rw, rh) => charts.renderStageRing(entry, rw, rh, data.slices, sw, dark, activeCulpritKey, data.centerMs, charts.HI_DPI)
    );

    const memoCache = showInlineCaches ? fmtCachePct(w.caches?.memo, false) : null;
    const paintCache = showInlineCaches ? fmtCachePct(w.caches?.paint, false) : null;
    const appCache = showInlineCaches ? fmtCachePct(w.caches?.app, false) : null;
    const cacheKey = showInlineCaches
        ? `${memoCache.text}:${memoCache.cold ? 1 : 0}|${paintCache.text}:${paintCache.cold ? 1 : 0}|${appCache.text}:${appCache.cold ? 1 : 0}`
        : "";
    const memoKey =
        `${themeId}:${ringKey}:${data.slices.length}:${data.emptyReason}:${headingCulprit || ""}:` +
        `${showInlineCaches ? 1 : 0}:${cacheKey}:${imgToken(env, ringSlot, ringId)}`;

    return memo(v, `${keyPrefix}-stages`, memoKey, () => {
        const ramp = dark ? charts.STAGE_RAMPS.dark : charts.STAGE_RAMPS.light;
        // Match `renderStageRing` denominator so percentages never exceed 100% or disagree with arcs.
        const denom = Math.max(data.centerMs > 0 ? data.centerMs : 0, data.total > 0 ? data.total : 0);

        const headerRow = ui.row(
            { key: `${keyPrefix}-hdr`, w: "full", h: 18, align: "center", justify: "between", gap: 6, shrink: false },
            [
                ui.row({ gap: 6, align: "center", shrink: true, minW: 0 }, [
                    ui.text("Stages", SECTION_TITLE),
                    headingCulprit
                        ? ui.row({ gap: 4, align: "center", shrink: true, minW: 0 }, [
                              sepDot(`${keyPrefix}-cs`),
                              ui.text(headingCulprit, {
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

        const rowH = data.slices.length >= 8 ? 13 : data.slices.length >= 7 ? 14 : 15;
        const rowGap = data.slices.length >= 7 ? 1.5 : 2.5;
        const rowsEl = data.available
            ? ui.col(
                  { key: `${keyPrefix}-rows`, grow: 1, minW: 0, gap: rowGap, justify: "center" },
                  data.slices.map((sl, idx) => {
                      const isCulprit = !!(activeCulpritKey && sl.key === activeCulpritKey);
                      const swatch = isCulprit
                          ? vermilionHex(dark)
                          : ui.hex((ramp[sl.rampIndex] || "#8f8f8f") + "ff");
                      const pct = denom > 0 ? Math.round((sl.ms / denom) * 100) : 0;
                      // Positional key prevents live 4 Hz rank swaps from mid-spring overlapping text.
                      return ui.row(
                          { key: `${keyPrefix}-r-${idx}`, w: "full", h: rowH, align: "center", gap: 6 },
                          [
                              ui.box({ w: 5, h: 5, radius: 1.5, fill: swatch, shrink: false }),
                              ui.row({ grow: 1, minW: 0, align: "center" }, [
                                  ui.text(sl.label, {
                                      ...ROW_LABEL,
                                      size: 11,
                                      lineHeight: rowH,
                                      color: isCulprit ? "text-chrome" : "text-muted",
                                      weight: isCulprit ? "medium" : "regular",
                                  }),
                              ]),
                              rightCell(48, ui.text(`${fmt2(sl.ms)} ms`, { ...ROW_VALUE, size: 11, lineHeight: rowH })),
                              rightCell(27, ui.text(`${pct}%`, MICRO)),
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
                    { key: `${keyPrefix}-caches`, w: "full", h: 17, align: "center", justify: "between", gap: 6, shrink: false },
                    [
                        ui.text("Cache", { ...MICRO, color: "text-muted" }),
                        ui.row({ gap: 6, align: "center", shrink: false }, [
                            cItem("Memo", memoCache, `${keyPrefix}-cm`),
                            sepDot(`${keyPrefix}-cs1`),
                            cItem("Paint", paintCache, `${keyPrefix}-cp`),
                            sepDot(`${keyPrefix}-cs2`),
                            cItem("App", appCache, `${keyPrefix}-ca`),
                        ]),
                    ]
                )
            );
        }

        return ui.col({ key: `${keyPrefix}-col`, w: "full", h: "full", grow: 1, minH: 0, gap: 5 }, children);
    });
}

function renderMemorySection(env, v, snap, dark, themeId, sparkW, sparkH, keyPrefix, trailingActions, actionsKey) {
    const p = snap.process;
    const mem = summarizeMemory(p);
    const themeTag = dark ? "d" : "l";
    const isFootprint = !!(
        mem.latest &&
        typeof mem.latest.footprintBytes === "number" &&
        isFinite(mem.latest.footprintBytes)
    );
    const pm = mem.supported && !mem.waiting ? primaryMemory(mem.latest) : null;
    const dispW = charts.bucketDim(sparkW, 8, 72);
    const dispH = charts.bucketDim(sparkH, 8, 36);
    const { w: bw, h: bh, scale: sparkScale } = charts.sparkSurfaceDims(dispW, dispH);
    const restKey = mem.restAtMs != null ? Math.round(mem.restAtMs) : "none";
    const trayHex = env.trayHex || "";
    const sparkSlot = `${keyPrefix}-spark`;

    // Update persistent isotropic @2x RGBA surface outside `v.Memo` so `Images.State` keeps `Dep::Image` subscribed on hits.
    const sparkId =
        mem.supported && !mem.waiting
            ? env.cache.getSurface(
                  sparkSlot,
                  `${p.revision}:${bw}:${bh}:${themeTag}:${trayHex}:${restKey}:${pm.label}`,
                  bw,
                  bh,
                  (entry, sw, sh) => charts.renderMemorySpark(entry, sw, sh, p.samples, mem.restAtMs, dark, false, trayHex, sparkScale)
              )
            : null;

    const hasActions = !!trailingActions;
    const showRestInline = mem.restDropMb !== null && (!hasActions || sparkW >= 340);
    const showSlopeInline = !hasActions || sparkW >= (isFootprint ? 275 : 255);
    const memoKey =
        `${p ? p.revision : "n"}:${p ? p.status : "n"}:${themeId}:${themeTag}:${bw}:${bh}:${restKey}:` +
        `${pm ? pm.label : ""}:${actionsKey || (hasActions ? "1" : "0")}:${showRestInline ? 1 : 0}${showSlopeInline ? 1 : 0}:` +
        `${imgToken(env, sparkSlot, sparkId)}`;

    return memo(v, `${keyPrefix}-memory`, memoKey, () => {
        const climbing = mem.slopeMbS !== null && mem.slopeMbS >= 0.25;
        const slopePrefix = isFootprint ? "RSS " : "";
        const slopeText =
            mem.slopeMbS === null
                ? "—"
                : `${slopePrefix}${mem.slopeMbS >= 0 ? "+" : ""}${mem.slopeMbS.toFixed(1)} MB/s`;

        const headerRight = [];
        if (showRestInline) {
            const restPrefix = isFootprint ? "RSS rest " : "Rest ";
            headerRight.push(
                ui.text(`${restPrefix}${mem.restDropMb > 0 ? "-" : "+"}${Math.abs(mem.restDropMb)} MB`, {
                    ...MICRO,
                    color: "text-muted",
                }),
                sepDot(`${keyPrefix}-rs`)
            );
        }
        if (showSlopeInline) {
            headerRight.push(
                ui.text(slopeText, {
                    ...META,
                    color: climbing ? mutedAmberHex(dark) : "text-faint",
                    weight: climbing ? "medium" : "regular",
                })
            );
        }
        if (trailingActions) {
            if (headerRight.length > 0) headerRight.push(ui.box({ w: 2, h: 1, shrink: false }));
            headerRight.push(trailingActions);
        }

        const headerRow = ui.row(
            { key: `${keyPrefix}-hdr`, w: "full", h: 18, align: "center", justify: "between", gap: 6, shrink: false },
            [
                ui.text("Memory", SECTION_TITLE),
                ui.row({ gap: 5, align: "center", shrink: false }, headerRight),
            ]
        );

        if (!mem.supported) {
            return ui.col({ key: `${keyPrefix}-col`, w: "full", h: "full", grow: 1, minH: 0, gap: 5 }, [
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
            return ui.col({ key: `${keyPrefix}-col`, w: "full", h: "full", grow: 1, minH: 0, gap: 5 }, [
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
        const sparkImg =
            sparkId != null
                ? ui.image({ key: `${keyPrefix}-spark-img`, image: sparkId, w: "full", h: "full", fit: "fill" })
                : ui.box({ w: "full", h: "full", fill: "surface-1" });

        const metricRow = (k, label, value) =>
            ui.row({ key: k, w: "full", h: 15, align: "center", justify: "between", gap: 6 }, [
                ui.text(label, ROW_LABEL),
                rightCell(62, ui.text(value, ROW_VALUE)),
            ]);

        const heroItems = [
            ui.text(fmtMb(pm.bytes, false), KPI_HERO),
            ui.text(pm.label, MICRO),
        ];
        if (pm.peakBytes != null) {
            heroItems.push(
                sepDot(`${keyPrefix}-pk`),
                ui.text("Peak", MICRO),
                ui.text(fmtMb(pm.peakBytes, false), META)
            );
        }

        return ui.col({ key: `${keyPrefix}-col`, w: "full", h: "full", grow: 1, minH: 0, gap: 5 }, [
            headerRow,
            ui.row({ key: `${keyPrefix}-hero`, w: "full", gap: 5, align: "center", shrink: false }, heroItems),
            chartTray(
                `${keyPrefix}-tray`,
                { w: "full", grow: 1, minH: 48, radius: 6, pad: 3 },
                sparkImg
            ),
            ui.col({ key: `${keyPrefix}-rows`, w: "full", gap: 2, shrink: false }, [
                metricRow(`${keyPrefix}-sec`, pm.secondary.label, fmtMb(pm.secondary.bytes, false)),
                metricRow(`${keyPrefix}-heap`, "Heap live", fmtMb(s.heapLiveBytes, false)),
            ]),
        ]);
    });
}

// ---- Layout 1: Bottom · Full (`h: 224` card in `window.bottom`) --------------------------------

function renderBottomFull(env, v, snap, winW, availH, dark, themeId) {
    if (typeof availH === "number" && availH > 0 && availH < 340) {
        return renderBottomTape(env, v, snap, winW, dark, themeId);
    }
    const cardW = Math.max(240, winW - 16);
    const cardH =
        typeof availH === "number" && availH > 0
            ? Math.min(BOTTOM_FULL_H, Math.max(156, Math.floor(availH * 0.48)))
            : BOTTOM_FULL_H;
    const innerH = cardH - 20;
    const allocH = 14;
    // Exact fixed siblings + gaps + tray pads: 79 + allocH = 93 (unstacked), + 23 = 116 (stacked).
    const unstackedPlotH = Math.max(34, innerH - 93);
    const stackedPlotH = Math.max(34, innerH - 116);
    const sparkH = Math.max(40, innerH - 89);

    // Exact horizontal chrome: px(14)*2 = 28; each divider adds 2*gap(14) + rule(0.5) = 28.5.
    const showMem = cardW >= 720;
    const showStages = cardW >= 540;
    const keepSlots = ["bf-hist", "bf-alloc"];
    if (showStages) keepSlots.push("bf-ring");
    if (showMem) keepSlots.push("bf-spark");
    env.cache.prune(keepSlots);

    const cols = [];
    if (showMem && showStages) {
        const avail = Math.max(240, cardW - 85);
        // Continuous monotonic clamp (<= 340 pt on ultrawide); extra room goes to Frame time.
        const stageW = Math.min(340, Math.max(210, Math.floor(avail * 0.27)));
        const memW = Math.min(340, Math.max(200, Math.floor(avail * 0.24)));
        const frameW = Math.max(180, avail - stageW - memW);
        const ringSize = Math.min(86, Math.max(54, Math.floor(Math.min(innerH - 56, stageW * 0.31))));
        const tightAct = memW < 318;
        const actions = slotActions("bf", env, "right", tightAct);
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
                    "bf"
                ),
            ]),
            vRule("bf-div-1"),
            ui.col({ key: "bf-c2", w: stageW, shrink: false, h: "full" }, [
                renderStageSection(env, v, snap, dark, themeId, ringSize, stageW >= 245 && innerH >= 170, "bf"),
            ]),
            vRule("bf-div-2"),
            ui.col({ key: "bf-c3", w: memW, shrink: false, h: "full" }, [
                renderMemorySection(env, v, snap, dark, themeId, memW - 10, sparkH, "bf", actions, `r:${tightAct ? 1 : 0}`),
            ])
        );
    } else if (showStages) {
        const avail = Math.max(200, cardW - 57);
        const stageW = Math.min(270, Math.max(200, Math.floor(avail * 0.40)));
        const frameW = Math.max(160, avail - stageW);
        const ringSize = Math.min(74, Math.max(54, Math.floor(Math.min(innerH - 56, stageW * 0.30))));
        const actions = slotActions("bf", env, "right", true);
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
                    { stacked, trailingActions: actions, actionsKey: "r:1" },
                    "bf"
                ),
            ]),
            vRule("bf-div-1"),
            ui.col({ key: "bf-c2", w: stageW, shrink: false, h: "full" }, [
                renderStageSection(env, v, snap, dark, themeId, ringSize, false, "bf"),
            ])
        );
    } else {
        const frameW = Math.max(160, cardW - 28);
        const actions = slotActions("bf", env, "right", true);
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
                    { stacked, trailingActions: actions, actionsKey: "r:1" },
                    "bf"
                ),
            ])
        );
    }

    return ui.col({ key: "perf-bottom-slot", w: "full", px: 8, pb: 8, shrink: false }, [
        ui.row(
            {
                key: "perf-bottom-full",
                w: "full",
                h: cardH,
                radius: 10,
                fill: "bg-base",
                border: "border-base",
                borderWidth: 0.5,
                px: 14,
                py: 10,
                gap: 14,
                align: "stretch",
                clip: true,
            },
            cols
        ),
    ]);
}

// ---- Layout 2: Bottom · Tape (default chromeless `46 pt` seismograph card) ---------------------

function renderBottomTape(env, v, snap, winW, dark, themeId) {
    env.cache.prune(["bt-tape"]);

    const cardW = Math.max(240, winW - 16);
    const w = snap.window;
    const l = w.latency;
    const p = snap.process;
    const budget = l.budgetMs || charts.BUDGET_MS;
    const ceil = charts.computeFrameCeil(w.frames, budget, l.p995);
    const mem = summarizeMemory(p);
    const climbing = mem.slopeMbS !== null && mem.slopeMbS >= 0.25;

    const showStage = cardW >= 500;
    const showMem = cardW >= 420;
    const showSlope = climbing && cardW >= 640;
    const showExport = env.canExport();
    const hasFrames = snapHasFrames(snap);
    const exportKey = showExport ? `${env.getExportState()}:${hasFrames ? 1 : 0}` : "0";

    const reserved =
        164 +
        (showStage ? 92 : 0) +
        (showMem ? 70 : 0) +
        (showSlope ? 68 : 0) +
        (showExport ? 26 : 0) +
        44;
    const tapeW = charts.barGridDim(Math.max(88, cardW - reserved));
    const tapeH = 26;
    const tapeHPx = tapeH * charts.HI_DPI;
    const themeTag = dark ? "d" : "l";
    const trayHex = env.trayHex || "";

    const tapeId = env.cache.getSurface(
        "bt-tape",
        `${w.revision}:${tapeW}:${tapeHPx}:${themeTag}:${trayHex}:${budget}:${ceil}`,
        tapeW,
        tapeHPx,
        (entry, sw, sh) => charts.renderHorizontalTape(entry, sw, sh, w.frames, budget, dark, ceil, trayHex, charts.HI_DPI)
    );

    const memoKey =
        `${w.revision}:${p ? p.revision : "n"}:${p ? p.status : "n"}:${activityKey(w.activity)}:${l.verdict}:${budget}:${ceil}:` +
        `${themeId}:${themeTag}:${tapeW}:${tapeH}:${showStage ? 1 : 0}${showMem ? 1 : 0}${showSlope ? 1 : 0}:${exportKey}:` +
        `${imgToken(env, "bt-tape", tapeId)}`;

    return memo(v, "bt-body", memoKey, () => {
        const p995 = fmtBinShort(l.p995, budget);
        const act = fmtActivity(w.activity, false);
        const stage = tapeStageSummary(w);
        const pm = primaryMemory(mem.latest);
        const memStr = mem.latest ? fmtMb(pm.bytes, false) : "—";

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
                    ui.text(memStr, META_MED),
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
        // Canonical achromatic export + expand controls — zero tab header, zero `×`.
        const tailBtns = showExport
            ? [exportButton("bt-export", env, hasFrames, true), expandButton("bt-expand", "chevron-up", env)]
            : [expandButton("bt-expand", "chevron-up", env)];
        rightItems.push(ui.row({ key: "bt-act", gap: 2, align: "center", shrink: false }, tailBtns));

        return ui.col({ key: "perf-bottom-slot", w: "full", px: 8, pb: 8, shrink: false }, [
            ui.row(
                {
                    key: "perf-bottom-tape",
                    w: "full",
                    h: BOTTOM_TAPE_H,
                    radius: 10,
                    fill: "bg-base",
                    border: "border-base",
                    borderWidth: 0.5,
                    px: 12,
                    gap: 10,
                    align: "center",
                    clip: true,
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
            ),
        ]);
    });
}

// ---- Layout 3: Right · Full (`w: clamp(300..340)` in `window.right`) ---------------------------

function rightFullCardWidth(availWinW) {
    // Always preserve >= 280 pt usable space in `window-main` (even in a 420x360 Settings window!).
    const maxForMain = Math.max(120, Math.floor(availWinW - MAIN_MIN_W - 8));
    const preferred = availWinW >= 1200 ? 340 : 300;
    return Math.min(preferred, maxForMain);
}

function renderRightFull(env, v, snap, availWinW, availH, dark, themeId, rtl) {
    const cardW = rightFullCardWidth(availWinW);
    if (cardW < 220) {
        return renderRightTape(env, v, snap, availH, dark, themeId, rtl);
    }
    const cardH = Math.max(200, availH - 8);
    const innerW = Math.max(160, cardW - 28);
    const innerH = Math.max(176, cardH - 24);

    const showStages = innerH >= 280;
    const showMem = showStages && innerH >= 420;
    const keepSlots = ["rf-hist", "rf-alloc"];
    if (showStages) keepSlots.push("rf-ring");
    if (showMem) keepSlots.push("rf-spark");
    env.cache.prune(keepSlots);

    const hasLower = showStages || showMem;
    const frameH = showMem
        ? Math.max(185, Math.min(285, Math.floor(innerH * 0.37)))
        : showStages
          ? Math.max(150, Math.floor(innerH * 0.50))
          : innerH;
    const allocH = 15;
    // Exact fixed siblings + gaps + tray pads (stacked, allocH = 15): 79 + 15 + 18 + 5 = 117.
    const plotH = Math.max(34, frameH - 117);
    const ringSize = innerW >= 300 ? 84 : 68;
    const stageMode = showStages ? (env.getStageMode() === "spike" ? "spike" : "avg") : null;
    const stageData = showStages ? resolveStageData(snap.window, stageMode) : null;
    const stageRows = stageData ? Math.max(6, stageData.slices.length) : 6;
    const stagesH = Math.max(ringSize + 68, stageRows * 16 + 72);
    const memAvailH = Math.max(120, innerH - frameH - stagesH - 49);
    const sparkH = Math.max(40, memAvailH - 89);

    const actions = slotActions("rf", env, "bottom", true);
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
                { stacked: true, trailingActions: actions, actionsKey: "b:1" },
                "rf"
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
                renderStageSection(env, v, snap, dark, themeId, ringSize, innerW >= 230, "rf", stageMode, stageData),
            ])
        );
    }
    if (showMem) {
        sections.push(
            hRule("rf-div-2"),
            ui.col({ key: "rf-s3", w: "full", grow: 1, minH: 130 }, [
                renderMemorySection(env, v, snap, dark, themeId, innerW - 8, sparkH, "rf", null, "0"),
            ])
        );
    }

    // Rune's `pr` is logical and auto-mirrors under `Flow::Rtl` — do not swap to `pl`.
    return ui.row({ key: "perf-right-slot", h: "full", pr: 8, pb: 8, shrink: false }, [
        ui.col(
            {
                key: "perf-right-full",
                w: cardW,
                h: "full",
                radius: 10,
                fill: "bg-base",
                border: "border-base",
                borderWidth: 0.5,
                px: 14,
                py: 12,
                gap: 12,
                clip: true,
            },
            sections
        ),
    ]);
}

// ---- Layout 4: Right · Tape (chromeless `52 pt` full-height vertical strip) --------------------

function renderRightTape(env, v, snap, availH, dark, themeId, rtl) {
    const cardH = Math.max(200, availH - 8);
    const w = snap.window;
    const l = w.latency;
    const p = snap.process;
    const budget = l.budgetMs || charts.BUDGET_MS;
    const ceil = charts.computeFrameCeil(w.frames, budget, l.p995);
    const mem = summarizeMemory(p);
    const pm = primaryMemory(mem.latest);
    const themeTag = dark ? "d" : "l";

    const showMiniSpark = mem.supported && !mem.waiting && cardH >= 360;
    const showExport = env.canExport() && cardH >= 280;
    const hasFrames = snapHasFrames(snap);
    const exportKey = showExport ? `${env.getExportState()}:${hasFrames ? 1 : 0}` : "0";
    env.cache.prune(showMiniSpark ? ["rt-tape", "rt-mem"] : ["rt-tape"]);

    const trackW = Math.max(24, Math.min(36, RIGHT_TAPE_W - 14));
    const trackWPx = trackW * charts.HI_DPI;
    const reservedH = (showMiniSpark ? 182 : 148) + (showExport ? 28 : 0);
    const trackH = charts.barGridDim(Math.max(80, cardH - reservedH));
    const miniDims = charts.sparkSurfaceDims(trackW, 20);
    const trayHex = env.trayHex || "";

    const tapeId = env.cache.getSurface(
        "rt-tape",
        `${w.revision}:${trackWPx}:${trackH}:${themeTag}:${trayHex}:${budget}:${ceil}`,
        trackWPx,
        trackH,
        (entry, sw, sh) => charts.renderVerticalTape(entry, sw, sh, w.frames, budget, dark, ceil, trayHex, charts.HI_DPI)
    );

    const miniSparkId = showMiniSpark
        ? env.cache.getSurface(
              "rt-mem",
              `${p.revision}:${miniDims.w}:${miniDims.h}:${themeTag}:${trayHex}:${pm.label}`,
              miniDims.w,
              miniDims.h,
              (entry, sw, sh) => charts.renderMemorySpark(entry, sw, sh, p.samples, null, dark, true, trayHex, miniDims.scale)
          )
        : null;

    const memoKey =
        `${w.revision}:${p ? p.revision : "n"}:${p ? p.status : "n"}:${activityKey(w.activity)}:${l.verdict}:${budget}:${ceil}:` +
        `${themeId}:${themeTag}:${rtl ? 1 : 0}:${trackW}:${trackH}:${showMiniSpark ? 1 : 0}:${pm.label}:${exportKey}:` +
        `${imgToken(env, "rt-tape", tapeId)}:${imgToken(env, "rt-mem", miniSparkId)}`;

    return memo(v, "rt-body", memoKey, () => {
        const p995 = fmtBinShort(l.p995, budget);
        const act = fmtActivity(w.activity, true);
        const stage = tapeStageSummary(w);
        const memShort = mem.latest ? fmtMb(pm.bytes, true) : "—";

        const footItems = [
            ui.col({ key: "rt-stg", align: "center", gap: 1, shrink: false }, [
                ui.row({ gap: 3, align: "center", shrink: false }, [
                    stage.highlight
                        ? ui.box({ w: 4, h: 4, radius: 1, fill: vermilionHex(dark), shrink: false })
                        : ui.row({ w: 0, h: 0 }),
                    ui.text(stage.shortLabel, {
                        size: 9,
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
                ui.text(memShort, {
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

        const footBtns = showExport
            ? [
                  exportButton("rt-export", env, hasFrames, true),
                  expandButton("rt-expand", rtl ? "chevron-right" : "chevron-left", env),
              ]
            : [expandButton("rt-expand", rtl ? "chevron-right" : "chevron-left", env)];
        footItems.push(ui.col({ key: "rt-act", gap: 4, align: "center", shrink: false }, footBtns));

        // Rune's `pr` is logical and auto-mirrors under `Flow::Rtl` — do not swap to `pl`.
        return ui.row({ key: "perf-right-slot", h: "full", pr: 8, pb: 8, shrink: false }, [
            ui.col(
                {
                    key: "perf-right-tape",
                    w: RIGHT_TAPE_W,
                    h: "full",
                    radius: 10,
                    fill: "bg-base",
                    border: "border-base",
                    borderWidth: 0.5,
                    px: 5,
                    py: 9,
                    gap: 6,
                    align: "center",
                    clip: true,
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
            ),
        ]);
    });
}

// ---- Entrypoint --------------------------------------------------------------------------------

function renderSlot(env, v, props, edge, compact) {
    const dark = typeof env.Theme.IsDark === "function" ? !!env.Theme.IsDark() : true;
    const themeId = typeof env.Theme.Current === "function" ? env.Theme.Current()?.id || "" : "";
    const snap = typeof env.Diagnostics.Perf === "function" ? env.Diagnostics.Perf() : null;
    if (!snap || !snap.window) {
        env.cache.releaseAll();
        return null;
    }
    env.latestSnap = snap;
    env.trayHex = typeof env.Theme.Resolve === "function" ? env.Theme.Resolve("surface-1") : "";

    const availW = props && typeof props.width === "number" && props.width > 0 ? props.width : 1280;
    const availH = props && typeof props.height === "number" && props.height > 0 ? props.height : 760;
    const dir =
        env.Diagnostics.Get("direction") ||
        (env.I18n && typeof env.I18n.Direction === "function" ? env.I18n.Direction() : "ltr");
    const rtl = dir === "rtl";

    if (edge === "bottom") {
        return compact
            ? renderBottomTape(env, v, snap, availW, dark, themeId)
            : renderBottomFull(env, v, snap, availW, availH, dark, themeId);
    }
    return compact
        ? renderRightTape(env, v, snap, availH, dark, themeId, rtl)
        : renderRightFull(env, v, snap, availW, availH, dark, themeId, rtl);
}

module.exports = { renderSlot };
