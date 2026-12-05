// Direct straight-alpha RGBA8 chart rasterizers and persistent GPU surface cache for `plugins/perf/`.
//
// Streams updates via `Images.CreateSurface` + `Images.UpdateRgba` (`Pixels::set`), eliminating
// per-update SVG XML building, worker-thread `resvg` decoding, full mipmap chains, `ImageAtlas`
// shelf churn (`images_changed` whole-window damage), and second-frame async settle wakes.
// Identical code path on desktop (Windows/macOS/Linux), headless `--snap`, and `wasm32`.
//
// Design invariants (`anomaly-design` / `oc-2`):
// - Pure achromatic charcoal palette; zero bitmap text (labels stay native `ui.text` in `view.js`).
// - `surface-1` chart beds resolved via `Theme.Resolve("surface-1")` with fallback `#242424`/`#fafafa`.
// - Auto-expanding Y-axis ceiling: locked at `8 ms` when `maxSeen <= 8.0`, stepping across
//   `16 -> 24 -> 32 -> 48 -> 64 ms` when spikes exceed `8 ms` (with 2 px red caps > `ceil`).
// - Strict vermilion restraint: ONLY bar pixels strictly `> budgetMs` (never `>= budgetMs`),
//   2 px cap ticks for `workMs > ceil`, and the #1 verified breach culprit arc on the F3 ring.
// - Bounded handle lifetime: <= 1 live GPU surface + <= 1 reused `ArrayBuffer` per visible slot.

const raster = require("./raster");

const PLOT_CAP = 180;
const BUDGET_MS = 5.0;
const CEIL_MS = 8.0;
const HI_DPI = 2;
const MAX_HIST_H = 384;
const MAX_SPARK_SIDE = 680;
const CEIL_RUNGS = Object.freeze([8, 16, 24, 32, 48, 64]);

// 0-5 = Encode..Runtime; 6 = Pacing, 7 = Other, 8 = Unattributed (distinct achromatic swatches).
const STAGE_RAMPS = Object.freeze({
    dark: Object.freeze(["#2f2f2f", "#434343", "#5a5a5a", "#787878", "#a4a4a4", "#dcdcdc", "#4e4e4e", "#393939", "#262626"]),
    light: Object.freeze(["#dcdcdc", "#c2c2c2", "#a0a0a0", "#767676", "#4c4c4c", "#242424", "#b2b2b2", "#cfcfcf", "#e6e6e6"]),
});

const STAGE_RGB = Object.freeze({
    dark: Object.freeze(STAGE_RAMPS.dark.map((h) => raster.parseHexRgb(h, [122, 122, 122]))),
    light: Object.freeze(STAGE_RAMPS.light.map((h) => raster.parseHexRgb(h, [112, 112, 112]))),
});

const DARK_FALLBACK_BG = [0x24, 0x24, 0x24];
const LIGHT_FALLBACK_BG = [0xfa, 0xfa, 0xfa];
const WHITE = [255, 255, 255];
const BLACK = [0, 0, 0];

function buildPalette(dark, trayHex) {
    const bg = raster.parseHexRgb(trayHex, dark ? DARK_FALLBACK_BG : LIGHT_FALLBACK_BG);
    const ink = dark ? WHITE : BLACK;
    const barCalm = dark ? [0x7a, 0x7a, 0x7a] : [0x70, 0x70, 0x70];
    const barCalmTop = dark ? [0x9a, 0x9a, 0x9a] : [0x4f, 0x4f, 0x4f];
    const vermilion = dark ? [0xf1, 0x74, 0x71] : [0xb8, 0x2d, 0x35];
    const vermilionTop = dark ? [0xf7, 0x8e, 0x8b] : [0xcc, 0x42, 0x4a];
    return {
        bg,
        bgPx: raster.packRgb(bg),
        overPx: raster.packRgb(raster.mixRgb(bg, ink, dark ? 0.028 : 0.025)),
        budgetRgb: ink,
        budgetAlpha: Math.round((dark ? 0.22 : 0.20) * 255),
        allocPx: raster.packRgb(raster.mixRgb(bg, ink, dark ? 0.36 : 0.30)),
        barCalm,
        barCalmTop,
        barCalmTopPx: raster.packRgb(barCalmTop),
        vermilion,
        vermilionTop,
        vermilionPx: raster.packRgb(vermilion),
        p995Rgb: dark ? [0xe8, 0xe8, 0xe8] : [0x16, 0x16, 0x16],
        lineRgb: dark ? [0xfa, 0xfa, 0xfa] : [0x16, 0x16, 0x16],
        heapRgb: ink,
        heapAlpha: Math.round((dark ? 0.26 : 0.24) * 255),
        peakPx: raster.packRgb(raster.mixRgb(bg, ink, dark ? 0.24 : 0.22)),
        restRgb: ink,
        restAlpha: Math.round((dark ? 0.52 : 0.46) * 255),
        ramGradTop: dark ? 0.14 : 0.12,
    };
}

// Buckets dimensions to multiples of `step` (default 8 px) so resizing never thrashes surfaces.
function bucketDim(value, step, min) {
    const s = step || 8;
    const m = min || s;
    if (typeof value !== "number" || !isFinite(value)) return m;
    return Math.max(m, Math.floor(value / s) * s);
}

// Quantizes bar-axis length for 180-slot rolling charts to Retina-ready multiples of `PLOT_CAP`
// (`180 / 360 / 540 / 720`) so every bar has uniform integer width/gap with zero beat moiré.
function barGridDim(logicalSpan) {
    if (typeof logicalSpan !== "number" || !isFinite(logicalSpan) || logicalSpan < 140) return PLOT_CAP;
    if (logicalSpan >= 360) return PLOT_CAP * 4;
    return logicalSpan >= 240 ? PLOT_CAP * 3 : PLOT_CAP * 2;
}

function barGeom(span) {
    if (span >= PLOT_CAP * 4) return { slotPx: 4, barPx: 3 };
    if (span >= PLOT_CAP * 3) return { slotPx: 3, barPx: 2 };
    if (span >= PLOT_CAP * 2) return { slotPx: 2, barPx: 1 };
    return { slotPx: 1, barPx: 1 };
}

// Computes uniform isotropic `@2x` surface dimensions for `MemorySpark`. When capping at
// `MAX_SPARK_SIDE`, both axes share the exact same scale so endpoint dots stay circular.
function sparkSurfaceDims(logicalW, logicalH) {
    const dw = Math.max(24, Math.round(typeof logicalW === "number" && isFinite(logicalW) ? logicalW : 24));
    const dh = Math.max(12, Math.round(typeof logicalH === "number" && isFinite(logicalH) ? logicalH : 12));
    const scale = Math.min(HI_DPI, MAX_SPARK_SIDE / Math.max(dw, dh));
    return { w: Math.max(24, Math.round(dw * scale)), h: Math.max(12, Math.round(dh * scale)), scale };
}

// Persistent GPU surface cache: <= 1 live `Images.CreateSurface` handle and <= 1 reused
// `ArrayBuffer` (`Uint8Array` + `Uint32Array` shared views) per visible chart slot.
// Same-size updates stream in place via `Images.UpdateRgba` (`Pixels::set`, `structural = false`).
// Resizes release + recreate `CreateSurface(w, h)` so `UpdateRgba` matches initial size with zero
// spurious `surface_notify` wake.
function createCache(Images) {
    const slots = Object.create(null);

    function releaseEntry(entry) {
        if (entry && entry.id != null) {
            Images.Release(entry.id);
            entry.id = null;
        }
    }

    function getSurface(slot, key, width, height, drawFn) {
        const w = Math.max(1, width | 0);
        const h = Math.max(1, height | 0);
        let entry = slots[slot];
        if (!entry) {
            entry = { id: null, w: 0, h: 0, key: null, buf: null, u8: null, u32: null, aux: null };
            slots[slot] = entry;
        }

        if (entry.id != null && entry.key === key && entry.w === w && entry.h === h) {
            const st = Images.State(entry.id);
            if (st && st.status === "loaded") return entry.id;
            releaseEntry(entry);
            entry.key = null;
        }

        const sizeChanged = entry.id == null || entry.w !== w || entry.h !== h;
        if (sizeChanged) {
            releaseEntry(entry);
            const nextId = Images.CreateSurface(w, h);
            if (nextId == null) {
                entry.w = 0;
                entry.h = 0;
                entry.key = null;
                entry.buf = null;
                entry.u8 = null;
                entry.u32 = null;
                entry.aux = null;
                return null;
            }
            entry.id = nextId;
            if (entry.w !== w || entry.h !== h || !entry.u32) {
                const buf = new ArrayBuffer(w * h * 4);
                entry.buf = buf;
                entry.u8 = new Uint8Array(buf);
                entry.u32 = new Uint32Array(buf);
                entry.w = w;
                entry.h = h;
                entry.aux = null;
            }
        }

        drawFn(entry, w, h);
        let ok = Images.UpdateRgba(entry.id, entry.u8, w, h);
        if (!ok && !sizeChanged) {
            releaseEntry(entry);
            const retryId = Images.CreateSurface(w, h);
            if (retryId == null) {
                entry.key = null;
                return null;
            }
            entry.id = retryId;
            ok = Images.UpdateRgba(entry.id, entry.u8, w, h);
        }
        if (!ok) {
            releaseEntry(entry);
            entry.key = null;
            return null;
        }
        entry.key = key;
        Images.State(entry.id);
        return entry.id;
    }

    function prune(keepList) {
        const keep = Object.create(null);
        for (let i = 0; i < keepList.length; i++) keep[keepList[i]] = true;
        const names = Object.keys(slots);
        for (let i = 0; i < names.length; i++) {
            const name = names[i];
            if (!keep[name]) {
                releaseEntry(slots[name]);
                delete slots[name];
            }
        }
    }

    function releaseAll() {
        const names = Object.keys(slots);
        for (let i = 0; i < names.length; i++) {
            releaseEntry(slots[names[i]]);
            delete slots[names[i]];
        }
    }

    function isReady(slot) {
        const e = slots[slot];
        return !!(e && e.id != null && e.key != null);
    }

    return { getSurface, isReady, prune, releaseAll };
}

function quantValue(bin) {
    return bin && typeof bin.lowerMs === "number" && isFinite(bin.lowerMs) ? bin.lowerMs : null;
}

// Auto-expanding Y-axis ceiling: stays at `8 ms` when `maxSeen <= 8.0`; else smallest rung in
// `[16, 24, 32, 48, 64]` covering `maxSeen * 1.08`.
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

// Frame oscilloscope (`Bottom · Full` / `Right · Full`): `w ∈ {180..720}`, `h = min(384, 2 * refPlotH)`.
function renderFrameHistogram(entry, w, h, frames, budgetMs, dark, ceilMs, trayHex, refPlotH, refPlotW) {
    const u32 = entry.u32;
    const budget = budgetMs > 0 ? budgetMs : BUDGET_MS;
    const ceil = typeof ceilMs === "number" && isFinite(ceilMs) && ceilMs >= budget ? ceilMs : Math.max(CEIL_MS, budget * 1.6);
    const refH = typeof refPlotH === "number" && isFinite(refPlotH) && refPlotH > 0 ? refPlotH : h;
    const refW = typeof refPlotW === "number" && isFinite(refPlotW) && refPlotW > 0 ? refPlotW : w;
    const scaleY = h / refH;
    const scaleX = w / refW;
    const padTop = 3 * scaleY;
    const plotH = Math.max(10 * scaleY, (refH - 4) * scaleY);
    const yZeroF = padTop + plotH;
    const yZero = Math.min(h, Math.max(1, Math.round(yZeroF)));
    const yBudgetF = padTop + plotH * (1 - budget / ceil);
    const yBudgetRow = Math.max(0, Math.min(yZero - 1, Math.round(yBudgetF)));

    const auxKey = `${dark ? 1 : 0}:${trayHex || ""}:${budget}:${ceil}:${refH}:${h}`;
    let aux = entry.aux;
    if (!aux || aux.key !== auxKey) {
        const pal = buildPalette(dark, trayHex);
        aux = {
            key: auxKey,
            pal,
            calmLut: raster.buildLinearLut(h, yBudgetF, yZeroF, pal.barCalmTop, pal.barCalm),
            tipLut: raster.buildLinearLut(h, padTop, yBudgetF, pal.vermilionTop, pal.vermilion),
        };
        entry.aux = aux;
    }
    const { pal, calmLut, tipLut } = aux;

    u32.fill(pal.bgPx);
    if (yBudgetRow > 0) u32.fill(pal.overPx, 0, yBudgetRow * w);

    const list = Array.isArray(frames) ? frames : [];
    const n = Math.min(list.length, PLOT_CAP);
    const { slotPx, barPx } = barGeom(w);
    const startSlot = PLOT_CAP - n;
    const invCeil = 1 / ceil;
    const minBarPx = Math.max(1, Math.round(scaleY));
    const capRows = Math.min(h, Math.max(1, Math.round(2 * scaleY)));
    const tipEps = 0.15 * scaleY;
    const p995X = [];
    const p995Y = [];

    for (let i = 0; i < n; i++) {
        const pt = list[list.length - n + i];
        const x0 = (startSlot + i) * slotPx;
        const ms = pt && typeof pt.workMs === "number" && isFinite(pt.workMs) ? pt.workMs : null;

        if (ms !== null && ms > 0) {
            const baseMs = ms < budget ? ms : budget;
            const yBase = Math.max(yBudgetRow, Math.min(yZero - minBarPx, Math.round(padTop + plotH * (1 - baseMs * invCeil))));
            raster.fillColLut(u32, w, x0, yBase, yZero, barPx, calmLut);
            // Strict geometric boundary: vermilion ONLY for pixels physically ABOVE budgetMs.
            if (ms > budget && yBudgetRow > 0) {
                const topMs = ms < ceil ? ms : ceil;
                const yTopF = padTop + plotH * (1 - topMs * invCeil);
                if (yBudgetF - yTopF > tipEps) {
                    raster.fillColLut(u32, w, x0, Math.max(0, Math.min(yBudgetRow - 1, Math.round(yTopF))), yBudgetRow, barPx, tipLut);
                }
                if (ms > ceil) raster.fillColSolid(u32, w, x0, 0, capRows, barPx, pal.vermilionPx);
            }
        }

        const q = quantValue(pt && pt.rollingP995);
        if (q !== null) {
            const clamped = q < 0 ? 0 : q > ceil ? ceil : q;
            p995X.push(x0 + barPx * 0.5);
            p995Y.push(padTop + plotH * (1 - clamped * invCeil));
        }
    }

    raster.blendHLine(u32, w, h, yBudgetRow, pal.budgetRgb, pal.budgetAlpha, 0.75 * scaleY);

    if (p995X.length >= 2) {
        const [lr, lg, lb] = pal.p995Rgb;
        const maxA = Math.round(0.92 * 255);
        const p995Stroke = Math.max(1.25, 1.25 * Math.sqrt(scaleY * Math.min(scaleY, Math.max(0.75, scaleX))));
        for (let i = 1; i < p995X.length; i++) {
            raster.drawAaSegment(u32, w, h, p995X[i - 1], p995Y[i - 1], p995X[i], p995Y[i], lr, lg, lb, maxA, p995Stroke, 0, 0, 0);
        }
    }
}

// Slim monochrome UI allocation lane synced with the 180-frame ring (`w <= 720`, `@2x` height).
function renderAllocLane(entry, w, h, frames, dark, trayHex, scale) {
    const u32 = entry.u32;
    const pal = buildPalette(dark, trayHex);
    u32.fill(pal.bgPx);

    const list = Array.isArray(frames) ? frames : [];
    const n = Math.min(list.length, PLOT_CAP);
    let maxBytes = 0;
    for (let i = 0; i < n; i++) {
        const b = list[list.length - n + i]?.uiAllocBytes;
        if (typeof b === "number" && isFinite(b) && b > maxBytes) maxBytes = b;
    }
    if (maxBytes <= 0 || n === 0) return;

    const sc = typeof scale === "number" && isFinite(scale) && scale > 0 ? scale : 1;
    const pad = Math.max(1, Math.round(sc));
    const minBar = Math.max(1, Math.round(sc));
    const { slotPx, barPx } = barGeom(w);
    const startSlot = PLOT_CAP - n;
    const plotH = Math.max(4, h - pad * 2);
    const yZero = h - pad;
    const invMax = plotH / maxBytes;
    for (let i = 0; i < n; i++) {
        const b = list[list.length - n + i]?.uiAllocBytes;
        if (typeof b !== "number" || !isFinite(b) || b <= 0) continue;
        const bh = Math.max(minBar, Math.round(b * invMax));
        raster.fillColSolid(u32, w, (startSlot + i) * slotPx, Math.max(0, yZero - bh), yZero, barPx, pal.allocPx);
    }
}

// Horizontal seismograph tape (`Bottom · Tape`, default compact card: `w <= 720`, `@2x` height `52`).
function renderHorizontalTape(entry, w, h, frames, budgetMs, dark, ceilMs, trayHex, scale) {
    const u32 = entry.u32;
    const pal = buildPalette(dark, trayHex);
    const sc = typeof scale === "number" && isFinite(scale) && scale > 0 ? scale : 1;
    const budget = budgetMs > 0 ? budgetMs : BUDGET_MS;
    const ceil = typeof ceilMs === "number" && isFinite(ceilMs) && ceilMs >= budget ? ceilMs : Math.max(CEIL_MS, budget * 1.6);

    const padTop = Math.max(1, Math.round(2 * sc));
    const padBot = Math.max(1, Math.round(sc));
    const plotH = Math.max(8, h - padTop - padBot);
    const yZero = padTop + plotH;
    const yBudgetF = padTop + plotH * (1 - budget / ceil);
    const yBudgetRow = Math.max(0, Math.min(yZero - 1, Math.round(yBudgetF)));

    u32.fill(pal.bgPx);
    if (yBudgetRow > 0) u32.fill(pal.overPx, 0, yBudgetRow * w);

    const list = Array.isArray(frames) ? frames : [];
    const n = Math.min(list.length, PLOT_CAP);
    const { slotPx, barPx } = barGeom(w);
    const startSlot = PLOT_CAP - n;
    const invCeil = 1 / ceil;
    const minBarPx = Math.max(1, Math.round(sc));
    const capRows = Math.min(h, Math.max(1, Math.round(1.5 * sc)));
    const tipEps = 0.15 * sc;

    for (let i = 0; i < n; i++) {
        const ms = list[list.length - n + i]?.workMs;
        if (typeof ms !== "number" || !isFinite(ms) || ms <= 0) continue;
        const x0 = (startSlot + i) * slotPx;
        const baseMs = ms < budget ? ms : budget;
        const yBase = Math.max(yBudgetRow, Math.min(yZero - minBarPx, Math.round(padTop + plotH * (1 - baseMs * invCeil))));
        raster.fillColSolid(u32, w, x0, yBase, yZero, barPx, pal.barCalmTopPx);
        if (ms > budget && yBudgetRow > 0) {
            const topMs = ms < ceil ? ms : ceil;
            const yTopF = padTop + plotH * (1 - topMs * invCeil);
            if (yBudgetF - yTopF > tipEps) {
                raster.fillColSolid(u32, w, x0, Math.max(0, Math.min(yBudgetRow - 1, Math.round(yTopF))), yBudgetRow, barPx, pal.vermilionPx);
            }
            if (ms > ceil) raster.fillColSolid(u32, w, x0, 0, capRows, barPx, pal.vermilionPx);
        }
    }

    raster.blendHLine(u32, w, h, yBudgetRow, pal.budgetRgb, pal.budgetAlpha, 0.75 * sc);
}

// Vertical seismograph wall tape (`Right · Tape`: bars grow left -> right, newest at bottom).
// Row-major layout fills every bar via native Rust SIMD `u32.fill` (zero inner pixel loop).
function renderVerticalTape(entry, w, h, frames, budgetMs, dark, ceilMs, trayHex, scale) {
    const u32 = entry.u32;
    const pal = buildPalette(dark, trayHex);
    const sc = typeof scale === "number" && isFinite(scale) && scale > 0 ? scale : 1;
    const budget = budgetMs > 0 ? budgetMs : BUDGET_MS;
    const ceil = typeof ceilMs === "number" && isFinite(ceilMs) && ceilMs >= budget ? ceilMs : Math.max(CEIL_MS, budget * 1.6);

    const padLeft = Math.max(1, Math.round(sc));
    const plotW = Math.max(10, w - padLeft - 2.5 * sc);
    const xBudgetF = padLeft + (plotW * budget) / ceil;
    const xBudgetCol = Math.max(padLeft + 1, Math.min(w - 1, Math.round(xBudgetF)));
    const xTipStart = xBudgetCol + 1;

    // Build row 0 with both zones, then double-copy vertically via native `copyWithin` (<= 10 calls).
    u32.fill(pal.bgPx, 0, Math.min(w, xTipStart));
    if (xTipStart < w) u32.fill(pal.overPx, xTipStart, w);
    let filled = 1;
    while (filled < h) {
        const count = filled <= h - filled ? filled : h - filled;
        u32.copyWithin(filled * w, 0, count * w);
        filled += count;
    }

    const list = Array.isArray(frames) ? frames : [];
    const n = Math.min(list.length, PLOT_CAP);
    const { slotPx, barPx } = barGeom(h);
    const startSlot = PLOT_CAP - n;
    const invCeil = plotW / ceil;
    const minBarPx = Math.max(1, Math.round(sc));
    const capStart = Math.max(xTipStart, w - Math.max(2, Math.round(1.75 * sc)));
    const tipEps = 0.15 * sc;

    for (let i = 0; i < n; i++) {
        const ms = list[list.length - n + i]?.workMs;
        if (typeof ms !== "number" || !isFinite(ms) || ms <= 0) continue;
        const y0 = (startSlot + i) * slotPx;
        const baseMs = ms < budget ? ms : budget;
        const baseEnd = Math.min(xTipStart, Math.max(padLeft + minBarPx, Math.round(padLeft + baseMs * invCeil)));
        for (let r = 0; r < barPx; r++) u32.fill(pal.barCalmTopPx, (y0 + r) * w + padLeft, (y0 + r) * w + baseEnd);
        // Start breach vermilion strictly right of `xBudgetCol` so the hairline blends over calm/bg.
        if (ms > budget && xTipStart < w) {
            const topMs = ms < ceil ? ms : ceil;
            const xEndF = padLeft + topMs * invCeil;
            if (xEndF - xBudgetF > tipEps) {
                const tipEnd = Math.min(w, Math.max(xTipStart + 1, Math.round(xEndF)));
                for (let r = 0; r < barPx; r++) u32.fill(pal.vermilionPx, (y0 + r) * w + xTipStart, (y0 + r) * w + tipEnd);
            }
            if (ms > ceil) {
                for (let r = 0; r < barPx; r++) u32.fill(pal.vermilionPx, (y0 + r) * w + capStart, (y0 + r) * w + w);
            }
        }
    }

    const [br, bgc, bb] = pal.budgetRgb;
    const lineTh = 0.75 * sc;
    const subA = lineTh > 1.05 && xBudgetCol > 0 ? Math.min(255, Math.round(pal.budgetAlpha * Math.min(1, lineTh - 1))) : 0;
    for (let y = 0; y < h; y++) {
        const row = y * w;
        raster.blendOpaque(u32, row + xBudgetCol, br, bgc, bb, pal.budgetAlpha);
        if (subA > 0) raster.blendOpaque(u32, row + xBudgetCol - 1, br, bgc, bb, subA);
    }
}

// Precomputes angle-sorted annulus pixel table once per `(size, strokeWidth, dark)` so 4 Hz stage
// ring redraws run zero `Math.atan2` / `Math.sqrt` calls (~1,070..2,040 annulus pixels total).
function buildRingTable(s, sw, dark, scale) {
    const cx = s * 0.5;
    const cy = s * 0.5;
    const r = Math.max(8 * scale, (s - sw) * 0.5 - scale);
    const halfSw = sw * 0.5;
    const rIn = Math.max(0, r - halfSw - 0.5);
    const rOut = r + halfSw + 0.5;
    const rIn2 = rIn * rIn;
    const rOut2 = rOut * rOut;
    const minC = Math.max(0, Math.floor(cx - rOut));
    const maxC = Math.min(s - 1, Math.ceil(cx + rOut));
    const trackRgb = dark ? 255 : 0;
    const trackAlpha = 0.08;
    const trackBuf = new Uint32Array(s * s);
    const tmp = [];

    for (let y = minC; y <= maxC; y++) {
        const dy = y + 0.5 - cy;
        const dy2 = dy * dy;
        const rowOff = y * s;
        for (let x = minC; x <= maxC; x++) {
            const dx = x + 0.5 - cx;
            const d2 = dx * dx + dy2;
            if (d2 < rIn2 || d2 > rOut2) continue;
            const edge = Math.abs(Math.sqrt(d2) - r) - halfSw;
            if (edge >= 0.5) continue;
            const cov = edge <= -0.5 ? 1 : 0.5 - edge;
            const radA = Math.round(cov * 255);
            if (radA <= 0) continue;
            const off = rowOff + x;
            trackBuf[off] = raster.packRgba(trackRgb, trackRgb, trackRgb, Math.round(cov * trackAlpha * 255));
            tmp.push({ off, radA, cov, deg: (Math.atan2(dy, dx) * (180 / Math.PI) + 450) % 360 });
        }
    }

    tmp.sort((a, b) => a.deg - b.deg);
    const count = tmp.length;
    const offsets = new Uint32Array(count);
    const radAlphas = new Uint8Array(count);
    const radCovs = new Float32Array(count);
    const angles = new Float32Array(count);
    for (let i = 0; i < count; i++) {
        offsets[i] = tmp[i].off;
        radAlphas[i] = tmp[i].radA;
        radCovs[i] = tmp[i].cov;
        angles[i] = tmp[i].deg;
    }
    return { s, sw, dark, count, offsets, radAlphas, radCovs, angles, trackBuf, halfAa: Math.min(0.65, (0.5 * (180 / Math.PI)) / r), trackRgb, trackAlpha };
}

function compositeRingEdge(rgb, t, trackRgb, trackA, radCov) {
    const da = trackA * (1 - t);
    const oa = t + da;
    if (oa <= 1e-4) return 0;
    const invOa = 1 / oa;
    return raster.packRgba(
        (rgb[0] * t + trackRgb * da) * invOa + 0.5,
        (rgb[1] * t + trackRgb * da) * invOa + 0.5,
        (rgb[2] * t + trackRgb * da) * invOa + 0.5,
        (oa * radCov * 255 + 0.5) | 0
    );
}

// Hollow precision F3 stage donut ring (`1.5 deg` kerf cuts, transparent straight-alpha canvas,
// vermilion ONLY on the #1 verified breach culprit group when `verdict === "breach"`).
function renderStageRing(entry, w, _h, slices, strokeWidth, dark, culpritKey, totalMs, scale) {
    const sc = typeof scale === "number" && isFinite(scale) && scale > 0 ? scale : 1;
    const sw = (strokeWidth || 6.5) * sc;
    let tab = entry.aux;
    if (!tab || tab.s !== w || tab.sw !== sw || tab.dark !== dark) {
        tab = buildRingTable(w, sw, dark, sc);
        entry.aux = tab;
    }

    const u32 = entry.u32;
    u32.set(tab.trackBuf);

    const list = Array.isArray(slices) ? slices.filter((sl) => sl && sl.ms > 0) : [];
    let sliceSum = 0;
    for (let i = 0; i < list.length; i++) sliceSum += list[i].ms;
    // Match legend denominator: max(totalMs, sliceSum) so residual leaves an honest track gap.
    const total = typeof totalMs === "number" && isFinite(totalMs) && totalMs > sliceSum ? totalMs : sliceSum;
    if (total <= 0 || tab.count === 0) return;

    const stages = dark ? STAGE_RGB.dark : STAGE_RGB.light;
    const verm = dark ? [0xf1, 0x74, 0x71] : [0xb8, 0x2d, 0x35];
    const fallback = dark ? [0x7a, 0x7a, 0x7a] : [0x70, 0x70, 0x70];
    const kerfDeg = list.length > 1 ? 1.5 : 0;
    const { count, offsets, radAlphas, radCovs, angles, halfAa, trackRgb, trackAlpha } = tab;
    const invAa = halfAa > 0 ? 0.5 / halfAa : 0;

    let angleDeg = 0;
    const arcs = [];
    for (let i = 0; i < list.length; i++) {
        const sl = list[i];
        const sweepDeg = (sl.ms / total) * 360;
        const drawDeg = Math.max(0, sweepDeg - kerfDeg);
        if (drawDeg >= 0.4) {
            const rgb = culpritKey && sl.key === culpritKey ? verm : stages[sl.rampIndex] || fallback;
            const a0 = angleDeg + kerfDeg * 0.5;
            arcs.push({ a0, a1: a0 + drawDeg, rgb, mask: raster.packRgbMask(rgb), full: drawDeg >= 359.5 });
        }
        angleDeg += sweepDeg;
    }
    if (arcs.length === 0) return;

    if (arcs.length === 1 && arcs[0].full) {
        const mask = arcs[0].mask;
        for (let k = 0; k < count; k++) u32[offsets[k]] = raster.withAlpha(mask, radAlphas[k]);
        return;
    }

    // Single sorted walk: adjacent slice ramps never overlap because `2 * halfAa <= 1.3 < kerfDeg`.
    let ai = 0;
    for (let k = 0; k < count; k++) {
        const ang = angles[k];
        while (ai < arcs.length && ang > arcs[ai].a1 + halfAa) ai++;
        if (ai >= arcs.length) break;
        const arc = arcs[ai];
        const lo = arc.a0 - halfAa;
        if (ang < lo) continue;
        if (ang >= arc.a0 + halfAa && ang <= arc.a1 - halfAa) {
            u32[offsets[k]] = raster.withAlpha(arc.mask, radAlphas[k]);
        } else {
            const cIn = ang < arc.a0 + halfAa ? (ang - lo) * invAa : 1;
            const cOut = ang > arc.a1 - halfAa ? (arc.a1 + halfAa - ang) * invAa : 1;
            const t = cIn < cOut ? cIn : cOut;
            if (t > 0) u32[offsets[k]] = compositeRingEdge(arc.rgb, t > 1 ? 1 : t, trackRgb, trackAlpha, radCovs[k]);
        }
    }

    // Wrap half-pixel AA ramp for a single partial arc starting at `0 deg` into `(360 - halfAa, 360)`.
    const first = arcs[0];
    if (first.a0 < halfAa) {
        const wrapLo = 360 + first.a0 - halfAa;
        for (let k = count - 1; k >= 0 && angles[k] >= wrapLo && angles[k] > first.a1 + halfAa; k--) {
            const t = (angles[k] - wrapLo) * invAa;
            if (t > 0) u32[offsets[k]] = compositeRingEdge(first.rgb, t > 1 ? 1 : t, trackRgb, trackAlpha, radCovs[k]);
        }
    }
}

// `opencode-console` area line sparkline for Process Memory (<= 1 Hz, strictly apples-to-apples):
// macOS plots `footprintBytes` + `footprintPeakBytes`; Windows/Linux plot `residentBytes` + `residentPeakBytes`.
function renderMemorySpark(entry, w, h, samples, restReclaimAtMs, dark, mini, trayHex, scale) {
    const u32 = entry.u32;
    const sc = typeof scale === "number" && isFinite(scale) && scale > 0 ? scale : 1;
    const padX = (mini ? 2 : 4) * sc;
    const padTop = (mini ? 2.5 : 5) * sc;
    const padBot = (mini ? 2 : 3) * sc;
    const plotH = Math.max(4, h - padTop - padBot);
    const yBot = Math.min(h - 1, Math.round(padTop + plotH));

    const auxKey = `${dark ? 1 : 0}:${trayHex || ""}:${mini ? 1 : 0}:${h}:${sc.toFixed(3)}`;
    let aux = entry.aux;
    if (!aux || aux.key !== auxKey) {
        const pal = buildPalette(dark, trayHex);
        const gradLut = new Uint32Array(h);
        const spanY = Math.max(1, yBot - padTop);
        for (let y = 0; y < h; y++) {
            let t = (y - padTop) / spanY;
            if (t < 0) t = 0;
            else if (t > 1) t = 1;
            gradLut[y] = raster.packRgb(raster.mixRgb(pal.bg, pal.lineRgb, pal.ramGradTop * (1 - t)));
        }
        aux = { key: auxKey, pal, gradLut };
        entry.aux = aux;
    }
    const { pal, gradLut } = aux;

    u32.fill(pal.bgPx);

    const list = Array.isArray(samples) ? samples : [];
    const latest = list.length > 0 ? list[list.length - 1] : null;
    const useFootprint = latest != null && typeof latest.footprintBytes === "number" && isFinite(latest.footprintBytes);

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
        const rawVal = useFootprint ? s.footprintBytes : s.residentBytes;
        if (typeof rawVal === "number" && isFinite(rawVal)) {
            primaryPts.push({ i, at, v: rawVal });
            if (rawVal < lo) lo = rawVal;
            if (rawVal > hi) hi = rawVal;
        }
        const rawPk = useFootprint ? s.footprintPeakBytes : s.residentPeakBytes;
        if (typeof rawPk === "number" && isFinite(rawPk) && (peakVal === null || rawPk > peakVal)) peakVal = rawPk;
        if (!mini && typeof s.heapLiveBytes === "number" && isFinite(s.heapLiveBytes) && s.heapLiveBytes >= 0) {
            heapPts.push({ i, at, v: s.heapLiveBytes });
            if (s.heapLiveBytes < lo) lo = s.heapLiveBytes;
            if (s.heapLiveBytes > hi) hi = s.heapLiveBytes;
        }
    }

    if (!mini && peakVal !== null && peakVal > hi) hi = peakVal;
    if (primaryPts.length < 2 || !isFinite(lo) || !isFinite(hi)) return;

    const plotW = Math.max(4, w - padX * 2);
    const span = Math.max(hi - lo, hi * 0.08, 1);
    const minV = Math.max(0, lo - span * 0.08);
    const maxV = hi + span * 0.08;
    const invV = plotH / Math.max(1, maxV - minV);
    const tSpan = tMax > tMin ? tMax - tMin : 0;
    const invCount = 1 / Math.max(1, list.length - 1);
    const xOf = (pt) => (tSpan > 0 ? padX + ((pt.at - tMin) / tSpan) * plotW : padX + pt.i * invCount * plotW);
    const yOf = (v) => padTop + plotH - (v - minV) * invV;

    // Dashed horizontal peak line (`3,4` scaled).
    if (!mini && peakVal !== null) {
        const yp = Math.max(0, Math.min(h - 1, Math.round(yOf(peakVal))));
        const xEnd = Math.min(w, Math.round(w - padX));
        const dashOn = Math.max(1, Math.round(3 * sc));
        const dashStep = Math.max(2, Math.round(7 * sc));
        const peakRows = Math.max(1, Math.round(0.75 * sc));
        for (let r = 0; r < peakRows && yp + r < h; r++) {
            const rowOff = (yp + r) * w;
            for (let x = Math.round(padX); x < xEnd; x += dashStep) {
                u32.fill(pal.peakPx, rowOff + x, rowOff + Math.min(xEnd, x + dashOn));
            }
        }
    }

    const xs = new Float32Array(primaryPts.length);
    const ys = new Float32Array(primaryPts.length);
    for (let i = 0; i < primaryPts.length; i++) {
        xs[i] = xOf(primaryPts[i]);
        ys[i] = yOf(primaryPts[i].v);
    }

    // Linear-gradient vertical area fill under `primaryPts`.
    let seg = 0;
    const xStart = Math.max(0, Math.floor(xs[0]));
    const xLast = Math.min(w - 1, Math.ceil(xs[xs.length - 1]));
    for (let x = xStart; x <= xLast; x++) {
        const px = x + 0.5;
        if (px < xs[0] || px > xs[xs.length - 1]) continue;
        while (seg < xs.length - 2 && xs[seg + 1] < px) seg++;
        const x0 = xs[seg];
        const x1 = xs[seg + 1];
        const t = x1 > x0 ? (px - x0) / (x1 - x0) : 0;
        const yVal = ys[seg] + (ys[seg + 1] - ys[seg]) * (t < 0 ? 0 : t > 1 ? 1 : t);
        const yStart = Math.max(0, Math.round(yVal));
        let p = yStart * w + x;
        for (let y = yStart; y <= yBot; y++) {
            u32[p] = gradLut[y];
            p += w;
        }
    }

    // Dashed vertical rest-reclaim tick (`2,2` scaled), blended AFTER area fill so it stays visible under the curve.
    if (!mini && typeof restReclaimAtMs === "number" && isFinite(restReclaimAtMs) && tSpan > 0 && restReclaimAtMs >= tMin && restReclaimAtMs <= tMax) {
        const rx = Math.max(0, Math.min(w - 1, Math.round(padX + ((restReclaimAtMs - tMin) / tSpan) * plotW)));
        const [rr, rg, rb] = pal.restRgb;
        const ra = pal.restAlpha;
        const dashOn = Math.max(1, Math.round(2 * sc));
        const dashStep = Math.max(2, Math.round(4 * sc));
        const tickW = Math.max(1, Math.round(0.75 * sc));
        for (let y = Math.max(0, Math.round(padTop - sc)); y <= yBot; y += dashStep) {
            const yEnd = Math.min(yBot, y + dashOn - 1);
            for (let yy = y; yy <= yEnd; yy++) {
                const rowOff = yy * w;
                for (let dx = 0; dx < tickW && rx + dx < w; dx++) {
                    raster.blendOpaque(u32, rowOff + rx + dx, rr, rg, rb, ra);
                }
            }
        }
    }

    // Dashed heap live polyline (`2.5,2.5` scaled).
    if (!mini && heapPts.length >= 2) {
        const [hr, hg, hb] = pal.heapRgb;
        let phase = 0;
        let px = xOf(heapPts[0]);
        let py = yOf(heapPts[0].v);
        for (let i = 1; i < heapPts.length; i++) {
            const nx = xOf(heapPts[i]);
            const ny = yOf(heapPts[i].v);
            phase = raster.drawAaSegment(u32, w, h, px, py, nx, ny, hr, hg, hb, pal.heapAlpha, 0.9 * sc, phase, 2.5 * sc, 5.0 * sc);
            px = nx;
            py = ny;
        }
    }

    // Primary area line + latest-sample endpoint dot (isotropic `sc` preserves a true circle).
    const [lr, lg, lb] = pal.lineRgb;
    const strokeW = (mini ? 1.2 : 1.5) * sc;
    for (let i = 1; i < xs.length; i++) {
        raster.drawAaSegment(u32, w, h, xs[i - 1], ys[i - 1], xs[i], ys[i], lr, lg, lb, 255, strokeW, 0, 0, 0);
    }
    raster.drawAaDisc(u32, w, h, xs[xs.length - 1], ys[ys.length - 1], (mini ? 1.6 : 2.6) * sc, lr, lg, lb);
}

module.exports = {
    BUDGET_MS,
    CEIL_MS,
    CEIL_RUNGS,
    HI_DPI,
    MAX_HIST_H,
    STAGE_RAMPS,
    bucketDim,
    barGridDim,
    sparkSurfaceDims,
    computeFrameCeil,
    createCache,
    renderFrameHistogram,
    renderAllocLane,
    renderHorizontalTape,
    renderVerticalTape,
    renderStageRing,
    renderMemorySpark,
};
