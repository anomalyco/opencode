// Low-level straight-alpha sRGB RGBA8 buffer primitives for `plugins/perf/charts.js`.
//
// Operates on a `Uint32Array` view sharing an `ArrayBuffer` with the `Uint8Array` passed to
// `Images.UpdateRgba` (`Pixels::set`). Bulk clears and horizontal bars use native Rust
// `Uint32Array.prototype.fill` / `copyWithin` directly in `charts.js`.

const IS_LE = new Uint8Array(new Uint32Array([1]).buffer)[0] === 1;

function packRgba(r, g, b, a) {
    const cr = r < 0 ? 0 : r > 255 ? 255 : r | 0;
    const cg = g < 0 ? 0 : g > 255 ? 255 : g | 0;
    const cb = b < 0 ? 0 : b > 255 ? 255 : b | 0;
    const ca = a < 0 ? 0 : a > 255 ? 255 : a | 0;
    return IS_LE
        ? ((ca << 24) | (cb << 16) | (cg << 8) | cr) >>> 0
        : ((cr << 24) | (cg << 16) | (cb << 8) | ca) >>> 0;
}

function packRgb(rgb) {
    return packRgba(rgb[0], rgb[1], rgb[2], 255);
}

function packRgbMask(rgb) {
    return IS_LE
        ? (rgb[2] << 16) | (rgb[1] << 8) | rgb[0]
        : (rgb[0] << 24) | (rgb[1] << 16) | (rgb[2] << 8);
}

function withAlpha(rgbMask, a) {
    return IS_LE ? ((a << 24) | rgbMask) >>> 0 : (rgbMask | a) >>> 0;
}

function parseHexRgb(hex, fallback) {
    if (typeof hex !== "string" || hex.charCodeAt(0) !== 35) return fallback;
    const n = hex.length;
    let r, g, b, a;
    if (n === 7 || n === 9) {
        r = parseInt(hex.slice(1, 3), 16);
        g = parseInt(hex.slice(3, 5), 16);
        b = parseInt(hex.slice(5, 7), 16);
        a = n === 9 ? parseInt(hex.slice(7, 9), 16) : 255;
    } else if (n === 4 || n === 5) {
        r = parseInt(hex[1] + hex[1], 16);
        g = parseInt(hex[2] + hex[2], 16);
        b = parseInt(hex[3] + hex[3], 16);
        a = n === 5 ? parseInt(hex[4] + hex[4], 16) : 255;
    } else {
        return fallback;
    }
    if (!isFinite(r) || !isFinite(g) || !isFinite(b) || !isFinite(a)) return fallback;
    if (a >= 255) return [r, g, b];
    const inv = 255 - a;
    return [
        ((r * a + fallback[0] * inv + 127) / 255) | 0,
        ((g * a + fallback[1] * inv + 127) / 255) | 0,
        ((b * a + fallback[2] * inv + 127) / 255) | 0,
    ];
}

function mixRgb(bg, fg, alpha) {
    const inv = 1 - alpha;
    return [
        Math.round(fg[0] * alpha + bg[0] * inv),
        Math.round(fg[1] * alpha + bg[1] * inv),
        Math.round(fg[2] * alpha + bg[2] * inv),
    ];
}

// Alpha-blends straight-alpha `(sr, sg, sb, sa)` onto an opaque pixel in `u32`.
function blendOpaque(u32, idx, sr, sg, sb, sa) {
    if (sa <= 0) return;
    if (sa >= 255) {
        u32[idx] = packRgba(sr, sg, sb, 255);
        return;
    }
    const d = u32[idx];
    const dr = IS_LE ? d & 255 : (d >>> 24) & 255;
    const dg = IS_LE ? (d >>> 8) & 255 : (d >>> 16) & 255;
    const db = IS_LE ? (d >>> 16) & 255 : (d >>> 8) & 255;
    const inv = 255 - sa;
    u32[idx] = packRgba(
        ((sr * sa + dr * inv + 127) / 255) | 0,
        ((sg * sa + dg * inv + 127) / 255) | 0,
        ((sb * sa + db * inv + 127) / 255) | 0,
        255
    );
}

function blendHLine(u32, w, h, y, rgb, alpha, thickness) {
    const r = rgb[0];
    const g = rgb[1];
    const b = rgb[2];
    const th = thickness > 1 ? thickness : 1;
    if (y >= 0 && y < h) {
        const off = y * w;
        for (let x = 0; x < w; x++) blendOpaque(u32, off + x, r, g, b, alpha);
    }
    const extra = th - 1;
    if (extra > 0.05 && y + 1 >= 0 && y + 1 < h) {
        const subA = Math.min(255, Math.round(alpha * Math.min(1, extra)));
        if (subA > 0) {
            const off2 = (y + 1) * w;
            for (let x = 0; x < w; x++) blendOpaque(u32, off2 + x, r, g, b, subA);
        }
    }
}

function fillColSolid(u32, w, x0, y0, y1, barPx, col) {
    let p = y0 * w + x0;
    if (barPx === 3) {
        for (let y = y0; y < y1; y++) {
            u32[p] = col;
            u32[p + 1] = col;
            u32[p + 2] = col;
            p += w;
        }
    } else if (barPx === 2) {
        for (let y = y0; y < y1; y++) {
            u32[p] = col;
            u32[p + 1] = col;
            p += w;
        }
    } else {
        for (let y = y0; y < y1; y++) {
            u32[p] = col;
            p += w;
        }
    }
}

function fillColLut(u32, w, x0, y0, y1, barPx, lut) {
    let p = y0 * w + x0;
    if (barPx === 3) {
        for (let y = y0; y < y1; y++) {
            const c = lut[y];
            u32[p] = c;
            u32[p + 1] = c;
            u32[p + 2] = c;
            p += w;
        }
    } else if (barPx === 2) {
        for (let y = y0; y < y1; y++) {
            const c = lut[y];
            u32[p] = c;
            u32[p + 1] = c;
            p += w;
        }
    } else {
        for (let y = y0; y < y1; y++) {
            u32[p] = lut[y];
            p += w;
        }
    }
}

function buildLinearLut(h, yTop, yBot, topRgb, botRgb) {
    const lut = new Uint32Array(h);
    const span = Math.max(1e-4, yBot - yTop);
    for (let y = 0; y < h; y++) {
        let t = (y + 0.5 - yTop) / span;
        if (t < 0) t = 0;
        else if (t > 1) t = 1;
        lut[y] = packRgba(
            Math.round(topRgb[0] + (botRgb[0] - topRgb[0]) * t),
            Math.round(topRgb[1] + (botRgb[1] - topRgb[1]) * t),
            Math.round(topRgb[2] + (botRgb[2] - topRgb[2]) * t),
            255
        );
    }
    return lut;
}

// Draws an anti-aliased round-capped line segment onto an opaque `u32` buffer, walking a ~3 px
// band along the major axis. Supports an optional running dash pattern when `dashPeriod > 0`.
function drawAaSegment(u32, w, h, x0, y0, x1, y1, r, g, b, maxAlpha, strokeW, dashPhase, dashOn, dashPeriod) {
    const dx = x1 - x0;
    const dy = y1 - y0;
    const len2 = dx * dx + dy * dy;
    if (len2 < 1e-6) return dashPhase;
    const len = Math.sqrt(len2);
    const invLen2 = 1 / len2;
    const halfW = strokeW * 0.5;
    const reach = halfW + 0.55;
    const dashed = dashPeriod > 0;
    const steep = Math.abs(dy) > Math.abs(dx);
    const loM = Math.min(steep ? y0 : x0, steep ? y1 : x1);
    const hiM = Math.max(steep ? y0 : x0, steep ? y1 : x1);
    const majorMin = Math.max(0, Math.floor(loM - reach));
    const majorMax = Math.min((steep ? h : w) - 1, Math.ceil(hiM + reach));
    const minorLimit = (steep ? w : h) - 1;
    const slope = steep ? dx / dy : dy / dx;
    const m0 = steep ? y0 : x0;
    const n0 = steep ? x0 : y0;

    for (let m = majorMin; m <= majorMax; m++) {
        const pm = m + 0.5;
        const cm = pm < loM ? loM : pm > hiM ? hiM : pm;
        const nEst = n0 + (cm - m0) * slope;
        const minorMin = Math.max(0, Math.floor(nEst - reach));
        const minorMax = Math.min(minorLimit, Math.ceil(nEst + reach));
        for (let n = minorMin; n <= minorMax; n++) {
            const px = (steep ? n : m) + 0.5;
            const py = (steep ? m : n) + 0.5;
            let t = ((px - x0) * dx + (py - y0) * dy) * invLen2;
            if (t < 0) t = 0;
            else if (t > 1) t = 1;
            if (dashed && (dashPhase + t * len) % dashPeriod >= dashOn) continue;
            const ox = px - (x0 + t * dx);
            const oy = py - (y0 + t * dy);
            const edge = Math.sqrt(ox * ox + oy * oy) - halfW;
            if (edge < 0.5) {
                const cov = edge <= -0.5 ? 1 : 0.5 - edge;
                blendOpaque(u32, steep ? m * w + n : n * w + m, r, g, b, (cov * maxAlpha + 0.5) | 0);
            }
        }
    }
    return dashed ? (dashPhase + len) % dashPeriod : 0;
}

function drawAaDisc(u32, w, h, cx, cy, radius, r, g, b) {
    const reach = radius + 0.6;
    const minX = Math.max(0, Math.floor(cx - reach));
    const maxX = Math.min(w - 1, Math.ceil(cx + reach));
    const minY = Math.max(0, Math.floor(cy - reach));
    const maxY = Math.min(h - 1, Math.ceil(cy + reach));
    for (let y = minY; y <= maxY; y++) {
        const dy = y + 0.5 - cy;
        const rowOff = y * w;
        for (let x = minX; x <= maxX; x++) {
            const dx = x + 0.5 - cx;
            const edge = Math.sqrt(dx * dx + dy * dy) - radius;
            if (edge < 0.5) {
                blendOpaque(u32, rowOff + x, r, g, b, ((edge <= -0.5 ? 1 : 0.5 - edge) * 255 + 0.5) | 0);
            }
        }
    }
}

module.exports = {
    packRgba,
    packRgb,
    packRgbMask,
    withAlpha,
    parseHexRgb,
    mixRgb,
    blendOpaque,
    blendHLine,
    fillColSolid,
    fillColLut,
    buildLinearLut,
    drawAaSegment,
    drawAaDisc,
};
