// Unified Context tab in OpenCode v2 / Anomaly design language:
//   1. Header + full-window ShareBar with 85% auto-compact needle tick
//   2. Compact proportional Map inside a recessed 3px-padded `surface-1` tray
//   3. Compact temporal strip (`Added` dot-masked bars | `Total` cumulative curve | `Cache` hit rate)
//   4. Full granular Ledger (`Session` vs `Setup & rules`), synchronized cross-highlighting + drilldown

const ui = require("@opencode/ui");
const palette = require("./palette");
const sprites = require("./sprites");
const analyze = require("./analyze");
const exporter = require("./export");
const rawModalMod = require("./raw_modal");

const LINE = Object.freeze({ size: 13, weight: "regular", lineHeight: 16, tracking: -0.04 });
const LINE_MED = Object.freeze({ size: 13, weight: "medium", lineHeight: 16, tracking: -0.04 });
const SUB = Object.freeze({ size: 12, weight: "regular", lineHeight: 16, tracking: -0.02 });
const MICRO = Object.freeze({ size: 11, weight: "regular", lineHeight: 14, tracking: 0.02 });
const DIVIDER = Object.freeze({ w: "full", h: 0.5, fill: "border-weak" });
const DIVIDER_STRONG = Object.freeze({ w: "full", h: 0.5, fill: "border-base" });

const SESSION_IDS = ["compaction", "shell", "agents", "codemode", "files", "media", "chat", "reasoning", "notices"];
const SETUP_IDS = ["skills", "cm_catalog", "mcp", "agents_local", "agents_global", "baseline"];

// Canonical Desktop icons from `rune_theme_opencode::icons::ALL` (matching `plugins/details/lists.js` & timeline).
const CAT_ICON = Object.freeze({
    shell: "console",
    agents: "branch-out",
    codemode: "code",
    files: "file-document",
    chat: "speech-bubble",
    reasoning: "brain",
    skills: "graduation-cap",
    cm_catalog: "bullet-list",
    mcp: "mcp",
    agents_local: "folder",
    agents_global: "globe",
    baseline: "sliders",
    media: "photo",
    compaction: "archive",
    notices: "info",
    unattributed: "outline-dots",
});

function compact(arr) {
    const out = [];
    for (let i = 0; i < arr.length; i++) if (arr[i]) out.push(arr[i]);
    return out;
}

function rText(text, w, props) {
    return ui.row({ w, justify: "end", align: "center", shrink: false }, [ui.text(text, props)]);
}

function fmtNum(env, n) {
    return env.I18n.Number(Math.round(n || 0));
}

function inlineDot() {
    return ui.box({ w: 2, h: 2, center: true, shrink: false }, [
        ui.box({ w: 2, h: 2, radius: 1, fill: "icon-weak" }),
    ]);
}

function modeBtn(view, key, label, active, onPress) {
    return ui.row(
        {
            key,
            role: "button",
            h: 18,
            px: 4,
            align: "center",
            radius: 3,
            opacity: active ? 0.92 : 0.48,
            hover: "surface-hover",
            hoverTransition: 0.18,
            label,
            onPress: view.Handler(onPress),
        },
        [
            ui.text(label, {
                size: 11,
                weight: active ? "medium" : "regular",
                lineHeight: 14,
                color: active ? "text-muted" : "text-faint",
                noWrap: true,
            }),
        ]
    );
}

// Stealthy bare whisper hint beside row labels (no pill box, no loud badge color).
function subtleHint(text) {
    return ui.text(text, {
        size: 11,
        weight: "regular",
        lineHeight: 16,
        tracking: -0.02,
        tabular: true,
        color: "text-faint",
        opacity: 0.72,
        noWrap: true,
    });
}

const SMALL_KEY = "__small";
const HOVER_LEAVE_MS = 115;

function cancelHoverLeave(env) {
    if (env.state.hoverTimer != null) {
        clearTimeout(env.state.hoverTimer);
        env.state.hoverTimer = null;
    }
}

function setHover(env, catId, ev) {
    if (ev && ev.entered) {
        cancelHoverLeave(env);
        if (env.state.hoveredCat !== catId) {
            env.state.hoveredCat = catId;
            bump(env);
        }
        return;
    }
    if (env.state.hoveredCat === catId) {
        cancelHoverLeave(env);
        const leaving = catId;
        env.state.hoverTimer = setTimeout(() => {
            env.state.hoverTimer = null;
            if (env.state.hoveredCat === leaving) {
                env.state.hoveredCat = null;
                bump(env);
            }
        }, HOVER_LEAVE_MS);
    }
}

function toggleSelect(env, catId) {
    cancelHoverLeave(env);
    env.state.selectedCat = env.state.selectedCat === catId ? null : catId;
    bump(env);
}

// Small buckets that fold into the `Setup` / `Other` tile so hover/click stays bidirectional.
function computeSmallSet(snap) {
    const denom = Math.max(1, snap.measured);
    const set = new Set();
    for (const b of snap.buckets) {
        if (b.displayTok > 0 && b.displayTok / denom < 0.018) set.add(b.id);
    }
    return set;
}

function focusMatches(focus, catId, smallSet) {
    if (!focus) return false;
    return focus === SMALL_KEY ? smallSet.has(catId) : focus === catId;
}

function newState() {
    return {
        selectedCat: null,
        hoveredCat: null,
        hoverTimer: null,
        timeMode: "added", // "added" | "total" | "cache"
        showAllCats: Object.create(null),
        rawOpening: 0,
        rawModal: null,
        rev: 0,
        export: { kind: "idle" },
        db: Object.create(null),
        cache: sprites.newCache(),
        lastLoaded: Object.create(null),
        lastSid: "",
    };
}

// Double-buffered image display: registers Dep.Image on `wantedId` so redraw fires when
// off-thread decode lands while keeping the previous loaded frame visible (zero flash).
function readyImage(env, slot, wantedId) {
    if (wantedId) {
        const st = env.Images.State(wantedId);
        if (st && st.status === "loaded") {
            env.state.lastLoaded[slot] = wantedId;
            return wantedId;
        }
    }
    const prev = env.state.lastLoaded[slot];
    if (prev) {
        const pst = env.Images.State(prev);
        if (pst && pst.status === "loaded") return prev;
        delete env.state.lastLoaded[slot];
    }
    return null;
}

function bump(env) {
    env.state.rev += 1;
    env.refresh();
}

// Squarified binary treemap (`Bruls-Huizing-van Wijk`).
function layoutTreemap(items, x0, y0, w0, h0) {
    const out = [];
    const list = items.filter((it) => it.value > 0).sort((a, b) => b.value - a.value);
    const total = list.reduce((acc, it) => acc + it.value, 0);
    if (list.length === 0 || total <= 0 || w0 <= 0 || h0 <= 0) return out;

    function worstAspect(row, rowSum, side, remSum, remArea) {
        if (rowSum <= 0 || side <= 0 || remSum <= 0 || remArea <= 0) return Infinity;
        const thickness = ((rowSum / remSum) * remArea) / side;
        if (thickness <= 0) return Infinity;
        let worst = 0;
        for (const it of row) {
            const len = ((it.value / remSum) * remArea) / thickness;
            const r = len > thickness ? len / thickness : thickness / Math.max(0.0001, len);
            if (r > worst) worst = r;
        }
        return worst;
    }

    let x = x0, y = y0, w = w0, h = h0, remSum = total, idx = 0;
    while (idx < list.length) {
        const horiz = w >= h;
        const side = horiz ? h : w;
        const remArea = w * h;
        const row = [list[idx]];
        let rowSum = list[idx++].value;
        while (idx < list.length) {
            const cand = list[idx];
            const curW = worstAspect(row, rowSum, side, remSum, remArea);
            row.push(cand);
            if (worstAspect(row, rowSum + cand.value, side, remSum, remArea) <= curW) { rowSum += cand.value; idx++; }
            else { row.pop(); break; }
        }
        const frac = Math.max(0, Math.min(1, rowSum / Math.max(1e-9, remSum)));
        if (horiz) {
            const stripW = w * frac;
            let cy = y;
            for (const it of row) {
                const ih = h * (it.value / Math.max(1e-9, rowSum));
                out.push({ item: it, x, y: cy, w: stripW, h: ih });
                cy += ih;
            }
            x += stripW; w = Math.max(0, w - stripW);
        } else {
            const stripH = h * frac;
            let cx = x;
            for (const it of row) {
                const iw = w * (it.value / Math.max(1e-9, rowSum));
                out.push({ item: it, x: cx, y, w: iw, h: stripH });
                cx += iw;
            }
            y += stripH; h = Math.max(0, h - stripH);
        }
        remSum -= rowSum;
    }
    return out;
}

const rawModal = rawModalMod.create({ CAT_ICON, SUB, rText, compact, bump, fmtNum });

// ============================================================================
// COMPACT PROPORTIONAL MAP
// ============================================================================
function buildMap(env, view, pal, snap, innerW, smallSet) {
    const sel = env.state.selectedCat;
    const hov = env.state.hoveredCat;
    const focus = hov || sel;
    const mapDenom = Math.max(1, snap.measured);

    const knownItems = [];
    let unattrTok = 0;
    let smallSum = 0;
    let smallAllSetup = true;
    for (const b of snap.buckets) {
        if (b.displayTok <= 0) continue;
        if (b.displayTok / mapDenom < 0.018) { smallSum += b.displayTok; if (!SETUP_IDS.includes(b.id)) smallAllSetup = false; continue; }
        knownItems.push({
            id: `c-${b.id}`,
            cat: b.id,
            label: analyze.bucketLabel(b, palette.cat(pal, b.id).short, snap.media),
            value: b.displayTok,
            share: b.shareUsed,
            kind: b.items.length > 0 ? "cat" : "leaf",
        });
    }
    if (smallSum > 0 && smallSum / mapDenom >= 0.008) {
        knownItems.push({
            id: "c-small",
            cat: SMALL_KEY,
            label: smallAllSetup ? "Setup" : "Other",
            value: smallSum,
            share: smallSum / mapDenom,
            kind: "small",
        });
    }
    if (snap.unattributedTok > 0 && snap.unattributedTok / mapDenom >= 0.015) {
        unattrTok = snap.unattributedTok;
    }

    const trayPad = 3;
    const mapW = Math.max(196, innerW - trayPad * 2 - 1);
    const mapH = innerW >= 500 ? 96 : 88;
    const knownSum = knownItems.reduce((a, it) => a + it.value, 0);
    const grandSum = Math.max(1, knownSum + unattrTok);
    const unattrW = unattrTok > 0 ? mapW * (unattrTok / grandSum) : 0;
    const knownW = Math.max(0, mapW - unattrW);

    const rects = layoutTreemap(knownItems, 0, 0, knownW, mapH);
    if (unattrW > 2) {
        rects.push({
            item: { id: "c-other", cat: "unattributed", label: "Unattributed", value: unattrTok, share: unattrTok / mapDenom, kind: "other" },
            x: knownW,
            y: 0,
            w: unattrW,
            h: mapH,
        });
    }

    const tiles = rects.map((r) => {
        // Outer hitbox spans the exact edge-to-edge cell (zero gap between hover zones).
        const hx = Math.round(r.x);
        const hy = Math.round(r.y);
        const isRightEdge = r.x + r.w >= mapW - 0.5;
        const isBottomEdge = r.y + r.h >= mapH - 0.5;
        const hw = Math.max(2, (isRightEdge ? mapW : Math.round(r.x + r.w)) - hx);
        const hh = Math.max(2, (isBottomEdge ? mapH : Math.round(r.y + r.h)) - hy);
        const pad = 1; // crisp 2px visual tray moat between adjacent cards
        const rw = Math.max(2, hw - pad * 2);
        const rh = Math.max(2, hh - pad * 2);
        const isSmall = r.item.kind === "small";
        const isOther = r.item.kind === "other";
        const styleCat = isSmall ? "baseline" : r.item.cat;
        const st = palette.cat(pal, styleCat);
        const isPinned = sel != null && (isSmall ? (sel === SMALL_KEY || smallSet.has(sel)) : sel === r.item.cat);
        const isFocused = focus != null && (isSmall ? (focus === SMALL_KEY || smallSet.has(focus)) : focus === r.item.cat);
        const isDim = focus != null && !isFocused;

        let bgImg = null;
        let bgFit = "cover";
        if (isOther) { bgImg = readyImage(env, "shared-hatch", sprites.hatchSvg(env.Images, env.state.cache, pal)); }
        else if (rw >= 12 && rh >= 12) { bgImg = readyImage(env, "shared-sheen", sprites.sheenSvg(env.Images, env.state.cache, pal)); bgFit = "fill"; }

        const dispLabel = r.item.label;
        const needW = Math.ceil((dispLabel || "").length * 7.2) + 34;
        const showName = rw >= needW && rh >= 24;
        const showVal = rw >= 48 && rh >= 42;
        const tall = rw >= 90 && rh >= 56;
        const actionHint = isPinned ? " \u00b7 click again for all" : " \u00b7 click to filter";
        const iconName = CAT_ICON[styleCat] || "file-document";
        const iconColor = isOther ? "text-muted" : st.iconHex;
        const tileRad = Math.max(2, Math.min(4, Math.floor(Math.min(rw, rh) * 0.45)));
        const bw = isPinned ? 1 : isFocused ? 0.75 : 0.5;

        const innerCard = ui.frame(
            {
                w: "full",
                h: "full",
                radius: tileRad,
                clip: true,
                fill: st.fillHex,
                border: isFocused ? "border-strong" : "border-base",
                borderWidth: bw,
                opacity: isDim ? (hov ? 0.62 : 0.42) : 1,
                hover: "surface-hover",
                press: "surface-press",
                hoverTransition: 0.18,
            },
            compact([
                bgImg && ui.image({
                    image: bgImg,
                    fit: bgFit,
                    radius: Math.max(1, tileRad - bw),
                    pin: { left: bw, top: bw, right: bw, bottom: bw },
                }),
                !showName && rw >= 22 && rh >= 22 && (
                    rw >= 46 && rh >= 58
                        ? ui.col({ pin: { left: 7, top: 7, right: 6, bottom: 7 }, justify: "between" }, [
                            ui.icon(iconName, { size: 13, color: iconColor }),
                            ui.text(analyze.fmtPct(r.item.share), {
                                size: 12,
                                weight: "medium",
                                lineHeight: 14,
                                tracking: -0.03,
                                tabular: true,
                                color: isOther ? "text-muted" : "text-chrome",
                                noWrap: true,
                            }),
                        ])
                        : ui.box({ pin: { left: 0, top: 0, right: 0, bottom: 0 }, center: true }, [
                            ui.icon(iconName, { size: 14, color: iconColor }),
                        ])
                ),
                showName && ui.col(
                    {
                        pin: { left: tall ? 9 : 6, top: tall ? 7 : 5, right: tall ? 8 : 5, bottom: tall ? 7 : 4 },
                        justify: tall ? "between" : "start",
                        gap: 1,
                    },
                    compact([
                        ui.row({ gap: 5, align: "center", w: "full" }, [
                            ui.icon(iconName, { size: 12, color: iconColor }),
                            ui.text(dispLabel, {
                                size: 11,
                                weight: "medium",
                                lineHeight: 14,
                                tracking: -0.02,
                                color: "text-chrome",
                                truncate: true,
                                shrink: true,
                                minW: 0,
                            }),
                        ]),
                        showVal && ui.row({ gap: 5, align: "end" }, compact([
                            ui.text(analyze.fmtPct(r.item.share), {
                                size: tall ? 14 : 11,
                                weight: tall ? "medium" : "regular",
                                lineHeight: tall ? 16 : 13,
                                tracking: -0.03,
                                tabular: true,
                                color: tall ? "text-chrome" : "text-muted",
                                noWrap: true,
                            }),
                            tall && ui.text(analyze.fmtTok(r.item.value), {
                                size: 10,
                                lineHeight: 14,
                                tabular: true,
                                color: "text-faint",
                                noWrap: true,
                            }),
                        ])),
                    ])
                ),
            ])
        );

        return ui.box(
            {
                key: `um-${r.item.id}`,
                role: "button",
                label: r.item.label,
                pin: { left: hx, top: hy },
                w: hw,
                h: hh,
                pad,
                help: `${r.item.label} \u00b7 ${analyze.fmtTok(r.item.value)} (${analyze.fmtPct(r.item.share)})${actionHint}`,
                onHover: view.Handler((ev) => setHover(env, r.item.cat, ev)),
                onPress: view.Handler(() => toggleSelect(env, r.item.cat)),
            },
            [innerCard]
        );
    });

    return ui.col({ key: "sec-map", w: "full", gap: 4 }, [
        ui.row({ w: "full", h: 20, align: "center" }, [
            ui.text("Used context", { ...SUB, color: "text-muted", noWrap: true }),
        ]),
        ui.box(
            { w: "full", pad: trayPad, radius: 7, fill: "surface-1", border: "border-weak", borderWidth: 0.5, clip: true },
            [ui.frame({ key: "um-frame", w: mapW, h: mapH }, tiles)]
        ),
    ]);
}

// ============================================================================
// COMPACT TEMPORAL STRIP (`Added` | `Total` | `Cache`)
// ============================================================================
function forEachBin(cols, n, fn) {
    for (let b = 0; b < cols; b++) {
        const s0 = Math.floor((b / cols) * n);
        const s1 = Math.min(n, Math.max(s0 + 1, Math.floor(((b + 1) / cols) * n)));
        fn(b, s0, s1);
    }
}

function buildBarPlot(key, sharedDot, chartH, padT, padB, n, barNodes) {
    return ui.frame({ key, w: "full", h: chartH, shrink: false, clip: true }, compact([
        sharedDot && ui.image({ image: sharedDot, fit: "cover", opacity: 0.72, pin: { left: 0, top: 0, right: 0, bottom: 0 } }),
        n > 0 && ui.row({ pin: { left: 0, right: 0, top: padT, bottom: padB }, gap: 2, align: "end" }, barNodes),
    ]));
}

function barCell(key, h, fill, opacity) {
    return ui.box(
        { key, grow: 1, minW: 1, maxW: 28, h, radius: 1, fill: "surface-1", clip: true },
        [ui.box({ w: "full", h: "full", radius: 1, fill, opacity })]
    );
}

function buildTemporal(env, view, pal, snap, innerW, smallSet) {
    const steps = snap.steps || [];
    const mode = env.state.timeMode;
    const chartH = 44;
    const focusKey = env.state.hoveredCat || env.state.selectedCat;
    const n = steps.length;
    const maxCols = innerW >= 520 ? 48 : innerW >= 380 ? 36 : 26;
    const cols = Math.max(1, Math.min(maxCols, n));

    const firstIdx = n > 0 ? (steps[0].index || 1) : 1;
    const lastIdx = n > 0 ? (steps[n - 1].index || n) : 0;
    let leftText = n > 0 ? `#${firstIdx} \u00b7 ${analyze.fmtTok(steps[0].prompt)}` : "";
    let midText = "";
    let rightText = n > 0 ? `#${lastIdx} \u00b7 ${analyze.fmtTok(steps[n - 1].prompt)}` : "";

    const sharedDot = readyImage(env, "shared-dot", sprites.dotMatrixSvg(env.Images, env.state.cache, pal));
    const padT = 3, padB = 1;
    const innerH = chartH - padT - padB;
    let plotNode;

    if (mode === "added") {
        const colTotals = new Array(cols).fill(0);
        const colCats = new Array(cols).fill("codemode");
        const colHasFocus = new Array(cols).fill(false);
        let peak = 1, peakIdx = 0;

        if (n > 0) {
            forEachBin(cols, n, (b, s0, s1) => {
                const catSum = Object.create(null);
                let sumPos = 0;
                for (let i = s0; i < s1; i++) {
                    const st = steps[i];
                    const isTrueStart = i === 0 && (st.index === 1 || st.index === undefined);
                    const add = Math.max(0, (isTrueStart ? st.prompt : st.delta) || 0);
                    sumPos += add;
                    const c = isTrueStart ? "baseline" : st.primaryCat || "codemode";
                    catSum[c] = (catSum[c] || 0) + (add || 1);
                    if (focusKey && focusMatches(focusKey, c, smallSet)) colHasFocus[b] = true;
                    if (focusKey && Array.isArray(st.items)) {
                        for (let j = 0; j < st.items.length; j++) {
                            if (st.items[j] && focusMatches(focusKey, st.items[j].cat, smallSet)) { colHasFocus[b] = true; break; }
                        }
                    }
                }
                colTotals[b] = sumPos;
                let bestC = "codemode", bestV = -1;
                for (const k of Object.keys(catSum)) if (catSum[k] > bestV) { bestV = catSum[k]; bestC = k; }
                colCats[b] = bestC;
            });
            let restPeak = 0, restIdx = 0;
            for (let b = cols >= 4 ? 1 : 0; b < cols; b++) {
                if (colTotals[b] > restPeak) { restPeak = colTotals[b]; restIdx = b; }
            }
            if (restPeak > 0) { peak = restPeak; peakIdx = restIdx; }
            else { peak = Math.max(1, colTotals[0]); peakIdx = 0; }
        }

        midText = n > 1 ? `peak +${analyze.fmtTok(peak)}` : "";
        const barNodes = [];
        for (let b = 0; b < cols; b++) {
            const tot = colTotals[b];
            if (tot <= 0) {
                barNodes.push(ui.box({ key: `tb-${b}`, grow: 1, minW: 1, h: 1, fill: "surface-3" }));
                continue;
            }
            const bh = Math.max(3, Math.min(innerH, Math.round((tot / peak) * innerH)));
            const catId = colCats[b];
            const isPeak = b === peakIdx && focusKey == null;
            const hi = focusKey != null && (colHasFocus[b] || focusMatches(focusKey, catId, smallSet));
            const dim = focusKey != null && !hi;
            barNodes.push(barCell(`tb-${b}`, bh, hi ? "surface-inverse" : palette.cat(pal, catId).dotHex, dim ? 0.30 : hi || isPeak ? 0.96 : 0.80));
        }
        plotNode = buildBarPlot("ut-bars", sharedDot, chartH, padT, padB, n, barNodes);
    } else if (mode === "cache") {
        leftText = "0\u2013100%";
        midText = snap.cacheMissCount > 0 ? `${snap.sessCachePctText} \u00b7 ${snap.cacheMissCount} misses` : snap.sessCachePctText;
        rightText = `last ${snap.cachePct}%`;
        const barNodes = [];
        forEachBin(cols, n, (b, s0, s1) => {
            let sumRead = 0, sumPrompt = 0, hadMiss = false;
            for (let i = s0; i < s1; i++) {
                const st = steps[i];
                sumRead += st.cacheRead || 0;
                sumPrompt += st.prompt || 0;
                if (i > 0 && st.prompt > 0 && (st.cacheRead || 0) / st.prompt < 0.5) hadMiss = true;
            }
            const pct = sumPrompt > 0 ? Math.max(0, Math.min(1, sumRead / sumPrompt)) : 0;
            if (pct <= 0.01) {
                barNodes.push(ui.box({ key: `cb-${b}`, grow: 1, minW: 1, maxW: 28, h: 2, radius: 0.75, fill: b === 0 ? "surface-3" : "status-warning", opacity: b === 0 ? 0.7 : 0.85 }));
            } else {
                const isMiss = hadMiss && pct < 0.65;
                barNodes.push(barCell(`cb-${b}`, Math.max(3, Math.round(pct * innerH)), isMiss ? "status-warning" : "text-muted", isMiss ? 0.82 : pct >= 0.9 ? 0.85 : 0.62));
            }
        });
        plotNode = buildBarPlot("ut-cache", sharedDot, chartH, padT, padB, n, barNodes);
    } else {
        const wanted = sprites.totalCurveSvg(env.Images, env.state.cache, pal, steps, snap.limit, snap.compactionTrigger, snap.sig);
        const shown = readyImage(env, "time-total", wanted);
        midText = snap.compactionTrigger ? `compact ${analyze.fmtTok(snap.compactionTrigger)}` : "";
        plotNode = ui.frame({ key: "ut-total", w: "full", h: chartH, shrink: false, clip: true }, compact([
            sharedDot && ui.image({ image: sharedDot, fit: "cover", opacity: 0.5, pin: { left: 0, top: 0, right: 0, bottom: 0 } }),
            shown && ui.image({ image: shown, fit: "fill", pin: { left: 0, top: 0, right: 0, bottom: 0 } }),
        ]));
    }

    const title = mode === "added" ? "Added over time" : mode === "total" ? "Cumulative growth" : "Cache hit rate";
    return ui.col({ key: "sec-time", w: "full", gap: 4 }, [
        ui.row({ w: "full", h: 20, align: "center", justify: "between" }, [
            ui.text(title, { ...SUB, color: "text-muted" }),
            ui.row({ gap: 2 }, [
                modeBtn(view, "ut-a", "Added", mode === "added", () => { env.state.timeMode = "added"; bump(env); }),
                modeBtn(view, "ut-t", "Total", mode === "total", () => { env.state.timeMode = "total"; bump(env); }),
                modeBtn(view, "ut-c", "Cache", mode === "cache", () => { env.state.timeMode = "cache"; bump(env); }),
            ]),
        ]),
        ui.col(
            { w: "full", px: 10, pt: 8, pb: 5, gap: 4, radius: 6, fill: "surface-1", border: "border-weak", borderWidth: 0.5, clip: true },
            [
                plotNode,
                ui.row({ w: "full", align: "center", justify: "between" }, [
                    ui.text(leftText, { size: 10, tabular: true, color: "text-faint" }),
                    ui.text(midText, { size: 10, tabular: true, color: "text-faint" }),
                    ui.text(rightText, { size: 10, tabular: true, color: "text-muted" }),
                ]),
            ]
        ),
    ]);
}

// ============================================================================
// GRANULAR LEDGER (`Session` + `Setup & rules` with inline drilldown)
// ============================================================================
function buildLedgerCard(env, view, pal, snap, buckets, innerW, includeFooterRows, smallSet) {
    const denom = snap.measured > 0 ? snap.measured : Math.max(1, snap.estTotal);
    const suppressed = snap.reconcile.kind === "mismatch";
    const wide = innerW >= 420;
    const barW = Math.max(44, Math.min(116, Math.round(innerW * (wide ? 0.22 : 0.16))));
    const rows = [];

    const hasOtherRow = includeFooterRows && snap.reconcile.kind === "under" && snap.unattributedTok >= Math.max(400, denom * 0.015);
    const hasMediaBucket = snap.buckets.some((b) => b.id === "media" && b.estTok > 0);
    const hasMediaRow = includeFooterRows && snap.media.count > 0 && !hasMediaBucket;

    for (let bi = 0; bi < buckets.length; bi++) {
        const b = buckets[bi];
        const isFirstRow = bi === 0;
        const hasTopLine = rows.length > 0;
        const st = palette.cat(pal, b.id);
        const isSel = env.state.selectedCat === b.id;
        const isSelGroup = env.state.selectedCat === SMALL_KEY && smallSet.has(b.id);
        const focus = env.state.hoveredCat || env.state.selectedCat;
        const isFocus = focusMatches(focus, b.id, smallSet);
        const isDim = focus != null && !isFocus;

        const ratio = suppressed ? 0 : Math.max(0, Math.min(1, b.displayTok / Math.max(1, denom)));
        const fw = Math.round(ratio * barW);
        const canOpen = b.items && b.items.length > 0;
        const isLastRow = bi === buckets.length - 1 && !hasOtherRow && !hasMediaRow && !(isSel && canOpen);
        const rowCorners = isFirstRow && isLastRow ? [5.5, 5.5, 5.5, 5.5] : isFirstRow ? [5.5, 5.5, 0, 0] : isLastRow ? [0, 0, 5.5, 5.5] : undefined;

        let hint = null;
        if (wide) {
            if (b.id === "codemode" && (b.inTok || 0) + (b.outTok || 0) > 0) {
                const inP = Math.round(((b.inTok || 0) / ((b.inTok || 0) + (b.outTok || 0))) * 100);
                hint = subtleHint(`${inP}% in`);
            } else if (b.id === "media" && snap.media.count > 0) {
                hint = subtleHint(`${snap.media.count}${snap.media.bytes > 0 ? ` \u00b7 ${analyze.fmtBytes(snap.media.bytes)}` : ""}`);
            }
        }

        const label = analyze.bucketLabel(b, st.label, snap.media);
        rows.push(
            ui.frame(
                {
                    key: `ul-${b.id}`,
                    role: canOpen ? "button" : undefined,
                    w: "full",
                    h: 28,
                    corners: rowCorners,
                    fill: isSel || isSelGroup ? "surface-1" : isFocus ? "surface-hover" : undefined,
                    hover: canOpen ? "surface-hover" : undefined,
                    press: canOpen ? "surface-press" : undefined,
                    hoverTransition: 0.18,
                    label,
                    onHover: view.Handler((ev) => setHover(env, b.id, ev)),
                    onPress: canOpen ? view.Handler(() => toggleSelect(env, b.id)) : undefined,
                },
                compact([
                    hasTopLine && ui.box({ pin: { left: 0, right: 0, top: 0 }, h: 0.5, fill: "border-weak" }),
                    ui.row(
                        {
                            pin: { left: 0, right: 0, top: 0, bottom: 0 },
                            px: 12,
                            gap: 8,
                            align: "center",
                            opacity: isDim ? (env.state.hoveredCat ? 0.70 : 0.54) : 1,
                        },
                        compact([
                            ui.icon(CAT_ICON[b.id] || "file-document", { size: 13, color: isFocus ? "text-chrome" : st.iconHex }),
                            ui.text(label, {
                                ...(isSel || isSelGroup ? LINE_MED : LINE),
                                color: "text-chrome",
                                truncate: true,
                                shrink: true,
                                minW: 0,
                                grow: 1,
                            }),
                            hint,
                            !suppressed && ui.box(
                                { w: barW, h: 3, radius: 1.5, fill: "surface-3", shrink: false, clip: true },
                                fw > 0 ? [ui.box({ w: Math.max(2, fw), h: 3, fill: isFocus ? "surface-inverse" : st.dotHex })] : []
                            ),
                            rText(analyze.fmtTok(snap.measured > 0 && !suppressed ? b.displayTok : b.estTok), 42, { ...LINE_MED, tabular: true, color: "text-chrome", noWrap: true }),
                            rText(suppressed ? "\u2014" : analyze.fmtPct(b.shareUsed), 36, { ...MICRO, tabular: true, color: "text-faint", noWrap: true }),
                        ])
                    ),
                ])
            )
        );

        if (isSel && canOpen) {
            const expLast = bi === buckets.length - 1 && !hasOtherRow && !hasMediaRow;
            const list = b.items;
            const showAll = env.state.showAllCats[b.id] === true;
            const visible = showAll ? list : list.slice(0, 8);
            const extraCount = Math.max(0, list.length - visible.length);
            const subNodes = visible.map((it, idx) => {
                const clickable = !!it.ref;
                return ui.row(
                    {
                        key: `ulxi-${b.id}-${idx}`,
                        role: clickable ? "button" : undefined,
                        label: clickable ? `Inspect ${it.label}` : undefined,
                        w: "full",
                        h: 25,
                        pl: 33,
                        pr: 12,
                        gap: 8,
                        align: "center",
                        hover: clickable ? "surface-hover" : undefined,
                        press: clickable ? "surface-press" : undefined,
                        hoverTransition: 0.14,
                        hoverGroup: clickable,
                        onPress: clickable ? view.Handler(() => rawModal.openRawModal(env, snap.sid, it)) : undefined,
                    },
                    compact([
                        ui.text(it.label, {
                            ...SUB,
                            color: "text-chrome",
                            truncate: true,
                            shrink: true,
                            minW: 0,
                            grow: 1,
                        }),
                        clickable && ui.icon("chevron-right", { size: 12, color: "icon-weak", revealOnHover: true }),
                        rText(analyze.fmtTok(it.tokens), 42, {
                            ...MICRO,
                            tabular: true,
                            color: "text-muted",
                            noWrap: true,
                        }),
                    ])
                );
            });
            const subFooter = (key, text, color, onPress, label) => ui.row(
                { key, role: "button", label, w: "full", h: 24, pl: 33, pr: 12, align: "center", hover: "surface-hover", press: "surface-press", hoverTransition: 0.14, onPress: view.Handler(onPress) },
                [ui.text(text, { ...MICRO, tabular: true, color })]
            );
            if (extraCount > 0) {
                subNodes.push(subFooter(`ulxm-${b.id}`, `Show ${extraCount} more`, "text-faint", () => { env.state.showAllCats[b.id] = true; bump(env); }));
            }
            if (b.count > b.items.length && b.items.length > 0) {
                subNodes.push(subFooter(`ulxr-${b.id}`, `Largest ${b.items.length} of ${b.count} \u00b7 View all in Raw`, "text-weak", () => rawModal.openRawModal(env, snap.sid), `View all ${b.count} in Raw`));
            }
            rows.push(
                ui.col(
                    { key: `ulx-${b.id}`, w: "full", py: 3, fill: "surface-1", corners: expLast ? [0, 0, 5.5, 5.5] : undefined },
                    subNodes
                )
            );
        }
    }

    if (hasOtherRow) {
        const uRatio = snap.unattributedTok / denom;
        const uW = Math.round(uRatio * barW);
        const hId = readyImage(env, "shared-hatch", sprites.hatchSvg(env.Images, env.state.cache, pal));
        const isSel = env.state.selectedCat === "unattributed";
        const anyFocus = env.state.hoveredCat || env.state.selectedCat;
        if (rows.length > 0) rows.push(ui.box(DIVIDER_STRONG));
        rows.push(
            ui.row(
                {
                    key: "ul-other",
                    role: "button",
                    w: "full",
                    h: 30,
                    px: 12,
                    gap: 8,
                    align: "center",
                    fill: isSel ? "surface-1" : env.state.hoveredCat === "unattributed" ? "surface-hover" : undefined,
                    hover: "surface-hover",
                    press: "surface-press",
                    hoverTransition: 0.18,
                    opacity: anyFocus && anyFocus !== "unattributed" ? 0.52 : 1,
                    label: "Unattributed",
                    onHover: view.Handler((ev) => setHover(env, "unattributed", ev)),
                    onPress: view.Handler(() => toggleSelect(env, "unattributed")),
                },
                compact([
                    ui.icon(CAT_ICON.unattributed, { size: 13, color: isSel ? "text-chrome" : "text-muted" }),
                    ui.text("Unattributed", { ...LINE, color: "text-muted", shrink: true, minW: 0, grow: 1 }),
                    ui.box(
                        { w: barW, h: 3, radius: 1.5, fill: "surface-3", shrink: false, clip: true },
                        uW > 0 && hId ? [ui.image({ image: hId, w: uW, h: 3, fit: "cover" })] : []
                    ),
                    rText(analyze.fmtTok(snap.unattributedTok), 42, { ...LINE, tabular: true, color: "text-muted", noWrap: true }),
                    rText(analyze.fmtPct(uRatio), 36, { ...MICRO, tabular: true, color: "text-faint", noWrap: true }),
                ])
            )
        );
        if (isSel) {
            const note = "Includes tokenizer variance, unpersisted request-time additions (tool schemas or ephemeral plugin context hooks), and any unmeasured media.";
            rows.push(
                ui.col({ key: "ul-other-x", w: "full", minW: 0, pl: 33, pr: 12, py: 7, fill: "surface-1", corners: !hasMediaRow ? [0, 0, 5.5, 5.5] : undefined }, [
                    ui.text(note, { ...MICRO, color: "text-faint", wrap: true, w: "full", minW: 0, shrink: true }),
                ])
            );
        }
    }

    if (hasMediaRow) {
        const dimTip = snap.media.sampleDims.length > 0 ? ` (${snap.media.sampleDims[0]})` : "";
        rows.push(ui.box(DIVIDER));
        rows.push(
            ui.row(
                { key: "ul-img", w: "full", h: 25, px: 12, gap: 8, align: "center", help: `Image tile tokens are opaque to the client${dimTip}.` },
                [
                    ui.icon(CAT_ICON.media, { size: 13, color: pal.cats.media.iconHex }),
                    ui.text(`${snap.media.count} images`, { ...SUB, color: "text-muted", shrink: true, minW: 0, grow: 1 }),
                    ui.text(`${analyze.fmtBytes(snap.media.bytes)}${wide ? dimTip : ""}`, { ...MICRO, tabular: true, color: "text-faint", noWrap: true }),
                ]
            )
        );
    }

    return ui.col(
        { w: "full", radius: 6, fill: "bg-base", border: "border-base", borderWidth: 0.5, clip: true, pad: 0.5 },
        rows
    );
}

// ============================================================================
// MAIN UNIFIED PANEL
// ============================================================================
function panel(env, view, props) {
    const sid = props.sessionId || "";
    if (env.state.lastSid !== sid) {
        env.state.lastSid = sid;
        cancelHoverLeave(env);
        env.state.selectedCat = null;
        env.state.hoveredCat = null;
        env.state.lastLoaded = Object.create(null);
    }

    const session = env.Sessions.Get(sid);
    const pal = palette.resolve(env.Theme);
    const snap = analyze.load(env, env.state.db, sid, session);

    const width = props.width || 440;
    const padX = width < 380 ? 14 : 20;
    const innerW = Math.max(210, Math.floor(width - padX * 2));
    const exporting = env.state.export.kind === "exporting" && env.state.export.sessionId === sid;

    // 1. HEADER + FULL-WINDOW NEEDLE RAIL
    const pctNum = snap.usagePct != null ? snap.usagePct : 0;
    const heroHelp = snap.limit
        ? `${fmtNum(env, snap.measured)} / ${fmtNum(env, snap.limit)} tokens`
        : `${fmtNum(env, snap.measured)} tokens`;
    const warnTag = snap.overflow ? ui.text("Over limit", { ...MICRO, color: "status-danger-strong", noWrap: true }) : null;

    const railSegs = snap.buckets.filter((b) => b.displayTok > 0).map((b) => ({ cat: b.id, value: b.displayTok }));
    if (snap.unattributedTok > 0) railSegs.push({ cat: "unattributed", value: snap.unattributedTok });
    const railDenom = snap.limit && snap.limit > 0 ? Math.max(snap.limit, snap.measured) : Math.max(1, snap.measured);
    const smallSet = computeSmallSet(snap);
    const focusKey = env.state.hoveredCat || env.state.selectedCat;

    let railNode;
    if (snap.reconcile.kind !== "mismatch" && snap.measured > 0) {
        const safeD = Math.max(1, railDenom);
        const segNodes = [];
        let shownSum = 0;
        for (const seg of railSegs) {
            if (seg.value / safeD < 0.0025) continue;
            shownSum += seg.value;
            const hi = focusMatches(focusKey, seg.cat, smallSet);
            const dim = focusKey != null && !hi;
            segNodes.push(
                ui.box({
                    key: `rs-${seg.cat}`,
                    grow: seg.value,
                    h: 4,
                    radius: 1,
                    fill: seg.cat === "unattributed" ? "surface-3" : hi ? "surface-inverse" : palette.cat(pal, seg.cat).dotHex,
                    opacity: dim ? (env.state.hoveredCat ? 0.36 : 0.28) : hi ? 1 : 0.92,
                })
            );
        }
        const remFree = Math.max(0, safeD - shownSum);
        if (remFree > 0) segNodes.push(ui.spacer({ grow: remFree }));

        const hasNotch = snap.compactionTrigger && snap.compactionTrigger > 0 && snap.compactionTrigger < safeD;
        const notchRatio = hasNotch ? snap.compactionTrigger / safeD : 0;
        railNode = ui.frame(
            {
                key: "u-rail",
                w: "full",
                h: 8,
                shrink: false,
                help: snap.compactionTrigger ? `Tick marks auto-compact trigger (${analyze.fmtTok(snap.compactionTrigger)})` : undefined,
            },
            compact([
                ui.box({ pin: { left: 0, right: 0, top: 2 }, h: 4, radius: 1.5, fill: "surface-2" }),
                ui.row({ pin: { left: 0, right: 0, top: 2 }, h: 4, gap: 1, align: "center" }, segNodes),
                hasNotch && ui.row({ pin: { left: 0, right: 0, top: 0, bottom: 0 }, align: "center" }, [
                    ui.spacer({ grow: notchRatio }),
                    ui.box({ key: "rs-notch", w: 1.5, h: 8, radius: 0.75, fill: "text-faint", opacity: 0.85, shrink: false }),
                    ui.spacer({ grow: Math.max(0.001, 1 - notchRatio) }),
                ]),
            ])
        );
    } else {
        railNode = ui.box({ w: "full", h: 4, radius: 1.5, fill: "surface-2", shrink: false });
    }

    const showCache = snap.measured > 0 && (snap.cacheStepCount > 1 || snap.cacheRead > 0);
    const cacheLow = snap.cacheStepCount >= 3 && snap.sessCachePct < 50;
    const writeNote = snap.sessCacheWrite > 0 ? ` \u00b7 ${analyze.fmtTok(snap.sessCacheWrite)} write` : "";
    const scopeLbl = snap.compacted ? "since compaction" : "full session";
    const stepLbl = `${snap.cacheStepCount} ${snap.cacheStepCount === 1 ? "request" : "requests"}`;
    const missBit = snap.cacheMissCount > 0 ? ` \u00b7 ${snap.cacheMissCount} ${snap.cacheMissCount === 1 ? "miss" : "misses"} (<50%)` : "";
    const cacheHelp = `Share of input tokens served from cache (${scopeLbl} \u00b7 ${stepLbl})\n${fmtNum(env, snap.sessCacheRead)} read \u00b7 ${fmtNum(env, snap.sessCacheIn)} fresh${writeNote}\nLast request: ${snap.cachePct}%${missBit}`;
    const cacheActive = env.state.timeMode === "cache";

    const hGap = (w) => ui.box({ w, h: 1, shrink: false });
    const inlineCache = showCache && innerW >= 380;
    const stackCache = showCache && !inlineCache;
    const tokLabel = snap.limit
        ? (innerW < 270 ? analyze.fmtTok(snap.measured) : `${analyze.fmtTok(snap.measured)} / ${analyze.fmtTok(snap.limit)}`)
        : "";
    const cacheBtn = (compactRow) => ui.row(
        {
            key: "u-cache-btn",
            role: "button",
            h: compactRow ? 18 : 22,
            px: compactRow ? 0 : 5,
            radius: 4,
            align: "center",
            opacity: cacheActive ? 1 : 0.78,
            hover: "surface-hover",
            hoverTransition: 0.18,
            label: `Cache hit ${snap.sessCachePctText}`,
            help: cacheHelp,
            onPress: view.Handler(() => {
                env.state.timeMode = cacheActive ? "added" : "cache";
                bump(env);
            }),
        },
        [
            ui.text(`Cache hit ${snap.sessCachePctText}`, {
                ...(compactRow ? MICRO : LINE),
                tabular: true,
                color: cacheLow ? "status-warning" : cacheActive ? "text-chrome" : "text-faint",
                noWrap: true,
            }),
        ]
    );

    const header = ui.col({ key: "u-head", w: "full", gap: stackCache ? 6 : 8 }, compact([
        ui.row({ w: "full", align: "center", justify: "between", gap: 8 }, [
            ui.row({ align: "center", gap: 0, help: heroHelp, shrink: true, minW: 0 }, compact([
                ui.progressCircle({ appearance: "indicator", size: 16, strokeWidth: 2, percentage: pctNum, overlay: "surface-press" }),
                hGap(7),
                ui.text(snap.usagePct != null ? `${snap.usagePct}%` : analyze.fmtTok(snap.measured), {
                    size: 16,
                    weight: "medium",
                    lineHeight: 20,
                    tracking: -0.04,
                    tabular: true,
                    color: "text-chrome",
                    noWrap: true,
                }),
                tokLabel && hGap(7),
                tokLabel && inlineDot(),
                tokLabel && hGap(7),
                tokLabel && ui.text(tokLabel, { ...LINE, tabular: true, color: "text-muted", noWrap: true }),
                inlineCache && hGap(7),
                inlineCache && inlineDot(),
                inlineCache && hGap(2), // 2px box + 5px button left pad = 7px matching left of dot
                inlineCache && cacheBtn(false),
                inlineCache && warnTag && hGap(4),
                inlineCache && warnTag,
            ])),
            ui.row({ gap: 2, align: "center", shrink: false }, [
                ui.row(
                    {
                        key: "ctx-raw-toggle",
                        role: "button",
                        h: 24,
                        px: 7,
                        center: true,
                        radius: 4,
                        fill: env.state.rawModal ? "surface-2" : undefined,
                        hover: "surface-hover",
                        hoverTransition: 0.18,
                        onPress: sid === "" ? undefined : view.Handler(() => rawModal.openRawModal(env, sid)),
                    },
                    [ui.text("Raw", { size: 11, color: env.state.rawModal ? "text-chrome" : "text-faint", opacity: env.state.rawOpening ? 0.45 : 1, noWrap: true })]
                ),
                ui.row(
                    {
                        key: "ctx-export",
                        role: "button",
                        h: 24,
                        w: 24,
                        center: true,
                        radius: 4,
                        opacity: exporting || sid === "" ? 0.45 : 1,
                        hover: "surface-hover",
                        hoverTransition: 0.18,
                        label: "Export session JSON",
                        help: "Export session JSON",
                        onPress: exporting || sid === "" ? undefined : view.Handler(() => exporter.startExport(env, sid, bump)),
                    },
                    [ui.icon("download", { size: 13, color: "icon-weak" })]
                ),
            ]),
        ]),
        railNode,
        stackCache && ui.row({ w: "full", align: "center", justify: "between", gap: 6 }, compact([cacheBtn(true), warnTag])),
    ]));

    // 2. LOADING / ERROR / EMPTY / CONTENT
    const body = [];
    const statusCard = (key, py, gap, children) => ui.col(
        { key, w: "full", py, px: 16, center: true, gap, radius: 6, fill: "bg-base", border: "border-base", borderWidth: 0.5 },
        children
    );
    if (snap.source === "loading") {
        body.push(statusCard("u-loading", 32, 6, [
            ui.text("Reading active context\u2026", { ...SUB, color: "text-muted" }),
        ]));
    } else if (snap.source === "error") {
        body.push(statusCard("u-error", 28, 8, compact([
            ui.text("Could not load breakdown", { ...LINE_MED, color: "text-chrome" }),
            snap.note && ui.text(snap.note, { ...MICRO, color: "text-faint", wrap: true, w: "full", minW: 0, shrink: true }),
            ui.row(
                { role: "button", h: 24, px: 10, center: true, radius: 4, fill: "surface-2", hover: "surface-hover", label: "Retry", onPress: view.Handler(() => { delete env.state.db[sid]; bump(env); }) },
                [ui.text("Retry", { ...MICRO, color: "text-chrome" })]
            ),
        ])));
    } else if (snap.reconcile.kind === "no_request" && snap.baseEstTok <= 0) {
        body.push(statusCard(undefined, 32, 4, [
            ui.text("No context yet", { ...LINE_MED, color: "text-chrome" }),
            ui.text("Send a message to see what fills the window.", { ...SUB, color: "text-muted" }),
        ]));
    } else {
        if (snap.reconcile.kind !== "mismatch" && snap.measured > 0) {
            body.push(buildMap(env, view, pal, snap, innerW, smallSet));
        } else if (snap.reconcile.kind === "mismatch") {
            body.push(
                ui.col(
                    { w: "full", minW: 0, px: 12, py: 8, radius: 6, fill: "surface-1", border: "border-base", borderWidth: 0.5 },
                    [ui.text(`Estimates exceed model total by ${snap.reconcile.overPct}%. Showing unscaled counts.`, { ...MICRO, color: "status-warning", wrap: true, w: "full", minW: 0, shrink: true })]
                )
            );
        }

        if (snap.reconcile.kind === "drift") {
            body.push(ui.text(`Breakdown scaled down ${snap.reconcile.overPct}% to match provider prompt total (cross-model tokenizer drift).`, { ...MICRO, color: "text-faint", wrap: true, w: "full", minW: 0, shrink: true }));
        }
        if (snap.steps.length > 0) {
            body.push(buildTemporal(env, view, pal, snap, innerW, smallSet));
        }

        const sessionBuckets = snap.buckets.filter((b) => SESSION_IDS.includes(b.id));
        const setupBuckets = snap.buckets.filter((b) => SETUP_IDS.includes(b.id));
        const useDisp = snap.measured > 0 && snap.reconcile.kind !== "mismatch";
        const ledgerSection = (key, title, list, includeFooter) => {
            const sum = list.reduce((a, b) => a + (useDisp ? b.displayTok : b.estTok), 0);
            body.push(
                ui.col({ key, w: "full", gap: 4 }, [
                    ui.row({ w: "full", h: 20, align: "center", justify: "between" }, [
                        ui.text(title, { ...SUB, color: "text-muted" }),
                        ui.text(analyze.fmtTok(sum), { ...MICRO, tabular: true, color: "text-faint" }),
                    ]),
                    buildLedgerCard(env, view, pal, snap, list, innerW, includeFooter, smallSet),
                ])
            );
        };
        if (sessionBuckets.length > 0) ledgerSection("sec-sess", "Session", sessionBuckets, setupBuckets.length === 0);
        if (setupBuckets.length > 0) ledgerSection("sec-setup", "Setup & rules", setupBuckets, true);
    }

    return ui.col({ key: "context-tab", w: "full", h: "full", pt: props.placement === "mobile" ? 0 : 6 }, [
        ui.col({ key: "context-scroll", w: "full", grow: 1, minH: 0, scrollY: true }, [
            ui.col(
                { key: "session-usage-content", w: "full", px: padX, pt: 10, pb: 18, gap: 9 },
                [header].concat(body)
            ),
        ]),
    ]);
}

module.exports = {
    newState,
    panel,
    rawDialog: rawModal.rawDialog,
    closeRawModal: rawModal.closeRawModal,
};
