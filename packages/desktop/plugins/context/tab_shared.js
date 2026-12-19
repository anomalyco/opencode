// Shared typography tokens, category metadata, hover state machine, and tiny UI helpers
// used across the unified Context tab modules (`tab.js`, `tab_charts.js`, `tab_ledger.js`,
// and `raw_modal.js`).

const ui = require("@opencode/ui");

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

const SMALL_KEY = "__small";
const HOVER_LEAVE_MS = 115;

// Explicit hover state machine shared with `raw_modal.js`:
//   { kind: "idle" }
//   { kind: "active", id }
//   { kind: "leaving", id, timer }
// Avoids redundant timer churn on duplicate leave events and impossible timer/id pairs.
const HOVER_IDLE = Object.freeze({ kind: "idle" });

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

// Stealthy bare whisper hint beside row labels (no pill box, no loud badge color).
function subtleHint(text, alpha) {
    const mul = alpha === undefined ? 1 : alpha;
    return ui.text(text, {
        size: 11,
        weight: "regular",
        lineHeight: 16,
        tracking: -0.02,
        tabular: true,
        color: "text-faint",
        opacity: 0.72 * mul,
        noWrap: true,
    });
}

function bump(env) {
    env.refresh();
}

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
    const denom = Math.max(1, snap.measured > 0 ? snap.measured : snap.estTotal);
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

module.exports = {
    LINE,
    LINE_MED,
    SUB,
    MICRO,
    DIVIDER,
    DIVIDER_STRONG,
    SESSION_IDS,
    SETUP_IDS,
    SESSION_SET,
    SETUP_SET,
    CAT_ICON,
    SMALL_KEY,
    HOVER_LEAVE_MS,
    HOVER_IDLE,
    compact,
    rText,
    fmtNum,
    inlineDot,
    subtleHint,
    bump,
    hoverId,
    stepHover,
    runHoverEffects,
    clearHover,
    setHover,
    toggleSelect,
    computeSmallSet,
    focusMatches,
};
