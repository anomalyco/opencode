// Compact proportional Map (canonical fluid flex treemap) and Temporal strip (`Added` | `Total` |
// `Cache`) for the unified Context tab. Avoids container-level fractional `opacity` and redundant
// rounded `clip: true` wrappers (only unrounded rectangular tile wrappers/insets set `clip: true`,
// lowering to `clip_soft(0.0)`) so the panel flattens into a single main render pass.

const ui = require("@opencode/ui");
const palette = require("./palette");
const analyze = require("./analyze");
const {
    SUB,
    SETUP_SET,
    CAT_ICON,
    SMALL_KEY,
    compact,
    bump,
    setHover,
    toggleSelect,
} = require("./tab_shared");

function modeBtn(view, key, label, active, onPress) {
    return ui.row(
        {
            key,
            role: "button",
            h: 18,
            px: 4,
            align: "center",
            radius: 3,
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
                opacity: active ? 0.92 : 0.48,
                noWrap: true,
            }),
        ]
    );
}

// Fixed canonical aspect ratio for treemap strip partitioning so dragging never reshuffles tiles.
const CANON_W = 480;
const CANON_H = 96;
const TRAY_PAD = 3;
const TILE_PAD = 1; // crisp 2px visual tray moat between adjacent cards
// Scale normalized split weights (sum = 1.0) so `sum(flex_grow) >= 1.0` despite `f32` rounding
// (avoids CSS Flexbox §9.7.4.c partial free-space distribution when `sum_g < 1.0`).
const FLEX_GROW_SCALE = 100;

// Squarified treemap (`Bruls-Huizing-van Wijk`) returned as a canonical flex split tree
// (`{ kind: "split", dir, weight, children }` / `{ kind: "leaf", weight, item, rx, ry, rw, rh }`)
// with normalized sibling weights summing to 1.0 at every split and coordinates in `[0, 1]`.
function layoutTreemap(items, w0 = CANON_W, h0 = CANON_H) {
    const list = items.filter((it) => it.value > 0).sort((a, b) => b.value - a.value);
    const total = list.reduce((acc, it) => acc + it.value, 0);
    if (list.length === 0 || total <= 0 || w0 <= 0 || h0 <= 0) return null;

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

    const strips = [];
    let x = 0, y = 0, w = w0, h = h0, remSum = total, idx = 0;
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
        if (remSum < rowSum) remSum = rowSum;
        const frac = remSum > 0 ? Math.max(0, Math.min(1, rowSum / remSum)) : 0;
        const leaves = new Array(row.length);
        if (horiz) {
            const stripW = w * frac;
            let cy = y;
            for (let i = 0; i < row.length; i++) {
                const it = row[i];
                const lw = it.value / rowSum;
                const ih = h * lw;
                leaves[i] = { kind: "leaf", weight: lw, item: it, rx: x / w0, ry: cy / h0, rw: stripW / w0, rh: ih / h0 };
                cy += ih;
            }
            x += stripW; w = Math.max(0, w - stripW);
        } else {
            const stripH = h * frac;
            let cx = x;
            for (let i = 0; i < row.length; i++) {
                const it = row[i];
                const lw = it.value / rowSum;
                const iw = w * lw;
                leaves[i] = { kind: "leaf", weight: lw, item: it, rx: cx / w0, ry: y / h0, rw: iw / w0, rh: stripH / h0 };
                cx += iw;
            }
            y += stripH; h = Math.max(0, h - stripH);
        }
        const stripNode = leaves.length === 1
            ? leaves[0]
            : { kind: "split", dir: horiz ? "col" : "row", weight: 1, children: leaves };
        strips.push({ dir: horiz ? "row" : "col", rowSum, node: stripNode });
        remSum -= rowSum;
    }

    // Exact suffix sums prevent subtraction drift when normalizing sibling split weights.
    const suffix = new Array(strips.length);
    let acc = 0;
    for (let i = strips.length - 1; i >= 0; i--) {
        acc += strips[i].rowSum;
        suffix[i] = acc;
    }

    // Flatten consecutive same-direction strips into a single flex container.
    function buildSplit(start, parentWeight) {
        const dir = strips[start].dir;
        let end = start + 1;
        while (end < strips.length && strips[end].dir === dir) end++;
        const groupTotal = suffix[start];
        const children = [];
        for (let i = start; i < end; i++) {
            const node = strips[i].node;
            node.weight = strips[i].rowSum / groupTotal;
            children.push(node);
        }
        if (end < strips.length) {
            children.push(buildSplit(end, suffix[end] / groupTotal));
        }
        if (children.length === 1) {
            children[0].weight = parentWeight;
            return children[0];
        }
        return { kind: "split", dir, weight: parentWeight, children };
    }

    return buildSplit(0, 1);
}

function scaleTreeX(node, scale) {
    if (node.kind === "leaf") {
        node.rx *= scale;
        node.rw *= scale;
        return;
    }
    for (let i = 0; i < node.children.length; i++) scaleTreeX(node.children[i], scale);
}

function decorateTree(node, pal, pfx) {
    node.flexGrow = Math.max(1e-4, node.weight * FLEX_GROW_SCALE);
    if (node.kind === "split") {
        for (let i = 0; i < node.children.length; i++) decorateTree(node.children[i], pal, pfx);
        return node;
    }
    const item = node.item;
    const isSmall = item.kind === "small";
    const isOther = item.kind === "other";
    const styleCat = isSmall ? "baseline" : item.cat;
    const st = palette.cat(pal, styleCat);
    const label = item.label;
    const pctText = `${pfx}${analyze.fmtPct(item.share)}`;
    const tokText = `${pfx}${analyze.fmtTok(item.value)}`;
    node.spec = {
        id: item.id,
        cat: item.cat,
        label,
        isSmall,
        isOther,
        fillHex: st.fillHex,
        fillDimHoverHex: st.fillDimHoverHex,
        fillDimSelHex: st.fillDimSelHex,
        iconName: CAT_ICON[styleCat] || "file-document",
        iconColor: isOther ? "text-muted" : st.iconHex,
        needW: Math.ceil((label || "").length * 7.2) + 34,
        pctText,
        tokText,
        helpBase: `${label} \u00b7 ${tokText} (${pctText})`,
    };
    return node;
}

// ============================================================================
// COMPACT PROPORTIONAL MAP
// ============================================================================
function getMapTree(env, state, snap, pal, localeId) {
    const c = state._mapTreeCache;
    if (c && c.snap === snap && c.palKey === pal.key && c.localeId === localeId) return c;

    const mapDenom = Math.max(1, snap.measured > 0 ? snap.measured : snap.estTotal);
    const knownItems = [];
    let unattrTok = 0;
    let smallSum = 0;
    let smallAllSetup = true;
    let knownSum = 0;
    for (let i = 0; i < snap.buckets.length; i++) {
        const b = snap.buckets[i];
        if (b.displayTok <= 0) continue;
        if (b.displayTok / mapDenom < 0.018) {
            smallSum += b.displayTok;
            if (!SETUP_SET.has(b.id)) smallAllSetup = false;
            continue;
        }
        knownSum += b.displayTok;
        knownItems.push({
            id: `c-${b.id}`,
            cat: b.id,
            label: analyze.bucketLabel(env, b, palette.catShort(env, palette.cat(pal, b.id)), snap.media),
            value: b.displayTok,
            share: b.shareUsed,
            kind: b.items.length > 0 ? "cat" : "leaf",
        });
    }
    if (smallSum > 0 && smallSum / mapDenom >= 0.008) {
        knownSum += smallSum;
        knownItems.push({
            id: "c-small",
            cat: SMALL_KEY,
            label: env.I18n.T(smallAllSetup ? "chart.map.setup" : "chart.map.other"),
            value: smallSum,
            share: smallSum / mapDenom,
            kind: "small",
        });
    }
    if (snap.unattributedTok > 0 && snap.unattributedTok / mapDenom >= 0.015) {
        unattrTok = snap.unattributedTok;
    }

    const grandSum = Math.max(1, knownSum + unattrTok);
    const unattrFrac = unattrTok > 0 ? unattrTok / grandSum : 0;
    const unattrCanonW = CANON_W * unattrFrac;
    const includeUnattr = unattrCanonW > 2;
    const knownCanonW = includeUnattr ? Math.max(0, CANON_W - unattrCanonW) : CANON_W;
    const knownFrac = knownCanonW / CANON_W;

    let root = layoutTreemap(knownItems, knownCanonW, CANON_H);
    if (includeUnattr) {
        if (root) scaleTreeX(root, knownFrac);
        const unattrLeaf = {
            kind: "leaf",
            weight: root ? unattrFrac : 1,
            item: { id: "c-other", cat: "unattributed", label: env.I18n.T("category.unattributed"), value: unattrTok, share: unattrTok / mapDenom, kind: "other" },
            rx: root ? knownFrac : 0,
            ry: 0,
            rw: root ? unattrFrac : 1,
            rh: 1,
        };
        if (!root) {
            root = unattrLeaf;
        } else if (root.kind === "split" && root.dir === "row") {
            for (let i = 0; i < root.children.length; i++) root.children[i].weight *= knownFrac;
            root.children.push(unattrLeaf);
            root.weight = 1;
        } else {
            root.weight = knownFrac;
            root = { kind: "split", dir: "row", weight: 1, children: [root, unattrLeaf] };
        }
    }

    const estimated = !(snap.measured > 0) && snap.estTotal > 0;
    const pfx = estimated ? "~" : "";
    if (root) decorateTree(root, pal, pfx);

    const cached = { snap, palKey: pal.key, localeId, root };
    state._mapTreeCache = cached;
    return cached;
}

function buildMap(env, view, pal, localeId, snap, innerW, smallSet, sel, hov, sheenImg, hatchImg) {
    const focus = hov || sel;
    const { root } = getMapTree(env, env.state, snap, pal, localeId);
    const mapW = Math.max(196, innerW - TRAY_PAD * 2 - 1);
    const mapH = innerW >= 500 ? 96 : 88;

    function renderNode(node, parentDir, path) {
        if (node.kind === "split") {
            const kids = node.children.map((ch, i) => renderNode(ch, node.dir, `${path}-${i}`));
            const g = parentDir ? node.flexGrow : undefined;
            const w = parentDir === "row" ? undefined : "full";
            const h = parentDir === "col" ? undefined : "full";
            // `grow` maps to Rune `Style::set_grow` (`flex: g 1 0`, i.e. `flex-basis: 0`);
            // `minW: 0` / `minH: 0` disable CSS automatic minimum content sizing.
            return node.dir === "row"
                ? ui.row({ key: path, grow: g, w, h, minW: 0, minH: 0 }, kids)
                : ui.col({ key: path, grow: g, w, h, minW: 0, minH: 0 }, kids);
        }

        const t = node.spec;
        const estW = Math.max(2, node.rw * mapW);
        const estH = Math.max(2, node.rh * mapH);
        const rw = Math.max(2, estW - TILE_PAD * 2);
        const rh = Math.max(2, estH - TILE_PAD * 2);
        const needsSheen = !t.isOther && rw >= 12 && rh >= 12;
        const tileRad = Math.max(2, Math.min(4, Math.floor(Math.min(rw, rh) * 0.45)));
        const showName = rw >= t.needW && rh >= 24;
        const showVal = rw >= 48 && rh >= 42;
        const tall = rw >= 90 && rh >= 56;
        const showCompactIcon = !showName && rw >= 22 && rh >= 22;
        const showCompactPct = showCompactIcon && rw >= 46 && rh >= 58;
        const layoutBits = (showName ? 1 : 0)
            | (showVal ? 2 : 0)
            | (tall ? 4 : 0)
            | (needsSheen ? 8 : 0)
            | (showCompactIcon ? 16 : 0)
            | (showCompactPct ? 32 : 0);

        const isPinned = sel != null && (t.isSmall ? (sel === SMALL_KEY || smallSet.has(sel)) : sel === t.cat);
        const isFocused = focus != null && (t.isSmall ? (focus === SMALL_KEY || smallSet.has(focus)) : focus === t.cat);
        const isDim = focus != null && !isFocused;
        const dimKind = !isDim ? 0 : (hov ? 2 : 1);
        const tileState = (isPinned ? 8 : 0) | (isFocused ? 4 : 0) | dimKind;
        const bgImg = t.isOther ? hatchImg : (needsSheen ? sheenImg : null);
        const bgFit = t.isOther ? "cover" : "fill";

        // Per-tile memo keyed on discrete visibility signature (not `innerW`) so tiles whose
        // label thresholds are unchanged stay cached across hover and settled width updates.
        return view.Memo(`ctx-tile-${t.id}`, `${snap.rev}:${pal.key}:${localeId}:${layoutBits}:${tileRad}:${bgImg || 0}:${tileState}`, () => {
            const actionHint = ` \u00b7 ${env.I18n.T(isPinned ? "chart.map.clickAll" : "chart.map.clickFilter")}`;
            const bw = isPinned ? 1 : isFocused ? 0.75 : 0.5;
            const dimAlpha = dimKind === 2 ? 0.62 : dimKind === 1 ? 0.42 : 1;
            const tileFill = dimKind === 2 ? t.fillDimHoverHex : dimKind === 1 ? t.fillDimSelHex : t.fillHex;
            const tileBorder = isFocused
                ? "border-strong"
                : dimKind === 2 ? pal.borderDimHoverHex : dimKind === 1 ? pal.borderDimSelHex : "border-base";
            const innerCard = ui.frame(
                {
                    w: "full",
                    h: "full",
                    radius: tileRad,
                    fill: tileFill,
                    border: tileBorder,
                    borderWidth: bw,
                    hover: "surface-hover",
                    press: "surface-press",
                    hoverTransition: 0.18,
                },
                compact([
                    bgImg && ui.image({
                        image: bgImg,
                        fit: bgFit,
                        radius: Math.max(1, tileRad - bw),
                        opacity: dimAlpha,
                        pin: { left: bw, top: bw, right: bw, bottom: bw },
                    }),
                    showCompactIcon && (
                        showCompactPct
                            ? ui.col({ pin: { left: 7, top: 7, right: 6, bottom: 7 }, justify: "between", clip: true }, [
                                ui.icon(t.iconName, { size: 13, color: t.iconColor, opacity: dimAlpha }),
                                ui.text(t.pctText, {
                                    size: 12,
                                    weight: "medium",
                                    lineHeight: 14,
                                    tracking: -0.03,
                                    tabular: true,
                                    color: t.isOther ? "text-muted" : "text-chrome",
                                    opacity: dimAlpha,
                                    truncate: true,
                                    shrink: true,
                                    minW: 0,
                                    w: "full",
                                }),
                            ])
                            : ui.box({ pin: { left: 0, top: 0, right: 0, bottom: 0 }, center: true, clip: true }, [
                                ui.icon(t.iconName, { size: 14, color: t.iconColor, opacity: dimAlpha }),
                            ])
                    ),
                    showName && ui.col(
                        {
                            pin: { left: tall ? 9 : 6, top: tall ? 7 : 5, right: tall ? 8 : 5, bottom: tall ? 7 : 4 },
                            justify: tall ? "between" : "start",
                            gap: 1,
                            clip: true,
                        },
                        compact([
                            ui.row({ gap: 5, align: "center", w: "full", minW: 0 }, [
                                ui.icon(t.iconName, { size: 12, color: t.iconColor, opacity: dimAlpha }),
                                ui.text(t.label, {
                                    size: 11,
                                    weight: "medium",
                                    lineHeight: 14,
                                    tracking: -0.02,
                                    color: "text-chrome",
                                    opacity: dimAlpha,
                                    truncate: true,
                                    shrink: true,
                                    minW: 0,
                                }),
                            ]),
                            showVal && ui.row({ gap: 5, align: "end", w: "full", minW: 0 }, compact([
                                ui.text(t.pctText, {
                                    size: tall ? 14 : 11,
                                    weight: tall ? "medium" : "regular",
                                    lineHeight: tall ? 16 : 13,
                                    tracking: -0.03,
                                    tabular: true,
                                    color: tall ? "text-chrome" : "text-muted",
                                    opacity: dimAlpha,
                                    truncate: true,
                                    shrink: true,
                                    minW: 0,
                                }),
                                tall && ui.text(t.tokText, {
                                    size: 10,
                                    lineHeight: 14,
                                    tabular: true,
                                    color: "text-faint",
                                    opacity: dimAlpha,
                                    truncate: true,
                                    shrink: true,
                                    minW: 0,
                                }),
                            ])),
                        ])
                    ),
                ])
            );

            // Outer hitbox spans the exact edge-to-edge cell (zero gap between hover zones).
            // Kept unrounded so `clip: true` lowers to axis-aligned `clip_soft(0.0)`.
            return ui.box(
                {
                    key: `um-${t.id}`,
                    role: "button",
                    label: t.label,
                    grow: parentDir ? node.flexGrow : undefined,
                    w: parentDir === "row" ? undefined : "full",
                    h: parentDir === "col" ? undefined : "full",
                    minW: 0,
                    minH: 0,
                    pad: TILE_PAD,
                    clip: true,
                    help: `${t.helpBase}${actionHint}`,
                    onHover: view.Handler((ev) => setHover(env, t.cat, ev)),
                    onPress: view.Handler(() => toggleSelect(env, t.cat)),
                },
                [innerCard]
            );
        });
    }

    const mapHdr = view.Memo("ctx-map-hdr", `${pal.key}:${localeId}`, () =>
        ui.row({ w: "full", h: 20, align: "center" }, [
            ui.text(env.I18n.T("usage.contextUsed"), { ...SUB, color: "text-muted", noWrap: true }),
        ])
    );

    return ui.col({ key: "sec-map", w: "full", gap: 4 }, [
        mapHdr,
        ui.box(
            { w: "full", pad: TRAY_PAD, radius: 7, fill: "surface-1", border: "border-weak", borderWidth: 0.5 },
            [ui.box({ key: "um-frame", w: "full", h: mapH }, root ? [renderNode(root, null, "um-s")] : [])]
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
    return ui.frame({ key, w: "full", h: chartH, shrink: false }, compact([
        sharedDot && ui.image({ image: sharedDot, fit: "cover", opacity: 0.72, pin: { left: 0, top: 0, right: 0, bottom: 0 } }),
        n > 0 && ui.row({ pin: { left: 0, right: 0, top: padT, bottom: padB }, gap: 2, align: "end" }, barNodes),
    ]));
}

function barCell(key, h, fill, opacity) {
    return ui.box(
        { key, grow: 1, minW: 1, maxW: 28, h, radius: 1, fill: "surface-1" },
        [ui.box({ w: "full", h: "full", radius: 1, fill, opacity })]
    );
}

function getAddedBins(state, snap, cols, innerH, smallSet) {
    const c = state._binsCache;
    if (c && c.snap === snap && c.cols === cols && c.innerH === innerH) return c;
    const steps = snap.steps || [];
    const n = steps.length;
    const bins = new Array(cols);
    let peak = 1, peakIdx = 0;

    if (n > 0) {
        forEachBin(cols, n, (b, s0, s1) => {
            const catSum = Object.create(null);
            const catSet = new Set();
            let hasSmall = false;
            let sumPos = 0;
            for (let i = s0; i < s1; i++) {
                const st = steps[i];
                const isTrueStart = i === 0 && (st.index === 1 || st.index === undefined);
                const add = Math.max(0, (isTrueStart ? st.prompt : st.delta) || 0);
                sumPos += add;
                const cat = isTrueStart ? "baseline" : st.primaryCat || "codemode";
                catSum[cat] = (catSum[cat] || 0) + (add || 1);
                catSet.add(cat);
                if (smallSet.has(cat)) hasSmall = true;
                if (Array.isArray(st.items)) {
                    for (let j = 0; j < st.items.length; j++) {
                        const it = st.items[j];
                        if (it && it.cat) {
                            catSet.add(it.cat);
                            if (smallSet.has(it.cat)) hasSmall = true;
                        }
                    }
                }
            }
            let bestC = "codemode", bestV = -1;
            for (const k in catSum) if (catSum[k] > bestV) { bestV = catSum[k]; bestC = k; }
            bins[b] = { tot: sumPos, bh: 0, catId: bestC, catSet, hasSmall };
        });
        let restPeak = 0, restIdx = 0;
        for (let b = cols >= 4 ? 1 : 0; b < cols; b++) {
            if (bins[b].tot > restPeak) { restPeak = bins[b].tot; restIdx = b; }
        }
        if (restPeak > 0) { peak = restPeak; peakIdx = restIdx; }
        else { peak = Math.max(1, bins[0].tot); peakIdx = 0; }
        for (let b = 0; b < cols; b++) {
            if (bins[b].tot > 0) {
                bins[b].bh = Math.max(3, Math.min(innerH, Math.round((bins[b].tot / peak) * innerH)));
            }
        }
    } else {
        for (let b = 0; b < cols; b++) {
            bins[b] = { tot: 0, bh: 0, catId: "codemode", catSet: new Set(), hasSmall: false };
        }
    }

    const firstIdx = n > 0 ? (steps[0].index || 1) : 1;
    const lastIdx = n > 0 ? (steps[n - 1].index || n) : 0;
    const out = {
        snap,
        cols,
        innerH,
        bins,
        peak,
        peakIdx,
        count: n,
        leftText: n > 0 ? `#${firstIdx} \u00b7 ${analyze.fmtTok(steps[0].prompt)}` : "",
        rightText: n > 0 ? `#${lastIdx} \u00b7 ${analyze.fmtTok(steps[n - 1].prompt)}` : "",
    };
    state._binsCache = out;
    return out;
}

function buildTemporal(env, view, pal, localeId, snap, innerW, smallSet, focusKey, sharedDot, totalImg) {
    const steps = snap.steps || [];
    const mode = env.state.timeMode;
    const chartH = 44;
    const n = steps.length;
    const maxCols = innerW >= 520 ? 48 : innerW >= 380 ? 36 : 26;
    const cols = Math.max(1, Math.min(maxCols, n));
    const padT = 3, padB = 1;
    const innerH = chartH - padT - padB;

    const hdrNode = view.Memo("ctx-time-hdr", `${mode}:${pal.key}:${localeId}`, () => {
        const titleKey = mode === "added" ? "chart.mode.addedTitle" : mode === "total" ? "chart.mode.totalTitle" : "chart.mode.cacheTitle";
        return ui.row({ w: "full", h: 20, align: "center", justify: "between" }, [
            ui.text(env.I18n.T(titleKey), { ...SUB, color: "text-muted" }),
            ui.row({ gap: 2 }, [
                modeBtn(view, "ut-a", env.I18n.T("chart.mode.added"), mode === "added", () => { env.state.timeMode = "added"; bump(env); }),
                modeBtn(view, "ut-t", env.I18n.T("chart.mode.total"), mode === "total", () => { env.state.timeMode = "total"; bump(env); }),
                modeBtn(view, "ut-c", env.I18n.T("chart.mode.cache"), mode === "cache", () => { env.state.timeMode = "cache"; bump(env); }),
            ]),
        ]);
    });

    let cardNode;
    if (mode === "cache") {
        // Cache mode has zero hover dependency: memoize the entire card.
        cardNode = view.Memo("ctx-time-body-c", `${snap.rev}:${pal.key}:${localeId}:${cols}:${sharedDot || 0}`, () => {
            const leftText = "0\u2013100%";
            const midText = snap.cacheMissCount > 0
                ? `${snap.sessCachePctText} \u00b7 ${env.I18n.T("tab.cache.miss", { count: snap.cacheMissCount })}`
                : snap.sessCachePctText;
            const rightText = env.I18n.T("chart.axis.lastPct", { pct: snap.cachePct });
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
            return ui.col(
                { w: "full", px: 10, pt: 8, pb: 5, gap: 4, radius: 6, fill: "surface-1", border: "border-weak", borderWidth: 0.5 },
                [
                    buildBarPlot("ut-cache", sharedDot, chartH, padT, padB, n, barNodes),
                    ui.row({ w: "full", align: "center", justify: "between" }, [
                        ui.text(leftText, { size: 10, tabular: true, color: "text-faint" }),
                        ui.text(midText, { size: 10, tabular: true, color: "text-faint" }),
                        ui.text(rightText, { size: 10, tabular: true, color: "text-muted" }),
                    ]),
                ]
            );
        });
    } else if (mode === "total") {
        // Total cumulative mode has zero hover dependency: memoize the entire card.
        cardNode = view.Memo("ctx-time-body-t", `${snap.rev}:${pal.key}:${localeId}:${sharedDot || 0}:${totalImg || 0}`, () => {
            const firstIdx = n > 0 ? (steps[0].index || 1) : 1;
            const lastIdx = n > 0 ? (steps[n - 1].index || n) : 0;
            const leftText = n > 0 ? `#${firstIdx} \u00b7 ${analyze.fmtTok(steps[0].prompt)}` : "";
            const midText = snap.compactionTrigger ? env.I18n.T("chart.axis.compactAt", { tokens: analyze.fmtTok(snap.compactionTrigger) }) : "";
            const rightText = n > 0 ? `#${lastIdx} \u00b7 ${analyze.fmtTok(steps[n - 1].prompt)}` : "";
            const plotNode = ui.frame({ key: "ut-total", w: "full", h: chartH, shrink: false }, compact([
                sharedDot && ui.image({ image: sharedDot, fit: "cover", opacity: 0.5, pin: { left: 0, top: 0, right: 0, bottom: 0 } }),
                totalImg && ui.image({ image: totalImg, fit: "fill", pin: { left: 0, top: 0, right: 0, bottom: 0 } }),
            ]));
            return ui.col(
                { w: "full", px: 10, pt: 8, pb: 5, gap: 4, radius: 6, fill: "surface-1", border: "border-weak", borderWidth: 0.5 },
                [
                    plotNode,
                    ui.row({ w: "full", align: "center", justify: "between" }, [
                        ui.text(leftText, { size: 10, tabular: true, color: "text-faint" }),
                        ui.text(midText, { size: 10, tabular: true, color: "text-faint" }),
                        ui.text(rightText, { size: 10, tabular: true, color: "text-muted" }),
                    ]),
                ]
            );
        });
    } else {
        const cached = getAddedBins(env.state, snap, cols, innerH, smallSet);
        const { bins, peakIdx } = cached;
        // Pack highlighted bin bitmask into two 24-bit ints (cols <= 48) so hovering across
        // categories with identical bin hits (e.g. setup categories with 0 hits) skips all bars.
        let hiLo = 0;
        let hiHi = 0;
        if (focusKey != null) {
            const isSmallFocus = focusKey === SMALL_KEY;
            for (let b = 0; b < cols; b++) {
                const bin = bins[b];
                if (bin.tot <= 0) continue;
                const hi = isSmallFocus
                    ? (bin.hasSmall || smallSet.has(bin.catId))
                    : (bin.catSet.has(focusKey) || bin.catId === focusKey);
                if (hi) {
                    if (b < 24) hiLo |= (1 << b);
                    else hiHi |= (1 << (b - 24));
                }
            }
        }
        const hiSig = focusKey == null ? "0" : `1:${hiLo}:${hiHi}`;
        const plotNode = view.Memo("ctx-time-plot-a", `${snap.rev}:${pal.key}:${cols}:${sharedDot || 0}:${hiSig}`, () => {
            const barNodes = new Array(cols);
            for (let b = 0; b < cols; b++) {
                const bin = bins[b];
                let barState;
                if (bin.tot <= 0) {
                    barState = 0;
                } else if (focusKey == null) {
                    barState = b === peakIdx ? 2 : 4;
                } else {
                    const isHi = b < 24 ? ((hiLo & (1 << b)) !== 0) : ((hiHi & (1 << (b - 24))) !== 0);
                    barState = isHi ? 3 : 1;
                }
                barNodes[b] = view.Memo(`ctx-tb-${b}`, `${snap.rev}:${pal.key}:${cols}:${barState}`, () => {
                    if (barState === 0) {
                        return ui.box({ key: `tb-${b}`, grow: 1, minW: 1, h: 1, fill: "surface-3" });
                    }
                    const hi = barState === 3;
                    const dim = barState === 1;
                    const isPeak = barState === 2;
                    return barCell(`tb-${b}`, bin.bh, hi ? "surface-inverse" : palette.cat(pal, bin.catId).dotHex, dim ? 0.30 : hi || isPeak ? 0.96 : 0.80);
                });
            }
            return buildBarPlot("ut-bars", sharedDot, chartH, padT, padB, n, barNodes);
        });
        const axisNode = view.Memo("ctx-time-axis-a", `${snap.rev}:${pal.key}:${localeId}:${cols}`, () =>
            ui.row({ w: "full", align: "center", justify: "between" }, [
                ui.text(cached.leftText, { size: 10, tabular: true, color: "text-faint" }),
                ui.text(cached.count > 1 ? env.I18n.T("chart.axis.peak", { tokens: analyze.fmtTok(cached.peak) }) : "", { size: 10, tabular: true, color: "text-faint" }),
                ui.text(cached.rightText, { size: 10, tabular: true, color: "text-muted" }),
            ])
        );
        cardNode = ui.col(
            { w: "full", px: 10, pt: 8, pb: 5, gap: 4, radius: 6, fill: "surface-1", border: "border-weak", borderWidth: 0.5 },
            [plotNode, axisNode]
        );
    }

    return ui.col({ key: "sec-time", w: "full", gap: 4 }, [hdrNode, cardNode]);
}

module.exports = {
    buildMap,
    buildTemporal,
};
