// Pure logical-unit vector SVG generators and double-buffered image handle cache for `plugins/perf/`.
//
// Design system (`anomaly-design` / `oc-2` + `opencode.ai/data` + `opencode-console`):
// - Pure achromatic charcoal palette (zero blue-slate tint, zero solid black `#000` voids).
// - Logical SVG width/height match `viewBox="0 0 W H"` (Rune rasterizes SVGs at @2x automatically).
// - Zero `<text>` inside `<svg>`; every label and tick is rendered with crisp native `ui.text`.
// - Clean solid `surface-1` chart beds with a whisper-subtle above-budget zone and crisp solid
//   `5.0 ms` threshold hairline (no dot-matrix / dashed-line moiré).
// - Auto-expanding Y-axis ceiling: locked at `8 ms` when `maxSeen <= 8.0`, stepping cleanly across
//   `16 -> 24 -> 32 -> 48 -> 64 ms` when spikes exceed `8 ms` (preserving red 2 px caps > `ceil`).
// - Strict vermilion restraint: ONLY (1) bar segment physically above `5.0 ms` (`workMs > 5.0`,
//   never `>= 5.0`, plus a 2 px ceiling cap tick for `workMs > ceil`), and (2) the single #1
//   verified breach culprit arc on the hollow F3 ring when `verdict === "breach"`.
// - Bounded handle lifetime: <= 1 displayed + <= 1 decoding handle per visible chart slot.

const PLOT_CAP = 180;
const BUDGET_MS = 5.0;
const CEIL_MS = 8.0;
const CEIL_RUNGS = Object.freeze([8, 16, 24, 32, 48, 64]);

// Pure neutral `oc-2` achromatic stage ramps (zero cool blue-slate bias):
// 0-5 = Encode..Runtime; 6 = Pacing, 7 = Other, 8 = Unattributed (distinct swatches).
const STAGE_RAMPS = Object.freeze({
    dark: Object.freeze([
        "#2f2f2f",
        "#434343",
        "#5a5a5a",
        "#787878",
        "#a4a4a4",
        "#dcdcdc",
        "#4e4e4e",
        "#393939",
        "#262626",
    ]),
    light: Object.freeze([
        "#dcdcdc",
        "#c2c2c2",
        "#a0a0a0",
        "#767676",
        "#4c4c4c",
        "#242424",
        "#b2b2b2",
        "#cfcfcf",
        "#e6e6e6",
    ]),
});

function palette(dark) {
    return dark
        ? {
              stages: STAGE_RAMPS.dark,
              vermilion: "#f17471",
              barCalm: "#7a7a7a",
              barCalmTop: "#9a9a9a",
              vermilionTop: "#f78e8b",
              line: "#fafafa",
              p995Line: "#e8e8e8",
              trayBg: "#242424",
              overZone: "rgba(255,255,255,0.028)",
              budget: "rgba(255,255,255,0.22)",
              allocBar: "rgba(255,255,255,0.36)",
              ramGradTop: "0.14",
              heapLine: "rgba(255,255,255,0.26)",
              peakLine: "rgba(255,255,255,0.24)",
              restTick: "rgba(255,255,255,0.52)",
              ringTrack: "rgba(255,255,255,0.08)",
          }
        : {
              stages: STAGE_RAMPS.light,
              vermilion: "#b82d35",
              barCalm: "#707070",
              barCalmTop: "#4f4f4f",
              vermilionTop: "#cc424a",
              line: "#161616",
              p995Line: "#161616",
              trayBg: "#fafafa",
              overZone: "rgba(0,0,0,0.025)",
              budget: "rgba(0,0,0,0.20)",
              allocBar: "rgba(0,0,0,0.30)",
              ramGradTop: "0.12",
              heapLine: "rgba(0,0,0,0.24)",
              peakLine: "rgba(0,0,0,0.22)",
              restTick: "rgba(0,0,0,0.46)",
              ringTrack: "rgba(0,0,0,0.08)",
          };
}

function f1(n) {
    return (Math.round(n * 10) / 10).toString();
}

function f2(n) {
    return (Math.round(n * 100) / 100).toString();
}

// Buckets SVG dimensions to multiples of `step` (default 8 px) so resizing never thrashes
// the GPU/SVG raster cache.
function bucketDim(value, step, min) {
    const s = step || 8;
    const m = min || s;
    if (typeof value !== "number" || !isFinite(value)) return m;
    return Math.max(m, Math.floor(value / s) * s);
}

// Double-buffered handle cache: keeps <= 1 displayed + <= 1 decoding image per chart slot.
function createCache(Images) {
    const slots = Object.create(null);

    function releaseHandle(h) {
        if (h && h.id != null) {
            Images.Release(h.id);
        }
    }

    function readStatus(id) {
        const st = Images.State(id);
        if (!st || typeof st.status !== "string") return "failed";
        return st.status;
    }

    function get(slot, key, buildSvg) {
        let entry = slots[slot];
        if (!entry) {
            entry = { displayed: null, pending: null, failedKey: null };
            slots[slot] = entry;
        }

        if (entry.displayed && entry.displayed.key === key) {
            if (entry.pending) {
                releaseHandle(entry.pending);
                entry.pending = null;
            }
            const ds = readStatus(entry.displayed.id);
            if (ds === "failed") {
                releaseHandle(entry.displayed);
                entry.displayed = null;
                entry.failedKey = key;
                return null;
            }
            return entry.displayed.id;
        }

        if (entry.pending && entry.pending.key === key) {
            const ps = readStatus(entry.pending.id);
            if (ps === "loaded") {
                releaseHandle(entry.displayed);
                entry.displayed = entry.pending;
                entry.pending = null;
                return entry.displayed.id;
            }
            if (ps === "failed") {
                releaseHandle(entry.pending);
                entry.pending = null;
                entry.failedKey = key;
                return entry.displayed ? entry.displayed.id : null;
            }
            return entry.displayed ? entry.displayed.id : entry.pending.id;
        }

        if (entry.failedKey === key) {
            return entry.displayed ? entry.displayed.id : null;
        }

        // Before superseding an obsolete pending handle, promote it if its decode already landed.
        if (entry.pending) {
            const ps = readStatus(entry.pending.id);
            if (ps === "loaded") {
                releaseHandle(entry.displayed);
                entry.displayed = entry.pending;
                entry.pending = null;
            } else {
                releaseHandle(entry.pending);
                entry.pending = null;
            }
        }

        const svg = buildSvg();
        const nextId = Images.FromSvg(svg);
        if (nextId == null) {
            entry.failedKey = key;
            return entry.displayed ? entry.displayed.id : null;
        }

        entry.failedKey = null;
        const ns = readStatus(nextId);
        if (ns === "loaded") {
            releaseHandle(entry.displayed);
            entry.displayed = { key, id: nextId };
            return nextId;
        }
        if (ns === "failed") {
            Images.Release(nextId);
            entry.failedKey = key;
            return entry.displayed ? entry.displayed.id : null;
        }
        entry.pending = { key, id: nextId };
        return entry.displayed ? entry.displayed.id : nextId;
    }

    function prune(keepList) {
        const keep = Object.create(null);
        for (let i = 0; i < keepList.length; i++) {
            keep[keepList[i]] = true;
        }
        const names = Object.keys(slots);
        for (let i = 0; i < names.length; i++) {
            const name = names[i];
            if (!keep[name]) {
                const e = slots[name];
                releaseHandle(e.displayed);
                releaseHandle(e.pending);
                delete slots[name];
            }
        }
    }

    function releaseAll() {
        const names = Object.keys(slots);
        for (let i = 0; i < names.length; i++) {
            const e = slots[names[i]];
            releaseHandle(e.displayed);
            releaseHandle(e.pending);
            delete slots[names[i]];
        }
    }

    function isReady(slot) {
        const e = slots[slot];
        return !!(e && e.displayed);
    }

    return { get, isReady, prune, releaseAll };
}

function quantValue(bin) {
    if (!bin || typeof bin.lowerMs !== "number" || !isFinite(bin.lowerMs)) return null;
    return bin.lowerMs;
}

// Auto-expanding Y-axis ceiling: stays locked at `8 ms` when `maxSeen <= 8.0`; otherwise steps to
// the smallest rung in `[16, 24, 32, 48, 64]` covering `maxSeen * 1.08`.
function computeFrameCeil(frames, budgetMs, latestP995Bin) {
    const budget = budgetMs > 0 ? budgetMs : BUDGET_MS;
    const baseCeil = Math.max(CEIL_MS, budget * 1.6);
    let maxSeen = 0;
    const list = Array.isArray(frames) ? frames : [];
    const n = Math.min(list.length, PLOT_CAP);
    for (let i = 0; i < n; i++) {
        const pt = list[list.length - n + i];
        const ms = pt && typeof pt.workMs === "number" && isFinite(pt.workMs) ? pt.workMs : 0;
        if (ms > maxSeen) maxSeen = ms;
        const q = quantValue(pt && pt.rollingP995);
        if (q !== null && q > maxSeen) maxSeen = q;
    }
    const lp = quantValue(latestP995Bin);
    if (lp !== null && lp > maxSeen) maxSeen = lp;
    if (maxSeen <= baseCeil) return baseCeil;
    const target = maxSeen * 1.08;
    for (let i = 0; i < CEIL_RUNGS.length; i++) {
        if (CEIL_RUNGS[i] >= target && CEIL_RUNGS[i] >= baseCeil) return CEIL_RUNGS[i];
    }
    return CEIL_RUNGS[CEIL_RUNGS.length - 1];
}

// Frame oscilloscope SVG with auto-expanded ceiling (`ceilMs`), solid `5.0 ms` budget hairline,
// subtle top-sheen gradient on bars, and strict vermilion strictly > `budgetMs` (+ 2 px cap > `ceil`).
function buildFrameHistogramSvg(frames, budgetMs, width, height, dark, ceilMs) {
    const w = Math.max(80, Math.round(width));
    const h = Math.max(36, Math.round(height));
    const pal = palette(dark);
    const budget = budgetMs > 0 ? budgetMs : BUDGET_MS;
    const ceil =
        typeof ceilMs === "number" && isFinite(ceilMs) && ceilMs >= budget
            ? ceilMs
            : Math.max(CEIL_MS, budget * 1.6);

    const padTop = 3;
    const padBot = 1;
    const plotH = Math.max(10, h - padTop - padBot);
    const yOf = (ms) => padTop + plotH * (1 - Math.max(0, Math.min(ms, ceil)) / ceil);
    const yZero = padTop + plotH;
    const yBudget = yOf(budget);

    const out = [
        `<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}" viewBox="0 0 ${w} ${h}">`,
        `<defs>`,
        `<linearGradient id="bgc" x1="0" y1="${f1(yBudget)}" x2="0" y2="${f1(yZero)}" gradientUnits="userSpaceOnUse">`,
        `<stop offset="0%" stop-color="${pal.barCalmTop}"/>`,
        `<stop offset="100%" stop-color="${pal.barCalm}"/>`,
        `</linearGradient>`,
        `<linearGradient id="bgt" x1="0" y1="${f1(padTop)}" x2="0" y2="${f1(yBudget)}" gradientUnits="userSpaceOnUse">`,
        `<stop offset="0%" stop-color="${pal.vermilionTop}"/>`,
        `<stop offset="100%" stop-color="${pal.vermilion}"/>`,
        `</linearGradient>`,
        `</defs>`,
        `<rect x="0" y="0" width="${w}" height="${h}" fill="${pal.trayBg}"/>`,
        `<rect x="0" y="0" width="${w}" height="${f1(yBudget)}" fill="${pal.overZone}"/>`,
    ];

    const list = Array.isArray(frames) ? frames : [];
    const n = Math.min(list.length, PLOT_CAP);
    const slotW = w / PLOT_CAP;
    const barW = Math.max(1.0, slotW - (slotW >= 2.6 ? 0.8 : slotW >= 1.8 ? 0.5 : 0.25));
    const bwS = f1(barW);
    const startSlot = PLOT_CAP - n;

    const calmParts = [];
    const tipParts = [];
    const overParts = [];
    const p995Pts = [];

    for (let i = 0; i < n; i++) {
        const pt = list[list.length - n + i];
        const x = (startSlot + i) * slotW;
        const ms = pt && typeof pt.workMs === "number" && isFinite(pt.workMs) ? pt.workMs : null;

        if (ms !== null && ms > 0) {
            const baseMs = Math.min(ms, budget);
            const yBase = yOf(baseMs);
            const baseH = Math.max(1.0, yZero - yBase);
            calmParts.push(`M${f1(x)},${f1(yZero - baseH)}h${bwS}v${f1(baseH)}h-${bwS}Z`);

            // Strict geometric boundary: vermilion ONLY for pixels physically ABOVE budgetMs.
            if (ms > budget) {
                const topMs = Math.min(ms, ceil);
                const yTop = yOf(topMs);
                const tipH = yBudget - yTop;
                if (tipH > 0.15) {
                    tipParts.push(`M${f1(x)},${f1(yTop)}h${bwS}v${f1(tipH)}h-${bwS}Z`);
                }
                if (ms > ceil) {
                    overParts.push(`M${f1(x)},0h${bwS}v2h-${bwS}Z`);
                }
            }
        }

        const q = quantValue(pt && pt.rollingP995);
        if (q !== null) {
            const px = x + barW * 0.5;
            const py = yOf(q);
            p995Pts.push(`${f1(px)},${f1(py)}`);
        }
    }

    if (calmParts.length > 0) {
        out.push(`<path d="${calmParts.join("")}" fill="url(#bgc)"/>`);
    }
    if (tipParts.length > 0) {
        out.push(`<path d="${tipParts.join("")}" fill="url(#bgt)"/>`);
    }
    if (overParts.length > 0) {
        out.push(`<path d="${overParts.join("")}" fill="${pal.vermilion}"/>`);
    }

    // Crisp solid 5.0 ms budget threshold hairline (drawn beneath P99.5 line).
    out.push(
        `<line x1="0" y1="${f1(yBudget)}" x2="${w}" y2="${f1(yBudget)}" stroke="${pal.budget}" stroke-width="0.75"/>`
    );

    // Calm monochrome rolling P99.5 polyline.
    if (p995Pts.length >= 2) {
        out.push(
            `<polyline points="${p995Pts.join(" ")}" fill="none" stroke="${pal.p995Line}" stroke-width="1.25" stroke-linejoin="round" stroke-linecap="round" opacity="0.92"/>`
        );
    }

    out.push("</svg>");
    return out.join("");
}

// Slim monochrome UI allocation lane synced with the 180-frame ring.
function buildAllocLaneSvg(frames, width, height, dark) {
    const w = Math.max(80, Math.round(width));
    const h = Math.max(10, Math.round(height));
    const pal = palette(dark);
    const list = Array.isArray(frames) ? frames : [];
    const n = Math.min(list.length, PLOT_CAP);

    let maxBytes = 0;
    for (let i = 0; i < n; i++) {
        const b = list[list.length - n + i]?.uiAllocBytes;
        if (typeof b === "number" && isFinite(b) && b > maxBytes) {
            maxBytes = b;
        }
    }

    const out = [
        `<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}" viewBox="0 0 ${w} ${h}">`,
        `<rect x="0" y="0" width="${w}" height="${h}" fill="${pal.trayBg}"/>`,
    ];

    if (maxBytes > 0 && n > 0) {
        const slotW = w / PLOT_CAP;
        const barW = Math.max(1.0, slotW - (slotW >= 2.6 ? 0.8 : 0.35));
        const startSlot = PLOT_CAP - n;
        const plotH = Math.max(4, h - 2);
        const parts = [];
        for (let i = 0; i < n; i++) {
            const b = list[list.length - n + i]?.uiAllocBytes;
            if (typeof b === "number" && isFinite(b) && b > 0) {
                const bh = Math.max(1.0, (b / maxBytes) * plotH);
                const x = (startSlot + i) * slotW;
                parts.push(`M${f2(x)},${f2(h - 1 - bh)}h${f2(barW)}v${f2(bh)}h${f2(-barW)}Z`);
            }
        }
        if (parts.length > 0) {
            out.push(`<path d="${parts.join("")}" fill="${pal.allocBar}"/>`);
        }
    }

    out.push("</svg>");
    return out.join("");
}

// Horizontal seismograph tape (`Bottom · Tape`, inside recessed surface-1 tray).
function buildHorizontalTapeSvg(frames, budgetMs, width, height, dark, ceilMs) {
    const w = Math.max(64, Math.round(width));
    const h = Math.max(16, Math.round(height));
    const pal = palette(dark);
    const budget = budgetMs > 0 ? budgetMs : BUDGET_MS;
    const ceil =
        typeof ceilMs === "number" && isFinite(ceilMs) && ceilMs >= budget
            ? ceilMs
            : Math.max(CEIL_MS, budget * 1.6);

    const padTop = 2;
    const padBot = 1;
    const plotH = Math.max(8, h - padTop - padBot);
    const yOf = (ms) => padTop + plotH * (1 - Math.max(0, Math.min(ms, ceil)) / ceil);
    const yZero = padTop + plotH;
    const yBudget = yOf(budget);

    const out = [
        `<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}" viewBox="0 0 ${w} ${h}">`,
        `<rect x="0" y="0" width="${w}" height="${h}" fill="${pal.trayBg}"/>`,
        `<rect x="0" y="0" width="${w}" height="${f1(yBudget)}" fill="${pal.overZone}"/>`,
    ];

    const list = Array.isArray(frames) ? frames : [];
    const n = Math.min(list.length, PLOT_CAP);
    const slotW = w / PLOT_CAP;
    const barW = Math.max(1.0, slotW - (slotW >= 2.6 ? 0.7 : 0.3));
    const startSlot = PLOT_CAP - n;

    const bwS = f1(barW);
    const calm = [];
    const tip = [];
    const over = [];

    for (let i = 0; i < n; i++) {
        const ms = list[list.length - n + i]?.workMs;
        if (typeof ms !== "number" || !isFinite(ms) || ms <= 0) continue;
        const x = (startSlot + i) * slotW;

        const yBase = yOf(Math.min(ms, budget));
        const baseH = Math.max(1.0, yZero - yBase);
        calm.push(`M${f1(x)},${f1(yZero - baseH)}h${bwS}v${f1(baseH)}h-${bwS}Z`);

        if (ms > budget) {
            const yTop = yOf(Math.min(ms, ceil));
            const tipH = yBudget - yTop;
            if (tipH > 0.15) {
                tip.push(`M${f1(x)},${f1(yTop)}h${bwS}v${f1(tipH)}h-${bwS}Z`);
            }
            if (ms > ceil) {
                over.push(`M${f1(x)},0h${bwS}v1.5h-${bwS}Z`);
            }
        }
    }

    if (calm.length > 0) {
        out.push(`<path d="${calm.join("")}" fill="${pal.barCalmTop}"/>`);
    }
    if (tip.length > 0) {
        out.push(`<path d="${tip.join("")}" fill="${pal.vermilion}"/>`);
    }
    if (over.length > 0) {
        out.push(`<path d="${over.join("")}" fill="${pal.vermilion}"/>`);
    }

    out.push(
        `<line x1="0" y1="${f1(yBudget)}" x2="${w}" y2="${f1(yBudget)}" stroke="${pal.budget}" stroke-width="0.75"/>`
    );
    out.push("</svg>");
    return out.join("");
}

// Vertical seismograph wall tape (`Right · Tape`, bars grow left -> right, newest at bottom).
function buildVerticalTapeSvg(frames, budgetMs, width, height, dark, ceilMs) {
    const w = Math.max(20, Math.round(width));
    const h = Math.max(64, Math.round(height));
    const pal = palette(dark);
    const budget = budgetMs > 0 ? budgetMs : BUDGET_MS;
    const ceil =
        typeof ceilMs === "number" && isFinite(ceilMs) && ceilMs >= budget
            ? ceilMs
            : Math.max(CEIL_MS, budget * 1.6);

    const padLeft = 1;
    const padRight = 2.5;
    const plotW = Math.max(10, w - padLeft - padRight);
    const xOf = (ms) => padLeft + (plotW * Math.max(0, Math.min(ms, ceil))) / ceil;
    const xBudget = xOf(budget);

    const out = [
        `<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}" viewBox="0 0 ${w} ${h}">`,
        `<rect x="0" y="0" width="${w}" height="${h}" fill="${pal.trayBg}"/>`,
        `<rect x="${f1(xBudget)}" y="0" width="${f1(w - xBudget)}" height="${h}" fill="${pal.overZone}"/>`,
    ];

    const list = Array.isArray(frames) ? frames : [];
    const n = Math.min(list.length, PLOT_CAP);
    const slotH = h / PLOT_CAP;
    const barH = Math.max(1.0, slotH - (slotH >= 2.4 ? 0.65 : 0.28));
    const startSlot = PLOT_CAP - n;

    const bhS = f1(barH);
    const calm = [];
    const tip = [];
    const over = [];

    for (let i = 0; i < n; i++) {
        const ms = list[list.length - n + i]?.workMs;
        if (typeof ms !== "number" || !isFinite(ms) || ms <= 0) continue;
        const y = (startSlot + i) * slotH;

        const baseW = Math.max(1.0, xOf(Math.min(ms, budget)) - padLeft);
        calm.push(`M${f1(padLeft)},${f1(y)}h${f1(baseW)}v${bhS}h-${f1(baseW)}Z`);

        if (ms > budget) {
            const xEnd = xOf(Math.min(ms, ceil));
            const tipW = xEnd - xBudget;
            if (tipW > 0.15) {
                tip.push(`M${f2(xBudget)},${f2(y)}h${f2(tipW)}v${f2(barH)}h${f2(-tipW)}Z`);
            }
            if (ms > ceil) {
                over.push(`M${f2(w - 1.75)},${f2(y)}h1.75v${f2(barH)}h-1.75Z`);
            }
        }
    }

    if (calm.length > 0) {
        out.push(`<path d="${calm.join("")}" fill="${pal.barCalmTop}"/>`);
    }
    if (tip.length > 0) {
        out.push(`<path d="${tip.join("")}" fill="${pal.vermilion}"/>`);
    }
    if (over.length > 0) {
        out.push(`<path d="${over.join("")}" fill="${pal.vermilion}"/>`);
    }

    out.push(
        `<line x1="${f1(xBudget)}" y1="0" x2="${f1(xBudget)}" y2="${h}" stroke="${pal.budget}" stroke-width="0.75"/>`
    );
    out.push("</svg>");
    return out.join("");
}

// Hollow precision F3 stage donut ring (`1.5 deg` kerf cuts, vermilion ONLY on the single #1
// verified breach culprit group when `verdict === "breach"`).
function buildStageRingSvg(slices, size, strokeWidth, dark, culpritKey, totalMs) {
    const s = Math.max(36, Math.round(size));
    const sw = strokeWidth || 6.5;
    const cx = s / 2;
    const cy = s / 2;
    const r = Math.max(8, (s - sw) / 2 - 1);
    const pal = palette(dark);

    const out = [
        `<svg xmlns="http://www.w3.org/2000/svg" width="${s}" height="${s}" viewBox="0 0 ${s} ${s}">`,
        `<circle cx="${f2(cx)}" cy="${f2(cy)}" r="${f2(r)}" fill="none" stroke="${pal.ringTrack}" stroke-width="${f2(sw)}"/>`,
    ];

    const list = Array.isArray(slices) ? slices.filter((sl) => sl && sl.ms > 0) : [];
    const sliceSum = list.reduce((acc, sl) => acc + sl.ms, 0);
    // Match legend denominator: max(totalMs, sliceSum) so sub-threshold residual leaves an honest
    // track gap while clock-rounding slightly over `workMs` never wraps arcs past 360 deg.
    const total =
        typeof totalMs === "number" && isFinite(totalMs) && totalMs > sliceSum ? totalMs : sliceSum;
    if (total > 0) {
        const kerfDeg = list.length > 1 ? 1.5 : 0;
        let angleDeg = -90;
        for (let i = 0; i < list.length; i++) {
            const sl = list[i];
            const sweepDeg = (sl.ms / total) * 360;
            const drawDeg = Math.max(0, sweepDeg - kerfDeg);
            if (drawDeg >= 0.4) {
                const startRad = ((angleDeg + kerfDeg * 0.5) * Math.PI) / 180;
                const endRad = ((angleDeg + kerfDeg * 0.5 + drawDeg) * Math.PI) / 180;
                const x1 = cx + r * Math.cos(startRad);
                const y1 = cy + r * Math.sin(startRad);
                const x2 = cx + r * Math.cos(endRad);
                const y2 = cy + r * Math.sin(endRad);
                const large = drawDeg > 180 ? 1 : 0;
                const color =
                    culpritKey && sl.key === culpritKey
                        ? pal.vermilion
                        : pal.stages[sl.rampIndex] || pal.barCalm;
                if (drawDeg >= 359.5) {
                    out.push(
                        `<circle cx="${f2(cx)}" cy="${f2(cy)}" r="${f2(r)}" fill="none" stroke="${color}" stroke-width="${f2(sw)}"/>`
                    );
                } else {
                    out.push(
                        `<path d="M${f2(x1)},${f2(y1)} A${f2(r)},${f2(r)} 0 ${large} 1 ${f2(x2)},${f2(y2)}" fill="none" stroke="${color}" stroke-width="${f2(sw)}" stroke-linecap="butt"/>`
                    );
                }
            }
            angleDeg += sweepDeg;
        }
    }

    out.push("</svg>");
    return out.join("");
}

// `opencode-console` area line sparkline for Process Memory (strictly apples-to-apples pairing!):
// - On macOS (`footprintBytes != null`): plots `footprintBytes` paired ONLY with `footprintPeakBytes`.
// - On Windows/Linux (`footprintBytes == null`): plots `residentBytes` paired ONLY with `residentPeakBytes`.
function buildMemorySparkSvg(samples, restReclaimAtMs, width, height, dark, mini) {
    const w = Math.max(24, Math.round(width));
    const h = Math.max(12, Math.round(height));
    const pal = palette(dark);
    const list = Array.isArray(samples) ? samples : [];

    const latest = list.length > 0 ? list[list.length - 1] : null;
    const useFootprint =
        latest != null && typeof latest.footprintBytes === "number" && isFinite(latest.footprintBytes);

    const primaryPts = [];
    const heapPts = [];
    let peakVal = null;
    let lo = Infinity;
    let hi = -Infinity;
    let tMin = Infinity;
    let tMax = -Infinity;

    for (let i = 0; i < list.length; i++) {
        const s = list[i];
        if (!s) continue;
        const at = typeof s.atMs === "number" && isFinite(s.atMs) ? s.atMs : i * 1000;
        if (at < tMin) tMin = at;
        if (at > tMax) tMax = at;
        const val = useFootprint
            ? typeof s.footprintBytes === "number" && isFinite(s.footprintBytes)
                ? s.footprintBytes
                : null
            : typeof s.residentBytes === "number" && isFinite(s.residentBytes)
              ? s.residentBytes
              : null;
        if (val !== null) {
            primaryPts.push({ i, at, v: val });
            if (val < lo) lo = val;
            if (val > hi) hi = val;
        }
        const pk = useFootprint
            ? typeof s.footprintPeakBytes === "number" && isFinite(s.footprintPeakBytes)
                ? s.footprintPeakBytes
                : null
            : typeof s.residentPeakBytes === "number" && isFinite(s.residentPeakBytes)
              ? s.residentPeakBytes
              : null;
        if (pk !== null && (peakVal === null || pk > peakVal)) {
            peakVal = pk;
        }
        const heap =
            typeof s.heapLiveBytes === "number" && isFinite(s.heapLiveBytes) && s.heapLiveBytes >= 0
                ? s.heapLiveBytes
                : null;
        if (!mini && heap !== null) {
            heapPts.push({ i, at, v: heap });
            if (heap < lo) lo = heap;
            if (heap > hi) hi = heap;
        }
    }

    if (!mini && peakVal !== null && peakVal > hi) {
        hi = peakVal;
    }

    const gradId = mini ? "mgm" : "mgf";
    const out = [
        `<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}" viewBox="0 0 ${w} ${h}">`,
        `<defs>`,
        `<linearGradient id="${gradId}" x1="0" y1="0" x2="0" y2="1">`,
        `<stop offset="0%" stop-color="${pal.line}" stop-opacity="${pal.ramGradTop}"/>`,
        `<stop offset="100%" stop-color="${pal.line}" stop-opacity="0"/>`,
        `</linearGradient>`,
        `</defs>`,
        `<rect x="0" y="0" width="${w}" height="${h}" fill="${pal.trayBg}"/>`,
    ];

    if (primaryPts.length >= 2 && isFinite(lo) && isFinite(hi)) {
        const padX = mini ? 2 : 4;
        const padTop = mini ? 2.5 : 5;
        const padBot = mini ? 2 : 3;
        const plotW = Math.max(4, w - padX * 2);
        const plotH = Math.max(4, h - padTop - padBot);
        const span = Math.max(hi - lo, hi * 0.08, 1);
        const minV = Math.max(0, lo - span * 0.08);
        const maxV = hi + span * 0.08;
        const tSpan = tMax > tMin ? tMax - tMin : 0;

        const xOf = (pt) =>
            tSpan > 0
                ? padX + ((pt.at - tMin) / tSpan) * plotW
                : padX + (pt.i / Math.max(1, list.length - 1)) * plotW;
        const yOf = (v) => padTop + plotH * (1 - (v - minV) / Math.max(1, maxV - minV));
        const yBot = padTop + plotH;

        if (!mini && peakVal !== null) {
            const yp = yOf(peakVal);
            out.push(
                `<line x1="${f1(padX)}" y1="${f1(yp)}" x2="${f1(w - padX)}" y2="${f1(yp)}" stroke="${pal.peakLine}" stroke-width="0.75" stroke-dasharray="3,4"/>`
            );
        }

        if (
            !mini &&
            typeof restReclaimAtMs === "number" &&
            isFinite(restReclaimAtMs) &&
            tSpan > 0 &&
            restReclaimAtMs >= tMin &&
            restReclaimAtMs <= tMax
        ) {
            const rx = padX + ((restReclaimAtMs - tMin) / tSpan) * plotW;
            out.push(
                `<line x1="${f1(rx)}" y1="${f1(padTop - 1)}" x2="${f1(rx)}" y2="${f1(yBot)}" stroke="${pal.restTick}" stroke-width="0.75" stroke-dasharray="2,2"/>`
            );
        }

        const coords = primaryPts.map((pt) => [xOf(pt), yOf(pt.v)]);
        const linePts = coords.map((c) => `${f1(c[0])},${f1(c[1])}`);
        const firstX = coords[0][0];
        const last = coords[coords.length - 1];
        const areaD =
            `M${f1(firstX)},${f1(yBot)} ` +
            coords.map((c) => `L${f1(c[0])},${f1(c[1])}`).join(" ") +
            ` L${f1(last[0])},${f1(yBot)} Z`;

        out.push(`<path d="${areaD}" fill="url(#${gradId})"/>`);

        if (!mini && heapPts.length >= 2) {
            const hPts = heapPts.map((pt) => `${f1(xOf(pt))},${f1(yOf(pt.v))}`);
            out.push(
                `<polyline points="${hPts.join(" ")}" fill="none" stroke="${pal.heapLine}" stroke-width="0.9" stroke-dasharray="2.5,2.5" stroke-linejoin="round"/>`
            );
        }

        out.push(
            `<polyline points="${linePts.join(" ")}" fill="none" stroke="${pal.line}" stroke-width="${mini ? "1.2" : "1.5"}" stroke-linejoin="round" stroke-linecap="round"/>`
        );
        out.push(
            `<circle cx="${f1(last[0])}" cy="${f1(last[1])}" r="${mini ? "1.6" : "2.6"}" fill="${pal.line}"/>`
        );
    }

    out.push("</svg>");
    return out.join("");
}

module.exports = {
    BUDGET_MS,
    CEIL_MS,
    CEIL_RUNGS,
    STAGE_RAMPS,
    bucketDim,
    computeFrameCeil,
    createCache,
    buildFrameHistogramSvg,
    buildAllocLaneSvg,
    buildHorizontalTapeSvg,
    buildVerticalTapeSvg,
    buildStageRingSvg,
    buildMemorySparkSvg,
};
