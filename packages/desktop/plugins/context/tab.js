// Unified Context tab in OpenCode v2 / Anomaly design language:
//   1. Header + full-window ShareBar with 85% auto-compact needle tick
//   2. Compact proportional Map inside a recessed 3px-padded `surface-1` tray (`tab_charts.js`)
//   3. Compact temporal strip (`Added` | `Total` | `Cache`) (`tab_charts.js`)
//   4. Full granular Ledger (`Session` vs `Setup & rules`) (`tab_ledger.js`)

const ui = require("@opencode/ui");
const palette = require("./palette");
const sprites = require("./sprites");
const analyze = require("./analyze");
const shared = require("./tab_shared");
const charts = require("./tab_charts");
const ledger = require("./tab_ledger");

const {
    LINE,
    LINE_MED,
    SUB,
    MICRO,
    SESSION_SET,
    SETUP_SET,
    CAT_ICON,
    HOVER_IDLE,
    compact,
    rText,
    fmtNum,
    inlineDot,
    bump,
    hoverId,
    stepHover,
    runHoverEffects,
    clearHover,
    computeSmallSet,
    focusMatches,
} = shared;

let _exporter = null;
function getExporter() {
    return _exporter || (_exporter = require("./export.js"));
}

let _rawModal = null;
function getRawModal() {
    if (_rawModal === null) {
        _rawModal = require("./raw_modal.js").create({
            CAT_ICON,
            SUB,
            rText,
            compact,
            bump,
            fmtNum,
            HOVER_IDLE,
            hoverId,
            stepHover,
            runHoverEffects,
            clearHover,
        });
    }
    return _rawModal;
}

function openRawModal(env, sid, item) {
    getRawModal().openRawModal(env, sid, item);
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
    const activeTok = snap.measured > 0 ? snap.measured : snap.estTotal;
    const isEst = !(snap.measured > 0) && snap.estTotal > 0;
    const denom = Math.max(1, activeTok);
    const suppressed = snap.reconcile.kind === "mismatch";
    const useDisp = snap.measured > 0 && !suppressed;
    const railDenom = snap.limit && snap.limit > 0 ? Math.max(snap.limit, activeTok) : Math.max(1, activeTok);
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
    const hasUnattrTile = snap.unattributedTok > 0 && snap.unattributedTok / denom >= 0.015;
    const showCache = snap.measured > 0 && (snap.cacheStepCount > 1 || snap.cacheRead > 0);
    const cacheLow = snap.cacheStepCount >= 3 && snap.sessCachePct < 50;

    const d = {
        snap,
        smallSet,
        activeTok,
        isEst,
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

// ============================================================================
// MAIN UNIFIED PANEL
// ============================================================================
function buildCacheHelp(env, snap) {
    const I18n = env.I18n;
    const scope = I18n.T(snap.compacted ? "tab.cache.scope.compaction" : "tab.cache.scope.session");
    const requests = I18n.T("tab.cache.request", { count: snap.cacheStepCount });
    const header = I18n.T("tab.cache.helpHeader", { scope, requests });
    const breakdown = compact([
        I18n.T("tab.cache.read", { tokens: fmtNum(env, snap.sessCacheRead) }),
        I18n.T("tab.cache.fresh", { tokens: fmtNum(env, snap.sessCacheIn) }),
        snap.sessCacheWrite > 0 && I18n.T("tab.cache.write", { tokens: analyze.fmtTok(snap.sessCacheWrite) }),
    ]).join(" \u00b7 ");
    const lastLine = snap.cacheMissCount > 0
        ? I18n.T("tab.cache.lastRequestMiss", { pct: snap.cachePct, misses: I18n.T("tab.cache.miss", { count: snap.cacheMissCount }) })
        : I18n.T("tab.cache.lastRequest", { pct: snap.cachePct });
    return `${header}\n${breakdown}\n${lastLine}`;
}

function buildCacheBtn(env, view, snap, cacheActive, cacheLow, compactRow) {
    const label = env.I18n.T("tab.cacheHit", { pct: snap.sessCachePctText });
    return ui.row(
        {
            key: "u-cache-btn",
            role: "button",
            h: compactRow ? 18 : 22,
            px: compactRow ? 0 : 5,
            radius: 4,
            align: "center",
            hover: "surface-hover",
            hoverTransition: 0.18,
            label,
            help: buildCacheHelp(env, snap),
            onPress: view.Handler(() => {
                env.state.timeMode = cacheActive ? "added" : "cache";
                bump(env);
            }),
        },
        [
            ui.text(label, {
                ...(compactRow ? MICRO : LINE),
                tabular: true,
                color: cacheLow ? "status-warning" : cacheActive ? "text-chrome" : "text-faint",
                opacity: cacheActive ? 1 : 0.78,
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

    const isMobile = props.placement === "mobile";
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
    const showMap = showContent && !derived.suppressed && derived.activeTok > 0;
    const showSteps = showContent && snap.steps.length > 0;
    const needHatch = showContent && ((showMap && derived.hasUnattrTile) || derived.hasOtherRow);
    const sheenImg = showMap ? readyImageInfo(env, "shared-sheen", sprites.sheenState(env.Images, env.state.cache, pal)) : null;
    const hatchImg = needHatch ? readyImageInfo(env, "shared-hatch", sprites.hatchState(env.Images, env.state.cache, pal)) : null;
    const dotImg = showSteps ? readyImageInfo(env, "shared-dot", sprites.dotMatrixState(env.Images, env.state.cache, pal)) : null;
    const totalImg = showSteps && timeMode === "total"
        ? readyImageInfo(env, "time-total", sprites.totalCurveState(env.Images, env.state.cache, pal, snap.steps, snap.limit, snap.compactionTrigger, snap.rev))
        : null;
    const refreshErr = snap.source !== "error" ? analyze.refreshError(env.state.db, sid) : null;

    // Outer memo short-circuits the entire panel in 1 hit when an update only touched `rawDialog`.
    const outerVer = `${snap.rev}:${refreshErr || ""}:${pal.key}:${localeId}:${isMobile ? 1 : 0}:${padX}:${innerW}:${sel || ""}:${hov || ""}:${timeMode}:${env.state.showAllRev}:${rawOpen ? 1 : 0}:${rawOpening ? 1 : 0}:${exporting ? 1 : 0}:${sheenImg || 0}:${hatchImg || 0}:${dotImg || 0}:${totalImg || 0}`;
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
                const { activeTok, isEst } = derived;
                const prefix = isEst ? "~" : "";
                const activePct = snap.usagePct != null ? snap.usagePct : snap.estPct;
                const pctNum = activePct != null ? activePct : 0;
                const tokCount = snap.limit
                    ? `${prefix}${fmtNum(env, activeTok)} / ${fmtNum(env, snap.limit)}`
                    : `${prefix}${fmtNum(env, activeTok)}`;
                const tokensLine = `${env.I18n.T("usage.tokens")}: ${tokCount}`;
                const heroHelp = activePct != null
                    ? `${env.I18n.T("usage.contextUsed")}: ${prefix}${activePct}%\n${tokensLine}`
                    : tokensLine;
                const warnTag = snap.overflow ? ui.text(env.I18n.T("tab.overLimit"), { ...MICRO, color: "status-danger-strong", noWrap: true }) : null;
                const hGap = (w) => ui.box({ w, h: 1, shrink: false });
                const tokLabel = snap.limit
                    ? (narrowTok ? `${prefix}${analyze.fmtTok(activeTok)}` : `${prefix}${analyze.fmtTok(activeTok)} / ${analyze.fmtTok(snap.limit)}`)
                    : "";
                return ui.row({ w: "full", align: "center", justify: "between", gap: 8 }, [
                    ui.row({ align: "center", gap: 0, help: heroHelp, shrink: true, minW: 0 }, compact([
                        ui.progressCircle({ appearance: "indicator", size: 16, strokeWidth: 2, percentage: pctNum, overlay: "surface-press" }),
                        hGap(7),
                        ui.text(activePct != null ? `${prefix}${activePct}%` : `${prefix}${analyze.fmtTok(activeTok)}`, {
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
                                onPress: sid === "" ? undefined : view.Handler(() => openRawModal(env, sid)),
                            },
                            [ui.text(env.I18n.T("tab.raw"), { size: 11, color: rawOpen ? "text-chrome" : "text-faint", opacity: rawOpening ? 0.45 : 1, noWrap: true })]
                        ),
                        ui.row(
                            {
                                key: "ctx-export",
                                role: "button",
                                h: 24,
                                w: 24,
                                center: true,
                                radius: 4,
                                hover: "surface-hover",
                                hoverTransition: 0.18,
                                label: env.I18n.T("tab.exportJson"),
                                help: env.I18n.T("tab.exportJson"),
                                onPress: exporting || sid === "" ? undefined : view.Handler(() => getExporter().startExport(env, sid, bump)),
                            },
                            [ui.icon("download", { size: 13, color: "icon-weak", opacity: exporting || sid === "" ? 0.45 : 1 })]
                        ),
                    ]),
                ]);
            }
        );

        let railNode;
        if (!derived.suppressed && derived.activeTok > 0) {
            const segs = derived.railSegs;
            let railHiMask = 0;
            if (focusKey != null) {
                for (let i = 0; i < segs.length; i++) {
                    if (focusMatches(focusKey, segs[i].cat, smallSet)) railHiMask |= (1 << i);
                }
            }
            const railMode = focusKey == null ? 0 : (hov ? 2 : 1);
            railNode = view.Memo("ctx-rail", `${snap.rev}:${pal.key}:${localeId}:${railMode}:${railHiMask}`, () => {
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
                        help: snap.compactionTrigger ? env.I18n.T("tab.rail.compactionTrigger", { tokens: analyze.fmtTok(snap.compactionTrigger) }) : undefined,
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
                const warnTag = snap.overflow ? ui.text(env.I18n.T("tab.overLimit"), { ...MICRO, color: "status-danger-strong", noWrap: true }) : null;
                return ui.row({ w: "full", align: "center", justify: "between", gap: 6 }, compact([buildCacheBtn(env, view, snap, cacheActive, cacheLow, true), warnTag]));
            })
            : null;

        const hasPct = snap.usagePct != null || snap.estPct != null;
        const mobileHdr = isMobile
            ? view.Memo("ctx-mobile-hdr", `${pal.key}:${localeId}:${showMap ? 1 : 0}:${hasPct ? 1 : 0}`, () =>
                ui.row({ w: "full", align: "center" }, [
                    ui.text(
                        !showMap && hasPct ? env.I18n.T("usage.contextUsed") : env.I18n.T("tab.title"),
                        { ...SUB, color: "text-muted", noWrap: true }
                    ),
                ])
            )
            : null;

        const header = ui.col({ key: "u-head", w: "full", gap: stackCache ? 6 : 8 }, compact([mobileHdr, headTop, railNode, headCache]));

        // 2. LOADING / ERROR / EMPTY / CONTENT
        const body = [];
        const statusCard = (key, py, gap, children) => ui.col(
            { key, w: "full", py, px: 16, center: true, gap, radius: 6, fill: "bg-base", border: "border-base", borderWidth: 0.5 },
            children
        );
        if (snap.source === "loading") {
            body.push(statusCard("u-loading", 32, 6, [
                ui.text(env.I18n.T("tab.loading"), { ...SUB, color: "text-muted" }),
            ]));
        } else if (snap.source === "error") {
            const retryLabel = env.I18n.T("action.retry");
            body.push(statusCard("u-error", 28, 8, compact([
                ui.text(env.I18n.T("tab.error.title"), { ...LINE_MED, color: "text-chrome" }),
                snap.note && ui.text(analyze.formatError(env, snap.note), { ...MICRO, color: "text-faint", wrap: true, w: "full", minW: 0, shrink: true }),
                ui.row(
                    { role: "button", h: 24, px: 10, center: true, radius: 4, fill: "surface-2", hover: "surface-hover", label: retryLabel, onPress: view.Handler(() => { analyze.retry(env.state.db, sid); bump(env); }) },
                    [ui.text(retryLabel, { ...MICRO, color: "text-chrome" })]
                ),
            ])));
        } else if (snap.reconcile.kind === "no_request" && snap.baseEstTok <= 0) {
            body.push(statusCard(undefined, 32, 4, [
                ui.text(env.I18n.T("tab.empty.title"), { ...LINE_MED, color: "text-chrome" }),
                ui.text(env.I18n.T("tab.empty.description"), { ...SUB, color: "text-muted" }),
            ]));
        } else {
            if (refreshErr) {
                body.push(
                    view.Memo("ctx-refresh-err", `${pal.key}:${localeId}:${refreshErr}`, () => {
                        const retryLabel = env.I18n.T("action.retry");
                        return ui.row(
                            { w: "full", minW: 0, px: 10, py: 6, gap: 8, align: "center", justify: "between", radius: 6, fill: "surface-1", border: "border-base", borderWidth: 0.5 },
                            [
                                ui.text(env.I18n.T("tab.refreshFailed", { error: analyze.formatError(env, refreshErr) }), { ...MICRO, color: "status-warning", wrap: true, w: "full", minW: 0, shrink: true, grow: 1 }),
                                ui.row(
                                    { role: "button", h: 22, px: 8, center: true, radius: 4, fill: "surface-2", hover: "surface-hover", shrink: false, label: retryLabel, onPress: view.Handler(() => { analyze.retry(env.state.db, sid); bump(env); }) },
                                    [ui.text(retryLabel, { ...MICRO, color: "text-chrome", noWrap: true })]
                                ),
                            ]
                        );
                    })
                );
            }
            if (showMap) {
                body.push(charts.buildMap(env, view, pal, localeId, snap, innerW, smallSet, sel, hov, sheenImg, hatchImg));
            } else if (derived.suppressed) {
                body.push(
                    view.Memo("ctx-mismatch", `${snap.rev}:${pal.key}:${localeId}`, () =>
                        ui.col(
                            { w: "full", minW: 0, px: 12, py: 8, radius: 6, fill: "surface-1", border: "border-base", borderWidth: 0.5 },
                            [ui.text(env.I18n.T("warning.mismatch", { pct: snap.reconcile.overPct }), { ...MICRO, color: "status-warning", wrap: true, w: "full", minW: 0, shrink: true })]
                        )
                    )
                );
            }

            if (snap.reconcile.kind === "drift") {
                body.push(
                    view.Memo("ctx-drift", `${snap.rev}:${pal.key}:${localeId}`, () =>
                        ui.text(env.I18n.T("warning.drift", { pct: snap.reconcile.overPct }), { ...MICRO, color: "text-faint", wrap: true, w: "full", minW: 0, shrink: true })
                    )
                );
            }
            if (showSteps) {
                body.push(charts.buildTemporal(env, view, pal, localeId, snap, innerW, smallSet, focusKey, dotImg, totalImg));
            }

            const ledgerSection = (key, titleKey, list, sum, includeFooter) => {
                const secHdr = view.Memo(`ctx-lhdr-${key}`, `${snap.rev}:${pal.key}:${localeId}`, () =>
                    ui.row({ w: "full", h: 20, align: "center", justify: "between" }, [
                        ui.text(env.I18n.T(titleKey), { ...SUB, color: "text-muted" }),
                        ui.text(`${derived.isEst ? "~" : ""}${analyze.fmtTok(sum)}`, { ...MICRO, tabular: true, color: "text-faint" }),
                    ])
                );
                body.push(
                    ui.col({ key, w: "full", gap: 4 }, [
                        secHdr,
                        ledger.buildLedgerCard(env, view, pal, localeId, snap, derived, list, innerW, includeFooter, sel, hov, hatchImg, openRawModal),
                    ])
                );
            };
            if (derived.sessionBuckets.length > 0) ledgerSection("sec-sess", "stats.session", derived.sessionBuckets, derived.sessionSum, derived.setupBuckets.length === 0);
            if (derived.setupBuckets.length > 0) ledgerSection("sec-setup", "ledger.setupAndRules", derived.setupBuckets, derived.setupSum, true);
        }

        return ui.col(
            { key: "session-usage-content", w: "full", px: padX, pt: 10, pb: 18, gap: 9 },
            [header].concat(body)
        );
    });

    return ui.col({ key: "context-tab", w: "full", h: "full", pt: isMobile ? 0 : 6 }, [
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
