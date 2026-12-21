// Granular Ledger (`Session` + `Setup & rules` with inline drilldown) for the unified Context tab.
// Dimming is applied directly to leaf icons, text, and pre-blended mini-bar tracks so rows and
// cards never allocate offscreen composite or rounded-clip render passes.

const ui = require("@opencode/ui");
const palette = require("./palette");
const analyze = require("./analyze");
const {
    LINE,
    LINE_MED,
    SUB,
    MICRO,
    DIVIDER,
    DIVIDER_STRONG,
    CAT_ICON,
    SMALL_KEY,
    compact,
    rText,
    subtleHint,
    bump,
    setHover,
    toggleSelect,
    focusMatches,
} = require("./tab_shared");

function buildLedgerCard(env, view, pal, localeId, snap, derived, buckets, innerW, includeFooterRows, sel, hov, hatchImg, openRawModal) {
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
            view.Memo(`ctx-ul-${b.id}`, `${snap.rev}:${pal.key}:${localeId}:${barW}:${wide ? 1 : 0}:${shapeBits}:${rowState}`, () => {
                const st = palette.cat(pal, b.id);
                const ratio = suppressed ? 0 : Math.max(0, Math.min(1, b.displayTok / Math.max(1, denom)));
                const fw = Math.round(ratio * barW);
                const rowCorners = isFirstRow && isLastRow ? [5.5, 5.5, 5.5, 5.5] : isFirstRow ? [5.5, 5.5, 0, 0] : isLastRow ? [0, 0, 5.5, 5.5] : undefined;
                const dimAlpha = dimKind === 2 ? 0.70 : dimKind === 1 ? 0.54 : 1;
                const trackFill = dimKind === 2 ? pal.trackDimHoverHex : dimKind === 1 ? pal.trackDimSelHex : "surface-3";

                let hint = null;
                if (wide) {
                    if (b.id === "codemode" && (b.inTok || 0) + (b.outTok || 0) > 0) {
                        const inP = Math.round(((b.inTok || 0) / ((b.inTok || 0) + (b.outTok || 0))) * 100);
                        hint = subtleHint(env.I18n.T("ledger.inPct", { pct: inP }), dimAlpha);
                    } else if (b.id === "media" && snap.media.count > 0) {
                        hint = subtleHint(`${snap.media.count}${snap.media.bytes > 0 ? ` \u00b7 ${analyze.fmtBytes(snap.media.bytes)}` : ""}`, dimAlpha);
                    }
                }

                const label = analyze.bucketLabel(env, b, palette.catLabel(env, st), snap.media);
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
                            },
                            compact([
                                ui.icon(CAT_ICON[b.id] || "file-document", { size: 13, color: isFocus ? "text-chrome" : st.iconHex, opacity: dimAlpha }),
                                ui.text(label, {
                                    ...(isSel || isSelGroup ? LINE_MED : LINE),
                                    color: "text-chrome",
                                    opacity: dimAlpha,
                                    truncate: true,
                                    shrink: true,
                                    minW: 0,
                                    grow: 1,
                                }),
                                hint,
                                !suppressed && ui.box(
                                    { w: barW, h: 3, radius: 1.5, fill: trackFill, shrink: false },
                                    fw > 0
                                        ? [ui.box({ w: Math.min(barW, Math.max(2, fw)), h: 3, radius: 1.5, fill: isFocus ? "surface-inverse" : st.dotHex, opacity: dimAlpha })]
                                        : []
                                ),
                                rText(analyze.fmtTok(snap.measured > 0 && !suppressed ? b.displayTok : b.estTok), 42, { ...LINE_MED, tabular: true, color: "text-chrome", opacity: dimAlpha, noWrap: true }),
                                rText(suppressed ? "\u2014" : analyze.fmtPct(b.shareUsed), 36, { ...MICRO, tabular: true, color: "text-faint", opacity: dimAlpha, noWrap: true }),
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
                view.Memo(`ctx-ulx-${b.id}`, `${snap.rev}:${pal.key}:${localeId}:${showAll ? 1 : 0}:${expLast ? 1 : 0}`, () => {
                    const list = b.items;
                    const visible = showAll ? list : list.slice(0, 8);
                    const extraCount = Math.max(0, list.length - visible.length);
                    const subNodes = visible.map((it, idx) => {
                        const clickable = !!it.ref;
                        const textLabel = analyze.itemLabel(env, it);
                        return ui.row(
                            {
                                key: `ulxi-${b.id}-${idx}`,
                                role: clickable ? "button" : undefined,
                                label: clickable ? env.I18n.T("ledger.inspectItem", { label: textLabel }) : undefined,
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
                                onPress: clickable ? view.Handler(() => openRawModal(env, snap.sid, it)) : undefined,
                            },
                            compact([
                                ui.text(textLabel, {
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
                        const moreLabel = env.I18n.T("ledger.showMore", { count: extraCount });
                        subNodes.push(subFooter(`ulxm-${b.id}`, moreLabel, "text-faint", () => {
                            env.state.showAllCats[b.id] = true;
                            env.state.showAllRev += 1;
                            bump(env);
                        }, moreLabel));
                    }
                    if (b.count > b.items.length && b.items.length > 0) {
                        subNodes.push(subFooter(
                            `ulxr-${b.id}`,
                            env.I18n.T("ledger.largestOf", { shown: b.items.length, total: b.count }),
                            "text-weak",
                            () => openRawModal(env, snap.sid),
                            env.I18n.T("ledger.viewAllInRaw", { count: b.count })
                        ));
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
        const otherFirst = buckets.length === 0;
        const otherLast = !hasMediaRow && !isSel;
        const otherShape = (otherFirst ? 2 : 0) | (otherLast ? 1 : 0);
        const otherState = (isSel ? 4 : 0) | (isHov ? 2 : 0) | (isDim ? 1 : 0);
        if (rows.length > 0) rows.push(ui.box(DIVIDER_STRONG));
        rows.push(
            view.Memo("ctx-ul-other", `${snap.rev}:${pal.key}:${localeId}:${barW}:${hatchImg || 0}:${otherShape}:${otherState}`, () => {
                const uRatio = snap.unattributedTok / denom;
                const uW = Math.round(uRatio * barW);
                const otherAlpha = isDim ? 0.52 : 1;
                const otherLabel = env.I18n.T("category.unattributed");
                const otherCorners = otherFirst && otherLast
                    ? [5.5, 5.5, 5.5, 5.5]
                    : otherFirst ? [5.5, 5.5, 0, 0] : otherLast ? [0, 0, 5.5, 5.5] : undefined;
                return ui.row(
                    {
                        key: "ul-other",
                        role: "button",
                        w: "full",
                        h: 30,
                        px: 12,
                        gap: 8,
                        align: "center",
                        corners: otherCorners,
                        fill: isSel ? "surface-1" : isHov ? "surface-hover" : undefined,
                        hover: "surface-hover",
                        press: "surface-press",
                        hoverTransition: 0.18,
                        label: otherLabel,
                        onHover: view.Handler((ev) => setHover(env, "unattributed", ev)),
                        onPress: view.Handler(() => toggleSelect(env, "unattributed")),
                    },
                    compact([
                        ui.icon(CAT_ICON.unattributed, { size: 13, color: isSel ? "text-chrome" : "text-muted", opacity: otherAlpha }),
                        ui.text(otherLabel, { ...LINE, color: "text-muted", opacity: otherAlpha, shrink: true, minW: 0, grow: 1 }),
                        ui.box(
                            { w: barW, h: 3, radius: 1.5, fill: isDim ? pal.trackDimOtherHex : "surface-3", shrink: false },
                            uW > 0 && hatchImg
                                ? [ui.image({ image: hatchImg, w: Math.min(barW, Math.max(2, uW)), h: 3, radius: 1.5, fit: "cover", opacity: otherAlpha })]
                                : []
                        ),
                        rText(analyze.fmtTok(snap.unattributedTok), 42, { ...LINE, tabular: true, color: "text-muted", opacity: otherAlpha, noWrap: true }),
                        rText(analyze.fmtPct(uRatio), 36, { ...MICRO, tabular: true, color: "text-faint", opacity: otherAlpha, noWrap: true }),
                    ])
                );
            })
        );
        if (isSel) {
            rows.push(
                view.Memo("ctx-ul-other-x", `${pal.key}:${localeId}:${hasMediaRow ? 1 : 0}`, () => {
                    const note = env.I18n.T("ledger.unattributedNote");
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
            view.Memo("ctx-ul-img", `${snap.rev}:${pal.key}:${localeId}:${wide ? 1 : 0}`, () => {
                const hasDims = snap.media.sampleDims.length > 0;
                const dimTip = hasDims ? ` (${snap.media.sampleDims[0]})` : "";
                const help = hasDims
                    ? env.I18n.T("ledger.imagesOpaqueWithDims", { dims: snap.media.sampleDims[0] })
                    : env.I18n.T("ledger.imagesOpaque");
                return ui.row(
                    { key: "ul-img", w: "full", h: 25, px: 12, gap: 8, align: "center", help },
                    [
                        ui.icon(CAT_ICON.media, { size: 13, color: pal.cats.media.iconHex }),
                        ui.text(env.I18n.T("ledger.imageCount", { count: snap.media.count }), { ...SUB, color: "text-muted", shrink: true, minW: 0, grow: 1 }),
                        ui.text(`${analyze.fmtBytes(snap.media.bytes)}${wide ? dimTip : ""}`, { ...MICRO, tabular: true, color: "text-faint", noWrap: true }),
                    ]
                );
            })
        );
    }

    return ui.col(
        { w: "full", radius: 6, fill: "bg-base", border: "border-base", borderWidth: 0.5, pad: 0.5 },
        rows
    );
}

module.exports = {
    buildLedgerCard,
};
