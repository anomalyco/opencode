// Unified Context tab in OpenCode v2 / Anomaly design language:
//   1. Header + full-window ShareBar with 85% auto-compact needle tick
//   2. Compact proportional Map inside a recessed 3px-padded `surface-1` tray
//   3. Compact temporal strip (`Added` dot-masked bars | `Total` cumulative curve | `Cache` hit rate)
//   4. Full granular Ledger (`Session` vs `Setup & rules`), synchronized cross-highlighting + drilldown

const ui = require("@opencode/ui");
const palette = require("./palette");
const sprites = require("./sprites");
const analyze = require("./analyze");
let _exporter = null;
function getExporter() {
    return _exporter || (_exporter = require("./export.js"));
}
let _rawModal = null;

const LINE = Object.freeze({ size: 13, weight: "regular", lineHeight: 16, tracking: -0.04 });
const LINE_MED = Object.freeze({ size: 13, weight: "medium", lineHeight: 16, tracking: -0.04 });
const SUB = Object.freeze({ size: 12, weight: "regular", lineHeight: 16, tracking: -0.02 });
const MICRO = Object.freeze({ size: 11, weight: "regular", lineHeight: 14, tracking: 0.02 });
const DIVIDER = Object.freeze({ w: "full", h: 0.5, fill: "border-weak" });
const DIVIDER_STRONG = Object.freeze({ w: "full", h: 0.5, fill: "border-base" });

const SESSION_IDS = ["compaction", "shell", "agents", "codemode", "files", "media", "chat", "reasoning", "notices"];
const SETUP_IDS = ["skills", "cm_catalog", "mcp", "agents_local", "agents_global", "baseline"];
const SESSION_SET = new Set(SESSION_IDS);
const SETUP_SET = new Set(SETUP_IDS);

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

// Explicit hover state machine shared with `raw_modal.js`:
//   { kind: "idle" }
//   { kind: "active", id }
//   { kind: "leaving", id, timer }
// Avoids redundant timer churn on duplicate leave events and impossible timer/id pairs.
const HOVER_IDLE = Object.freeze({ kind: "idle" });

function hoverId(h) {
    return h && h.kind !== "idle" ? h.id : null;
}

// Pure transition for the explicit hover state machine (`idle | active | leaving`).
// Returns `{ state, effects }`; callers execute timer and redraw effects.
function stepHover(h, ev) {
    const cur = h || HOVER_IDLE;
    if (ev.type === "clear") {
        const effects = [];
        if (cur.kind === "leaving" && cur.timer != null) effects.push({ kind: "cancel", timer: cur.timer });
        if (cur.kind !== "idle") effects.push({ kind: "redraw" });
        return { state: HOVER_IDLE, effects };
    }
    if (ev.type === "select") {
        if (cur.kind !== "leaving") return { state: cur, effects: [] };
        const effects = cur.timer != null ? [{ kind: "cancel", timer: cur.timer }] : [];
        if (cur.id === ev.id) {
            return { state: { kind: "active", id: cur.id }, effects };
        }
        effects.push({ kind: "redraw" });
        return { state: HOVER_IDLE, effects };
    }
    if (ev.type === "enter") {
        if (cur.kind === "active" && cur.id === ev.id) return { state: cur, effects: [] };
        const effects = [];
        if (cur.kind === "leaving" && cur.timer != null) effects.push({ kind: "cancel", timer: cur.timer });
        if (hoverId(cur) !== ev.id) effects.push({ kind: "redraw" });
        return { state: { kind: "active", id: ev.id }, effects };
    }
    if (ev.type === "leave") {
        if (cur.kind === "active" && cur.id === ev.id) {
            return {
                state: { kind: "leaving", id: ev.id, timer: null },
                effects: [{ kind: "arm", id: ev.id }],
            };
        }
        return { state: cur, effects: [] };
    }
    if (ev.type === "timerArmed") {
        if (cur.kind === "leaving" && cur.id === ev.id && cur.timer == null) {
            return { state: { kind: "leaving", id: cur.id, timer: ev.timer }, effects: [] };
        }
        return { state: cur, effects: ev.timer != null ? [{ kind: "cancel", timer: ev.timer }] : [] };
    }
    if (ev.type === "expire") {
        if (cur.kind === "leaving" && cur.id === ev.id) {
            return { state: HOVER_IDLE, effects: [{ kind: "redraw" }] };
        }
        return { state: cur, effects: [] };
    }
    return { state: cur, effects: [] };
}

function runHoverEffects(holder, effects, onExpire, delayMs) {
    let redraw = false;
    for (let i = 0; i < effects.length; i++) {
        const fx = effects[i];
        if (fx.kind === "cancel") {
            clearTimeout(fx.timer);
        } else if (fx.kind === "arm") {
            const leaving = fx.id;
            const timer = setTimeout(() => onExpire(leaving), delayMs);
            const armed = stepHover(holder.hover, { type: "timerArmed", id: leaving, timer });
            holder.hover = armed.state;
            for (let j = 0; j < armed.effects.length; j++) {
                if (armed.effects[j].kind === "cancel") clearTimeout(armed.effects[j].timer);
            }
        } else if (fx.kind === "redraw") {
            redraw = true;
        }
    }
    return redraw;
}

function clearHover(holder) {
    const res = stepHover(holder.hover, { type: "clear" });
    holder.hover = res.state;
    return runHoverEffects(holder, res.effects);
}

function setHover(env, catId, ev) {
    const event = ev && ev.entered ? { type: "enter", id: catId } : { type: "leave", id: catId };
    const res = stepHover(env.state.hover, event);
    env.state.hover = res.state;
    const redraw = runHoverEffects(
        env.state,
        res.effects,
        (leaving) => {
            const exp = stepHover(env.state.hover, { type: "expire", id: leaving });
            env.state.hover = exp.state;
            if (runHoverEffects(env.state, exp.effects)) bump(env);
        },
        HOVER_LEAVE_MS
    );
    if (redraw) bump(env);
}

function toggleSelect(env, catId) {
    const res = stepHover(env.state.hover, { type: "select", id: catId });
    env.state.hover = res.state;
    runHoverEffects(env.state, res.effects);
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
        hover: HOVER_IDLE,
        timeMode: "added", // "added" | "total" | "cache"
        showAllCats: Object.create(null),
        showAllRev: 0,
        rawOpenSeq: 0,
        rawOpening: 0,
        rawModal: null,
        export: { kind: "idle" },
        db: Object.create(null),
        cache: sprites.newCache(),
        lastLoaded: Object.create(null),
        lastSid: "",
        _derived: null,
        _mapCache: null,
        _binsCache: null,
    };
}

// Double-buffered image display using the `{ id, loaded }` record already probed by `sprites.*State`
// (one `Images.State` bridge call per shared sprite per render instead of per tile).
function readyImageInfo(env, slot, info) {
    if (info && info.id && info.loaded) {
        env.state.lastLoaded[slot] = info.id;
        return info.id;
    }
    const prev = env.state.lastLoaded[slot];
    if (prev) {
        const pst = env.Images.State(prev);
        if (pst && pst.status === "loaded") return prev;
        delete env.state.lastLoaded[slot];
    }
    return null;
}

// Cached hover-independent snapshot derivations so hovering never re-filters/re-sums buckets.
function getDerived(state, snap) {
    if (state._derived && state._derived.snap === snap) return state._derived;
    const smallSet = computeSmallSet(snap);
    const denom = snap.measured > 0 ? snap.measured : Math.max(1, snap.estTotal);
    const suppressed = snap.reconcile.kind === "mismatch";
    const useDisp = snap.measured > 0 && !suppressed;
    const railDenom = snap.limit && snap.limit > 0 ? Math.max(snap.limit, snap.measured) : Math.max(1, snap.measured);
    const safeD = Math.max(1, railDenom);

    const railSegs = [];
    let shownSum = 0;
    const sessionBuckets = [];
    const setupBuckets = [];
    let sessionSum = 0;
    let setupSum = 0;
    let hasMediaBucket = false;

    for (let i = 0; i < snap.buckets.length; i++) {
        const b = snap.buckets[i];
        if (b.id === "media" && b.estTok > 0) hasMediaBucket = true;
        if (b.displayTok > 0 && b.displayTok / safeD >= 0.0025) {
            railSegs.push({ cat: b.id, value: b.displayTok });
            shownSum += b.displayTok;
        }
        const tok = useDisp ? b.displayTok : b.estTok;
        if (SESSION_SET.has(b.id)) {
            sessionBuckets.push(b);
            sessionSum += tok;
        }
        if (SETUP_SET.has(b.id)) {
            setupBuckets.push(b);
            setupSum += tok;
        }
    }
    if (snap.unattributedTok > 0 && snap.unattributedTok / safeD >= 0.0025) {
        railSegs.push({ cat: "unattributed", value: snap.unattributedTok });
        shownSum += snap.unattributedTok;
    }
    const railRemFree = Math.max(0, safeD - shownSum);
    const hasNotch = !!(snap.compactionTrigger && snap.compactionTrigger > 0 && snap.compactionTrigger < safeD);
    const notchRatio = hasNotch ? snap.compactionTrigger / safeD : 0;
    const hasOtherRow = snap.reconcile.kind === "under" && snap.unattributedTok >= Math.max(400, denom * 0.015);
    const hasMediaRow = snap.media.count > 0 && !hasMediaBucket;
    const hasUnattrTile = snap.unattributedTok > 0 && snap.unattributedTok / Math.max(1, snap.measured) >= 0.015;
    const showCache = snap.measured > 0 && (snap.cacheStepCount > 1 || snap.cacheRead > 0);
    const cacheLow = snap.cacheStepCount >= 3 && snap.sessCachePct < 50;

    const d = {
        snap,
        smallSet,
        denom,
        suppressed,
        useDisp,
        railSegs,
        railRemFree,
        hasNotch,
        notchRatio,
        sessionBuckets,
        setupBuckets,
        sessionSum,
        setupSum,
        hasOtherRow,
        hasMediaRow,
        hasUnattrTile,
        showCache,
        cacheLow,
    };
    state._derived = d;
    return d;
}

function bump(env) {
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

function getRawModal() {
    if (_rawModal === null) {
        _rawModal = require("./raw_modal.js").create({ CAT_ICON, SUB, rText, compact, bump, fmtNum, HOVER_IDLE, hoverId, stepHover, runHoverEffects, clearHover });
    }
    return _rawModal;
}

// ============================================================================
// COMPACT PROPORTIONAL MAP
// ============================================================================
function getMapLayout(state, snap, pal, innerW) {
    const c = state._mapCache;
    if (c && c.snap === snap && c.palKey === pal.key && c.innerW === innerW) return c;

    const mapDenom = Math.max(1, snap.measured);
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
            label: analyze.bucketLabel(b, palette.cat(pal, b.id).short, snap.media),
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

    const specs = new Array(rects.length);
    for (let i = 0; i < rects.length; i++) {
        const r = rects[i];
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
        const dispLabel = r.item.label;
        const needW = Math.ceil((dispLabel || "").length * 7.2) + 34;
        const pctText = analyze.fmtPct(r.item.share);
        const tokText = analyze.fmtTok(r.item.value);
        specs[i] = {
            id: r.item.id,
            cat: r.item.cat,
            label: dispLabel,
            hx, hy, hw, hh, pad, rw, rh,
            isSmall,
            isOther,
            needsSheen: !isOther && rw >= 12 && rh >= 12,
            fillHex: st.fillHex,
            iconName: CAT_ICON[styleCat] || "file-document",
            iconColor: isOther ? "text-muted" : st.iconHex,
            tileRad: Math.max(2, Math.min(4, Math.floor(Math.min(rw, rh) * 0.45))),
            showName: rw >= needW && rh >= 24,
            showVal: rw >= 48 && rh >= 42,
            tall: rw >= 90 && rh >= 56,
            pctText,
            tokText,
            helpBase: `${dispLabel} \u00b7 ${tokText} (${pctText})`,
        };
    }

    const layout = { snap, palKey: pal.key, innerW, trayPad, mapW, mapH, specs };
    state._mapCache = layout;
    return layout;
}

function buildMap(env, view, pal, snap, innerW, smallSet, sel, hov, sheenImg, hatchImg) {
    const focus = hov || sel;
    const layout = getMapLayout(env.state, snap, pal, innerW);
    const { trayPad, mapW, mapH, specs } = layout;

    const tiles = new Array(specs.length);
    for (let i = 0; i < specs.length; i++) {
        const t = specs[i];
        const isPinned = sel != null && (t.isSmall ? (sel === SMALL_KEY || smallSet.has(sel)) : sel === t.cat);
        const isFocused = focus != null && (t.isSmall ? (focus === SMALL_KEY || smallSet.has(focus)) : focus === t.cat);
        const isDim = focus != null && !isFocused;
        const dimKind = !isDim ? 0 : (hov ? 2 : 1);
        const tileState = (isPinned ? 8 : 0) | (isFocused ? 4 : 0) | dimKind;
        const bgImg = t.isOther ? hatchImg : (t.needsSheen ? sheenImg : null);
        const bgFit = t.isOther ? "cover" : "fill";

        // Per-tile memo: sweeping hover from tile A to tile B keeps all other tiles cached.
        tiles[i] = view.Memo(`ctx-tile-${t.id}`, `${snap.rev}:${pal.key}:${innerW}:${bgImg || 0}:${tileState}`, () => {
            const actionHint = isPinned ? " \u00b7 click again for all" : " \u00b7 click to filter";
            const bw = isPinned ? 1 : isFocused ? 0.75 : 0.5;
            const innerCard = ui.frame(
                {
                    w: "full",
                    h: "full",
                    radius: t.tileRad,
                    clip: true,
                    fill: t.fillHex,
                    border: isFocused ? "border-strong" : "border-base",
                    borderWidth: bw,
                    opacity: dimKind === 2 ? 0.62 : dimKind === 1 ? 0.42 : 1,
                    hover: "surface-hover",
                    press: "surface-press",
                    hoverTransition: 0.18,
                },
                compact([
                    bgImg && ui.image({
                        image: bgImg,
                        fit: bgFit,
                        radius: Math.max(1, t.tileRad - bw),
                        pin: { left: bw, top: bw, right: bw, bottom: bw },
                    }),
                    !t.showName && t.rw >= 22 && t.rh >= 22 && (
                        t.rw >= 46 && t.rh >= 58
                            ? ui.col({ pin: { left: 7, top: 7, right: 6, bottom: 7 }, justify: "between" }, [
                                ui.icon(t.iconName, { size: 13, color: t.iconColor }),
                                ui.text(t.pctText, {
                                    size: 12,
                                    weight: "medium",
                                    lineHeight: 14,
                                    tracking: -0.03,
                                    tabular: true,
                                    color: t.isOther ? "text-muted" : "text-chrome",
                                    noWrap: true,
                                }),
                            ])
                            : ui.box({ pin: { left: 0, top: 0, right: 0, bottom: 0 }, center: true }, [
                                ui.icon(t.iconName, { size: 14, color: t.iconColor }),
                            ])
                    ),
                    t.showName && ui.col(
                        {
                            pin: { left: t.tall ? 9 : 6, top: t.tall ? 7 : 5, right: t.tall ? 8 : 5, bottom: t.tall ? 7 : 4 },
                            justify: t.tall ? "between" : "start",
                            gap: 1,
                        },
                        compact([
                            ui.row({ gap: 5, align: "center", w: "full" }, [
                                ui.icon(t.iconName, { size: 12, color: t.iconColor }),
                                ui.text(t.label, {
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
                            t.showVal && ui.row({ gap: 5, align: "end" }, compact([
                                ui.text(t.pctText, {
                                    size: t.tall ? 14 : 11,
                                    weight: t.tall ? "medium" : "regular",
                                    lineHeight: t.tall ? 16 : 13,
                                    tracking: -0.03,
                                    tabular: true,
                                    color: t.tall ? "text-chrome" : "text-muted",
                                    noWrap: true,
                                }),
                                t.tall && ui.text(t.tokText, {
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
                    key: `um-${t.id}`,
                    role: "button",
                    label: t.label,
                    pin: { left: t.hx, top: t.hy },
                    w: t.hw,
                    h: t.hh,
                    pad: t.pad,
                    help: `${t.helpBase}${actionHint}`,
                    onHover: view.Handler((ev) => setHover(env, t.cat, ev)),
                    onPress: view.Handler(() => toggleSelect(env, t.cat)),
                },
                [innerCard]
            );
        });
    }

    const mapHdr = view.Memo("ctx-map-hdr", pal.key, () =>
        ui.row({ w: "full", h: 20, align: "center" }, [
            ui.text("Used context", { ...SUB, color: "text-muted", noWrap: true }),
        ])
    );

    return ui.col({ key: "sec-map", w: "full", gap: 4 }, [
        mapHdr,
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
        peakIdx,
        leftText: n > 0 ? `#${firstIdx} \u00b7 ${analyze.fmtTok(steps[0].prompt)}` : "",
        midText: n > 1 ? `peak +${analyze.fmtTok(peak)}` : "",
        rightText: n > 0 ? `#${lastIdx} \u00b7 ${analyze.fmtTok(steps[n - 1].prompt)}` : "",
    };
    state._binsCache = out;
    return out;
}

function buildTemporal(env, view, pal, snap, innerW, smallSet, focusKey, sharedDot, totalImg) {
    const steps = snap.steps || [];
    const mode = env.state.timeMode;
    const chartH = 44;
    const n = steps.length;
    const maxCols = innerW >= 520 ? 48 : innerW >= 380 ? 36 : 26;
    const cols = Math.max(1, Math.min(maxCols, n));
    const padT = 3, padB = 1;
    const innerH = chartH - padT - padB;

    const hdrNode = view.Memo("ctx-time-hdr", `${mode}:${pal.key}`, () => {
        const title = mode === "added" ? "Added over time" : mode === "total" ? "Cumulative growth" : "Cache hit rate";
        return ui.row({ w: "full", h: 20, align: "center", justify: "between" }, [
            ui.text(title, { ...SUB, color: "text-muted" }),
            ui.row({ gap: 2 }, [
                modeBtn(view, "ut-a", "Added", mode === "added", () => { env.state.timeMode = "added"; bump(env); }),
                modeBtn(view, "ut-t", "Total", mode === "total", () => { env.state.timeMode = "total"; bump(env); }),
                modeBtn(view, "ut-c", "Cache", mode === "cache", () => { env.state.timeMode = "cache"; bump(env); }),
            ]),
        ]);
    });

    let cardNode;
    if (mode === "cache") {
        // Cache mode has zero hover dependency: memoize the entire card.
        cardNode = view.Memo("ctx-time-body-c", `${snap.rev}:${pal.key}:${cols}:${sharedDot || 0}`, () => {
            const leftText = "0\u2013100%";
            const midText = snap.cacheMissCount > 0 ? `${snap.sessCachePctText} \u00b7 ${snap.cacheMissCount} misses` : snap.sessCachePctText;
            const rightText = `last ${snap.cachePct}%`;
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
                { w: "full", px: 10, pt: 8, pb: 5, gap: 4, radius: 6, fill: "surface-1", border: "border-weak", borderWidth: 0.5, clip: true },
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
        cardNode = view.Memo("ctx-time-body-t", `${snap.rev}:${pal.key}:${sharedDot || 0}:${totalImg || 0}`, () => {
            const firstIdx = n > 0 ? (steps[0].index || 1) : 1;
            const lastIdx = n > 0 ? (steps[n - 1].index || n) : 0;
            const leftText = n > 0 ? `#${firstIdx} \u00b7 ${analyze.fmtTok(steps[0].prompt)}` : "";
            const midText = snap.compactionTrigger ? `compact ${analyze.fmtTok(snap.compactionTrigger)}` : "";
            const rightText = n > 0 ? `#${lastIdx} \u00b7 ${analyze.fmtTok(steps[n - 1].prompt)}` : "";
            const plotNode = ui.frame({ key: "ut-total", w: "full", h: chartH, shrink: false, clip: true }, compact([
                sharedDot && ui.image({ image: sharedDot, fit: "cover", opacity: 0.5, pin: { left: 0, top: 0, right: 0, bottom: 0 } }),
                totalImg && ui.image({ image: totalImg, fit: "fill", pin: { left: 0, top: 0, right: 0, bottom: 0 } }),
            ]));
            return ui.col(
                { w: "full", px: 10, pt: 8, pb: 5, gap: 4, radius: 6, fill: "surface-1", border: "border-weak", borderWidth: 0.5, clip: true },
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
        const axisNode = view.Memo("ctx-time-axis-a", `${snap.rev}:${pal.key}:${cols}`, () =>
            ui.row({ w: "full", align: "center", justify: "between" }, [
                ui.text(cached.leftText, { size: 10, tabular: true, color: "text-faint" }),
                ui.text(cached.midText, { size: 10, tabular: true, color: "text-faint" }),
                ui.text(cached.rightText, { size: 10, tabular: true, color: "text-muted" }),
            ])
        );
        cardNode = ui.col(
            { w: "full", px: 10, pt: 8, pb: 5, gap: 4, radius: 6, fill: "surface-1", border: "border-weak", borderWidth: 0.5, clip: true },
            [plotNode, axisNode]
        );
    }

    return ui.col({ key: "sec-time", w: "full", gap: 4 }, [hdrNode, cardNode]);
}

// ============================================================================
// GRANULAR LEDGER (`Session` + `Setup & rules` with inline drilldown)
// ============================================================================
function buildLedgerCard(env, view, pal, snap, derived, buckets, innerW, includeFooterRows, sel, hov, hatchImg) {
    const { denom, suppressed, smallSet } = derived;
    const wide = innerW >= 420;
    const barW = Math.max(44, Math.min(116, Math.round(innerW * (wide ? 0.22 : 0.16))));
    const focus = hov || sel;
    const rows = [];

    const hasOtherRow = includeFooterRows && derived.hasOtherRow;
    const hasMediaRow = includeFooterRows && derived.hasMediaRow;

    for (let bi = 0; bi < buckets.length; bi++) {
        const b = buckets[bi];
        const isFirstRow = bi === 0;
        const hasTopLine = rows.length > 0;
        const isSel = sel === b.id;
        const isSelGroup = sel === SMALL_KEY && smallSet.has(b.id);
        const isFocus = focusMatches(focus, b.id, smallSet);
        const isDim = focus != null && !isFocus;
        const dimKind = !isDim ? 0 : (hov ? 2 : 1);
        const canOpen = !!(b.items && b.items.length > 0);
        const isLastRow = bi === buckets.length - 1 && !hasOtherRow && !hasMediaRow && !(isSel && canOpen);
        const rowState = (isSel ? 16 : 0) | (isSelGroup ? 8 : 0) | (isFocus ? 4 : 0) | dimKind;
        const shapeBits = (isFirstRow ? 4 : 0) | (hasTopLine ? 2 : 0) | (isLastRow ? 1 : 0);

        // Per-row memo: sweeping hover between row A and row B rebuilds only those two rows.
        rows.push(
            view.Memo(`ctx-ul-${b.id}`, `${snap.rev}:${pal.key}:${barW}:${wide ? 1 : 0}:${shapeBits}:${rowState}`, () => {
                const st = palette.cat(pal, b.id);
                const ratio = suppressed ? 0 : Math.max(0, Math.min(1, b.displayTok / Math.max(1, denom)));
                const fw = Math.round(ratio * barW);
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
                return ui.frame(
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
                                opacity: dimKind === 2 ? 0.70 : dimKind === 1 ? 0.54 : 1,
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
                );
            })
        );

        if (isSel && canOpen) {
            const expLast = bi === buckets.length - 1 && !hasOtherRow && !hasMediaRow;
            const showAll = env.state.showAllCats[b.id] === true;
            // Expanded drilldown rows are completely hover-independent (native hoverGroup/revealOnHover).
            rows.push(
                view.Memo(`ctx-ulx-${b.id}`, `${snap.rev}:${pal.key}:${showAll ? 1 : 0}:${expLast ? 1 : 0}`, () => {
                    const list = b.items;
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
                                onPress: clickable ? view.Handler(() => getRawModal().openRawModal(env, snap.sid, it)) : undefined,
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
                        subNodes.push(subFooter(`ulxm-${b.id}`, `Show ${extraCount} more`, "text-faint", () => {
                            env.state.showAllCats[b.id] = true;
                            env.state.showAllRev += 1;
                            bump(env);
                        }));
                    }
                    if (b.count > b.items.length && b.items.length > 0) {
                        subNodes.push(subFooter(`ulxr-${b.id}`, `Largest ${b.items.length} of ${b.count} \u00b7 View all in Raw`, "text-weak", () => getRawModal().openRawModal(env, snap.sid), `View all ${b.count} in Raw`));
                    }
                    return ui.col(
                        { key: `ulx-${b.id}`, w: "full", py: 3, fill: "surface-1", corners: expLast ? [0, 0, 5.5, 5.5] : undefined },
                        subNodes
                    );
                })
            );
        }
    }

    if (hasOtherRow) {
        const isSel = sel === "unattributed";
        const isHov = hov === "unattributed";
        const isDim = !!(focus && focus !== "unattributed");
        const otherState = (isSel ? 4 : 0) | (isHov ? 2 : 0) | (isDim ? 1 : 0);
        if (rows.length > 0) rows.push(ui.box(DIVIDER_STRONG));
        rows.push(
            view.Memo("ctx-ul-other", `${snap.rev}:${pal.key}:${barW}:${hatchImg || 0}:${otherState}`, () => {
                const uRatio = snap.unattributedTok / denom;
                const uW = Math.round(uRatio * barW);
                return ui.row(
                    {
                        key: "ul-other",
                        role: "button",
                        w: "full",
                        h: 30,
                        px: 12,
                        gap: 8,
                        align: "center",
                        fill: isSel ? "surface-1" : isHov ? "surface-hover" : undefined,
                        hover: "surface-hover",
                        press: "surface-press",
                        hoverTransition: 0.18,
                        opacity: isDim ? 0.52 : 1,
                        label: "Unattributed",
                        onHover: view.Handler((ev) => setHover(env, "unattributed", ev)),
                        onPress: view.Handler(() => toggleSelect(env, "unattributed")),
                    },
                    compact([
                        ui.icon(CAT_ICON.unattributed, { size: 13, color: isSel ? "text-chrome" : "text-muted" }),
                        ui.text("Unattributed", { ...LINE, color: "text-muted", shrink: true, minW: 0, grow: 1 }),
                        ui.box(
                            { w: barW, h: 3, radius: 1.5, fill: "surface-3", shrink: false, clip: true },
                            uW > 0 && hatchImg ? [ui.image({ image: hatchImg, w: uW, h: 3, fit: "cover" })] : []
                        ),
                        rText(analyze.fmtTok(snap.unattributedTok), 42, { ...LINE, tabular: true, color: "text-muted", noWrap: true }),
                        rText(analyze.fmtPct(uRatio), 36, { ...MICRO, tabular: true, color: "text-faint", noWrap: true }),
                    ])
                );
            })
        );
        if (isSel) {
            rows.push(
                view.Memo("ctx-ul-other-x", `${pal.key}:${hasMediaRow ? 1 : 0}`, () => {
                    const note = "Includes tokenizer variance, unpersisted request-time additions (tool schemas or ephemeral plugin context hooks), and any unmeasured media.";
                    return ui.col({ key: "ul-other-x", w: "full", minW: 0, pl: 33, pr: 12, py: 7, fill: "surface-1", corners: !hasMediaRow ? [0, 0, 5.5, 5.5] : undefined }, [
                        ui.text(note, { ...MICRO, color: "text-faint", wrap: true, w: "full", minW: 0, shrink: true }),
                    ]);
                })
            );
        }
    }

    if (hasMediaRow) {
        rows.push(ui.box(DIVIDER));
        rows.push(
            view.Memo("ctx-ul-img", `${snap.rev}:${pal.key}:${wide ? 1 : 0}`, () => {
                const dimTip = snap.media.sampleDims.length > 0 ? ` (${snap.media.sampleDims[0]})` : "";
                return ui.row(
                    { key: "ul-img", w: "full", h: 25, px: 12, gap: 8, align: "center", help: `Image tile tokens are opaque to the client${dimTip}.` },
                    [
                        ui.icon(CAT_ICON.media, { size: 13, color: pal.cats.media.iconHex }),
                        ui.text(`${snap.media.count} images`, { ...SUB, color: "text-muted", shrink: true, minW: 0, grow: 1 }),
                        ui.text(`${analyze.fmtBytes(snap.media.bytes)}${wide ? dimTip : ""}`, { ...MICRO, tabular: true, color: "text-faint", noWrap: true }),
                    ]
                );
            })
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
function buildCacheHelp(env, snap) {
    const writeNote = snap.sessCacheWrite > 0 ? ` \u00b7 ${analyze.fmtTok(snap.sessCacheWrite)} write` : "";
    const scopeLbl = snap.compacted ? "since compaction" : "full session";
    const stepLbl = `${snap.cacheStepCount} ${snap.cacheStepCount === 1 ? "request" : "requests"}`;
    const missBit = snap.cacheMissCount > 0 ? ` \u00b7 ${snap.cacheMissCount} ${snap.cacheMissCount === 1 ? "miss" : "misses"} (<50%)` : "";
    return `Share of input tokens served from cache (${scopeLbl} \u00b7 ${stepLbl})\n${fmtNum(env, snap.sessCacheRead)} read \u00b7 ${fmtNum(env, snap.sessCacheIn)} fresh${writeNote}\nLast request: ${snap.cachePct}%${missBit}`;
}

function buildCacheBtn(env, view, snap, cacheActive, cacheLow, compactRow) {
    return ui.row(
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
            help: buildCacheHelp(env, snap),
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
}

function panel(env, view, props) {
    const sid = props.sessionId || "";
    if (env.state.lastSid !== sid) {
        env.state.lastSid = sid;
        clearHover(env.state);
        env.state.rawOpening = 0;
        env.state.selectedCat = null;
        env.state.lastLoaded = Object.create(null);
    }

    // Read host services outside `view.Memo` so `Dep::Session`, `Dep::Theme`, `Dep::Locale`,
    // `Dep::Model`, and `Dep::Image` subscriptions remain live across memo hits.
    const session = env.Sessions.Get(sid);
    const pal = palette.resolve(env.Theme);
    const localeId = env.I18n.Locale().id;
    const snap = analyze.load(env, env.state.db, sid, session);
    const derived = getDerived(env.state, snap);

    const width = props.width || 440;
    const padX = width < 380 ? 14 : 20;
    const innerW = Math.max(210, Math.floor(width - padX * 2));
    const sel = env.state.selectedCat;
    const hov = hoverId(env.state.hover);
    const timeMode = env.state.timeMode;
    const rawOpen = !!env.state.rawModal;
    const rawOpening = !!env.state.rawOpening;
    const exporting = env.state.export.kind === "exporting" && env.state.export.sessionId === sid;

    // Resolve shared SVG sprites ONCE per render (2–3 bridge calls instead of 30+ per tile).
    const showContent = snap.source !== "loading" && snap.source !== "error" && !(snap.reconcile.kind === "no_request" && snap.baseEstTok <= 0);
    const showMap = showContent && !derived.suppressed && snap.measured > 0;
    const showSteps = showContent && snap.steps.length > 0;
    const needHatch = showContent && ((showMap && derived.hasUnattrTile) || derived.hasOtherRow);
    const sheenImg = showMap ? readyImageInfo(env, "shared-sheen", sprites.sheenState(env.Images, env.state.cache, pal)) : null;
    const hatchImg = needHatch ? readyImageInfo(env, "shared-hatch", sprites.hatchState(env.Images, env.state.cache, pal)) : null;
    const dotImg = showSteps ? readyImageInfo(env, "shared-dot", sprites.dotMatrixState(env.Images, env.state.cache, pal)) : null;
    const totalImg = showSteps && timeMode === "total"
        ? readyImageInfo(env, "time-total", sprites.totalCurveState(env.Images, env.state.cache, pal, snap.steps, snap.limit, snap.compactionTrigger, snap.sig))
        : null;

    // Outer memo short-circuits the entire panel in 1 hit when an update only touched `rawDialog`.
    const outerVer = `${snap.rev}:${pal.key}:${localeId}:${padX}:${innerW}:${sel || ""}:${hov || ""}:${timeMode}:${env.state.showAllRev}:${rawOpen ? 1 : 0}:${rawOpening ? 1 : 0}:${exporting ? 1 : 0}:${sheenImg || 0}:${hatchImg || 0}:${dotImg || 0}:${totalImg || 0}`;
    const contentNode = view.Memo("ctx-panel-content", outerVer, () => {
        const { smallSet, showCache, cacheLow } = derived;
        const focusKey = hov || sel;
        const cacheActive = timeMode === "cache";
        const inlineCache = showCache && innerW >= 380;
        const stackCache = showCache && !inlineCache;
        const narrowTok = innerW < 270;

        // 1. HEADER (hover-independent top row & stacked cache row) + NEEDLE RAIL
        const headTop = view.Memo(
            "ctx-head-top",
            `${snap.rev}:${sid ? 1 : 0}:${pal.key}:${localeId}:${narrowTok ? 1 : 0}:${inlineCache ? 1 : 0}:${cacheActive ? 1 : 0}:${rawOpen ? 1 : 0}:${rawOpening ? 1 : 0}:${exporting ? 1 : 0}`,
            () => {
                const pctNum = snap.usagePct != null ? snap.usagePct : 0;
                const heroHelp = snap.limit
                    ? `${fmtNum(env, snap.measured)} / ${fmtNum(env, snap.limit)} tokens`
                    : `${fmtNum(env, snap.measured)} tokens`;
                const warnTag = snap.overflow ? ui.text("Over limit", { ...MICRO, color: "status-danger-strong", noWrap: true }) : null;
                const hGap = (w) => ui.box({ w, h: 1, shrink: false });
                const tokLabel = snap.limit
                    ? (narrowTok ? analyze.fmtTok(snap.measured) : `${analyze.fmtTok(snap.measured)} / ${analyze.fmtTok(snap.limit)}`)
                    : "";
                return ui.row({ w: "full", align: "center", justify: "between", gap: 8 }, [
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
                        inlineCache && buildCacheBtn(env, view, snap, cacheActive, cacheLow, false),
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
                                fill: rawOpen ? "surface-2" : undefined,
                                hover: "surface-hover",
                                hoverTransition: 0.18,
                                onPress: sid === "" ? undefined : view.Handler(() => getRawModal().openRawModal(env, sid)),
                            },
                            [ui.text("Raw", { size: 11, color: rawOpen ? "text-chrome" : "text-faint", opacity: rawOpening ? 0.45 : 1, noWrap: true })]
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
                                onPress: exporting || sid === "" ? undefined : view.Handler(() => getExporter().startExport(env, sid, bump)),
                            },
                            [ui.icon("download", { size: 13, color: "icon-weak" })]
                        ),
                    ]),
                ]);
            }
        );

        let railNode;
        if (!derived.suppressed && snap.measured > 0) {
            const segs = derived.railSegs;
            let railHiMask = 0;
            if (focusKey != null) {
                for (let i = 0; i < segs.length; i++) {
                    if (focusMatches(focusKey, segs[i].cat, smallSet)) railHiMask |= (1 << i);
                }
            }
            const railMode = focusKey == null ? 0 : (hov ? 2 : 1);
            railNode = view.Memo("ctx-rail", `${snap.rev}:${pal.key}:${railMode}:${railHiMask}`, () => {
                const segNodes = [];
                for (let i = 0; i < segs.length; i++) {
                    const seg = segs[i];
                    const hi = (railHiMask & (1 << i)) !== 0;
                    const dim = railMode !== 0 && !hi;
                    segNodes.push(
                        ui.box({
                            key: `rs-${seg.cat}`,
                            grow: seg.value,
                            h: 4,
                            radius: 1,
                            fill: seg.cat === "unattributed" ? "surface-3" : hi ? "surface-inverse" : palette.cat(pal, seg.cat).dotHex,
                            opacity: dim ? (railMode === 2 ? 0.36 : 0.28) : hi ? 1 : 0.92,
                        })
                    );
                }
                if (derived.railRemFree > 0) segNodes.push(ui.spacer({ grow: derived.railRemFree }));
                return ui.frame(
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
                        derived.hasNotch && ui.row({ pin: { left: 0, right: 0, top: 0, bottom: 0 }, align: "center" }, [
                            ui.spacer({ grow: derived.notchRatio }),
                            ui.box({ key: "rs-notch", w: 1.5, h: 8, radius: 0.75, fill: "text-faint", opacity: 0.85, shrink: false }),
                            ui.spacer({ grow: Math.max(0.001, 1 - derived.notchRatio) }),
                        ]),
                    ])
                );
            });
        } else {
            railNode = view.Memo("ctx-rail-empty", pal.key, () =>
                ui.box({ w: "full", h: 4, radius: 1.5, fill: "surface-2", shrink: false })
            );
        }

        const headCache = stackCache
            ? view.Memo("ctx-head-cache", `${snap.rev}:${pal.key}:${localeId}:${cacheActive ? 1 : 0}`, () => {
                const warnTag = snap.overflow ? ui.text("Over limit", { ...MICRO, color: "status-danger-strong", noWrap: true }) : null;
                return ui.row({ w: "full", align: "center", justify: "between", gap: 6 }, compact([buildCacheBtn(env, view, snap, cacheActive, cacheLow, true), warnTag]));
            })
            : null;

        const header = ui.col({ key: "u-head", w: "full", gap: stackCache ? 6 : 8 }, compact([headTop, railNode, headCache]));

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
            if (showMap) {
                body.push(buildMap(env, view, pal, snap, innerW, smallSet, sel, hov, sheenImg, hatchImg));
            } else if (derived.suppressed) {
                body.push(
                    view.Memo("ctx-mismatch", `${snap.rev}:${pal.key}`, () =>
                        ui.col(
                            { w: "full", minW: 0, px: 12, py: 8, radius: 6, fill: "surface-1", border: "border-base", borderWidth: 0.5 },
                            [ui.text(`Estimates exceed model total by ${snap.reconcile.overPct}%. Showing unscaled counts.`, { ...MICRO, color: "status-warning", wrap: true, w: "full", minW: 0, shrink: true })]
                        )
                    )
                );
            }

            if (snap.reconcile.kind === "drift") {
                body.push(
                    view.Memo("ctx-drift", `${snap.rev}:${pal.key}`, () =>
                        ui.text(`Breakdown scaled down ${snap.reconcile.overPct}% to match provider prompt total (cross-model tokenizer drift).`, { ...MICRO, color: "text-faint", wrap: true, w: "full", minW: 0, shrink: true })
                    )
                );
            }
            if (showSteps) {
                body.push(buildTemporal(env, view, pal, snap, innerW, smallSet, focusKey, dotImg, totalImg));
            }

            const ledgerSection = (key, title, list, sum, includeFooter) => {
                const secHdr = view.Memo(`ctx-lhdr-${key}`, `${snap.rev}:${pal.key}`, () =>
                    ui.row({ w: "full", h: 20, align: "center", justify: "between" }, [
                        ui.text(title, { ...SUB, color: "text-muted" }),
                        ui.text(analyze.fmtTok(sum), { ...MICRO, tabular: true, color: "text-faint" }),
                    ])
                );
                body.push(
                    ui.col({ key, w: "full", gap: 4 }, [
                        secHdr,
                        buildLedgerCard(env, view, pal, snap, derived, list, innerW, includeFooter, sel, hov, hatchImg),
                    ])
                );
            };
            if (derived.sessionBuckets.length > 0) ledgerSection("sec-sess", "Session", derived.sessionBuckets, derived.sessionSum, derived.setupBuckets.length === 0);
            if (derived.setupBuckets.length > 0) ledgerSection("sec-setup", "Setup & rules", derived.setupBuckets, derived.setupSum, true);
        }

        return ui.col(
            { key: "session-usage-content", w: "full", px: padX, pt: 10, pb: 18, gap: 9 },
            [header].concat(body)
        );
    });

    return ui.col({ key: "context-tab", w: "full", h: "full", pt: props.placement === "mobile" ? 0 : 6 }, [
        ui.col({ key: "context-scroll", w: "full", grow: 1, minH: 0, scrollY: true }, [contentNode]),
    ]);
}

module.exports = {
    newState,
    panel,
    rawDialog: (env, view) => getRawModal().rawDialog(env, view),
    closeRawModal: (env) => {
        if (_rawModal !== null) {
            _rawModal.closeRawModal(env);
        }
    },
};
