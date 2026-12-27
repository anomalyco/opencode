// Ultra-lightweight Anomaly SVG motif cache (at most 3–4 fixed VM images total,
// staying far below Rune's `MAX_PLUGIN_VM_IMAGES = 32` budget!).
// - `sheenSvg`: ONE 4x64 transparent vertical sheen shared across ALL Map tiles (never re-allocated on resize!)
// - `hatchSvg`: ONE 300x72 intrinsic (600x144 at 2×) transparent 45° 6x6 hatch shared across ALL `Unattributed` regions
// - `dotMatrixSvg`: ONE 360x32 intrinsic (720x64 at 2×) transparent 2x2/6x6 dot mask shared across top rail + temporal plots
// - `totalCurveSvg`: ONE 480x44 intrinsic (960x88 at 2×) cumulative polyline SVG (only created when viewing `Total` mode)
//
// Also checks `images.State(id).status === "failed"` on cache hits so an externally evicted
// host image handle is recreated instead of sticking blank forever.

const MAX_CACHE = 8;

function newCache() {
    return { map: Object.create(null), tick: 0, count: 0 };
}

function evictIfNeeded(images, cache) {
    if (cache.count < MAX_CACHE) return;
    let oldestKey = null;
    let oldestTick = Infinity;
    for (const k of Object.keys(cache.map)) {
        if (cache.map[k].tick < oldestTick) {
            oldestTick = cache.map[k].tick;
            oldestKey = k;
        }
    }
    if (oldestKey !== null) {
        const dead = cache.map[oldestKey];
        delete cache.map[oldestKey];
        cache.count -= 1;
        images.Release(dead.id);
    }
}

const EMPTY_INFO = Object.freeze({ id: null, loaded: false });

// Single `images.State` call per sprite lookup; returns a reused `{ id, loaded }` record
// so callers do not cross the JS-Rust bridge a second time to check readiness.
function cachedSvgState(images, cache, key, make) {
    const hit = cache.map[key];
    if (hit) {
        const st = images.State(hit.id);
        if (st && st.status !== "failed") {
            cache.tick += 1;
            hit.tick = cache.tick;
            hit.info.loaded = st.status === "loaded";
            return hit.info;
        }
        // Host evicted or decode failed: drop stale entry and regenerate.
        delete cache.map[key];
        cache.count = Math.max(0, cache.count - 1);
    }
    const id = images.FromSvg(make());
    if (id) {
        evictIfNeeded(images, cache);
        cache.tick += 1;
        const st = images.State(id);
        const info = { id, loaded: !!(st && st.status === "loaded") };
        cache.map[key] = { id, tick: cache.tick, info };
        cache.count += 1;
        return info;
    }
    return EMPTY_INFO;
}

function makeSheen(pal) {
    const topOp = pal.dark ? "0.065" : "0.24";
    return `<svg xmlns="http://www.w3.org/2000/svg" width="4" height="64" viewBox="0 0 4 64"><defs><linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0%" stop-color="#ffffff" stop-opacity="${topOp}"/><stop offset="55%" stop-color="#ffffff" stop-opacity="0"/></linearGradient></defs><rect width="4" height="64" fill="url(#g)"/></svg>`;
}

// Single shared transparent vertical top sheen (`opencode-console` inset-stroked bar motif).
// Stretched horizontally via `fit: "fill"` — 1D vertical gradient looks identical at any tile width!
function sheenState(images, cache, pal) {
    return cachedSvgState(images, cache, `sh:${pal.key}`, () => makeSheen(pal));
}

function sheenSvg(images, cache, pal) {
    return sheenState(images, cache, pal).id;
}

// Single shared transparent 45° 6x6 diagonal hatch (`opencode-console` unattributed residual motif).
// `Images.FromSvg` rasterizes at 2× intrinsic size (`px = 0`), so 300x72 with `viewBox="0 0 600 144"`
// yields 600x144 (86,400 px <= 262,144 lazy-mip ceiling) while preserving exact 25:6 aspect ratio
// and 1:1 6x6 pattern density under `fit: "cover"`.
function hatchState(images, cache, pal) {
    const w = 600, h = 144;
    return cachedSvgState(images, cache, `uh:${pal.key}`, () => {
        return `<svg xmlns="http://www.w3.org/2000/svg" width="${w / 2}" height="${h / 2}" viewBox="0 0 ${w} ${h}"><defs><pattern id="p" width="6" height="6" patternUnits="userSpaceOnUse"><path d="M-1,1 l2,-2 M0,6 l6,-6 M5,7 l2,-2" stroke="${pal.textFaintRgb}" stroke-width="0.95" opacity="0.38"/></pattern></defs><rect width="${w}" height="${h}" fill="url(#p)"/></svg>`;
    });
}

function hatchSvg(images, cache, pal) {
    return hatchState(images, cache, pal).id;
}

// Single shared transparent 2x2px square dot-matrix on 6x6px pitch (`opencode.ai/data` headroom motif).
// `Images.FromSvg` rasterizes at 2× intrinsic size (`px = 0`), so 360x32 with `viewBox="0 0 720 64"`
// yields 720x64 (46,080 px <= 262,144 lazy-mip ceiling) while preserving exact 45:4 aspect ratio
// and 1:1 6x6 pattern density under `fit: "cover"`.
function dotMatrixState(images, cache, pal) {
    const w = 720, h = 64;
    return cachedSvgState(images, cache, `dm:${pal.key}`, () => {
        const dotCol = pal.dark ? pal.layer3Rgb : pal.borderBaseRgb;
        return `<svg xmlns="http://www.w3.org/2000/svg" width="${w / 2}" height="${h / 2}" viewBox="0 0 ${w} ${h}"><defs><pattern id="d" width="6" height="6" patternUnits="userSpaceOnUse"><rect x="2" y="2" width="1.6" height="1.6" fill="${dotCol}" opacity="${pal.dark ? "0.72" : "0.58"}"/></pattern></defs><rect width="${w}" height="${h}" fill="url(#d)"/></svg>`;
    });
}

function dotMatrixSvg(images, cache, pal) {
    return dotMatrixState(images, cache, pal).id;
}

// Cumulative growth polyline curve (`opencode-console` `activity/chart.tsx` motif).
// Uses fixed canonical width (480) stretched cleanly with `fit: "fill"` so dragging a resize
// handle NEVER allocates new VM images! `Images.FromSvg` already rasterizes at 2× intrinsic size
// (960x88 = 84,480 px <= 262,144 lazy-mip ceiling), so emit 1× `width`/`height` here.
function totalCurveState(images, cache, pal, steps, limit, trigger, dataSig) {
    const w = 480, h = 44;
    const key = `utc:${pal.key}:${limit || 0}:${trigger || 0}:${dataSig}`;
    return cachedSvgState(images, cache, key, () => {
        const padL = 2, padR = 5, padT = 6, padB = 3;
        const pw = w - padL - padR;
        const ph = h - padT - padB;
        let peak = 1;
        for (let i = 0; i < steps.length; i++) if (steps[i].prompt > peak) peak = steps[i].prompt;
        let yMax = peak * 1.16;
        if (limit && limit > 0 && peak >= limit * 0.35) yMax = Math.max(limit, peak * 1.04);
        const yNum = (tok) => padT + ph - (Math.max(0, Math.min(yMax, tok)) / yMax) * ph;
        const n = steps.length;
        const xNum = (i) => (n <= 1 ? padL + pw * 0.5 : padL + (i / (n - 1)) * pw);
        const baseY = (padT + ph).toFixed(1);

        const parts = [
            `<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}" viewBox="0 0 ${w} ${h}">`,
            `<defs><linearGradient id="ag" x1="0" y1="0" x2="0" y2="1"><stop offset="0%" stop-color="${pal.textStrongRgb}" stop-opacity="0.16"/><stop offset="100%" stop-color="${pal.textStrongRgb}" stop-opacity="0.0"/></linearGradient></defs>`,
        ];
        if (trigger && trigger > 0 && trigger <= yMax) {
            const ty = yNum(trigger).toFixed(1);
            parts.push(`<line x1="${padL}" y1="${ty}" x2="${w - padR}" y2="${ty}" stroke="${pal.textFaintRgb}" stroke-width="0.75" stroke-dasharray="3,4" opacity="0.65"/>`);
        }
        if (n === 1) {
            parts.push(`<circle cx="${xNum(0).toFixed(1)}" cy="${yNum(steps[0].prompt).toFixed(1)}" r="2.8" fill="${pal.textStrongRgb}"/>`);
        } else if (n > 1) {
            const flushSeg = (a, b) => {
                if (b <= a) return;
                const pts = [];
                for (let i = a; i <= b; i++) pts.push(`${xNum(i).toFixed(1)},${yNum(steps[i].prompt).toFixed(1)}`);
                parts.push(`<polygon points="${xNum(a).toFixed(1)},${baseY} ${pts.join(" ")} ${xNum(b).toFixed(1)},${baseY}" fill="${pal.layer1Rgb}" opacity="0.88"/>`);
                parts.push(`<polygon points="${xNum(a).toFixed(1)},${baseY} ${pts.join(" ")} ${xNum(b).toFixed(1)},${baseY}" fill="url(#ag)"/>`);
                parts.push(`<polyline points="${pts.join(" ")}" fill="none" stroke="${pal.textStrongRgb}" stroke-width="1.5" stroke-linejoin="round" stroke-linecap="round"/>`);
            };
            let segStart = 0;
            for (let i = 1; i < n; i++) {
                if (steps[i].modelSwitched || steps[i].afterCompaction) {
                    flushSeg(segStart, i - 1);
                    const bx = ((xNum(i - 1) + xNum(i)) * 0.5).toFixed(1);
                    parts.push(`<line x1="${bx}" y1="${padT}" x2="${bx}" y2="${baseY}" stroke="${pal.textFaintRgb}" stroke-width="0.75" stroke-dasharray="2,2" opacity="0.65"/>`);
                    segStart = i;
                }
            }
            flushSeg(segStart, n - 1);
            parts.push(`<circle cx="${xNum(n - 1).toFixed(1)}" cy="${yNum(steps[n - 1].prompt).toFixed(1)}" r="2.8" fill="${pal.textStrongRgb}"/>`);
        }
        parts.push("</svg>");
        return parts.join("");
    });
}

function totalCurveSvg(images, cache, pal, steps, limit, trigger, dataSig) {
    return totalCurveState(images, cache, pal, steps, limit, trigger, dataSig).id;
}

module.exports = {
    newCache,
    sheenSvg,
    hatchSvg,
    dotMatrixSvg,
    totalCurveSvg,
    sheenState,
    hatchState,
    dotMatrixState,
    totalCurveState,
};