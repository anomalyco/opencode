// Raw context `x-large` modal: wire-order tape, filterable virtualized rail,
// pinned `All | Input | Output [| Error]` bar, on-demand image previews, and
// non-image media metadata cards.

const ui = require("@opencode/ui");
const palette = require("./palette");
const analyze = require("./analyze");
const views = require("./raw_modal_views");

let S = null;

function lc(v) {
    return String(v || "").toLowerCase();
}

function findMatchingRawPart(items, target) {
    if (!Array.isArray(items) || items.length === 0 || !target) return items[0] || null;
    const t = target.ref || null;
    const tLbl = lc(target.label || target.title);
    const tCat = String(target.cat || "");

    if (t && t.kind) {
        // Slim `#68429` ItemRef: system | tools | instruction | message | part | compaction
        const src = lc(t.source);
        const name = lc(t.name);
        const mid = t.messageID;
        if (t.kind === "system") {
            return (src && typeof t.index === "number" && items.find((x) => x.slot === "system" && x.ref && lc(x.ref.source) === src && x.ref.index === t.index))
                || ((!src || t.index === 0) && items.find((x) => x.wire === "system[0]"))
                || (src && items.find((x) => x.slot === "system" && ((x.ref && lc(x.ref.source) === src) || lc(x.wire).includes(src))))
                || (name && items.find((x) => x.slot === "system" && lc(x.title).includes(name)))
                || items.find((x) => x.slot === "system")
                || items[0];
        }
        if (t.kind === "tools") {
            return (name && items.find((x) => x.slot === "tools" && ((x.ref && lc(x.ref.name) === name) || lc(x.title).includes(name))))
                || items.find((x) => x.slot === "tools")
                || items[0];
        }
        if (mid) {
            const byMid = items.filter((x) => x.ref && x.ref.messageID === mid);
            if (byMid.length > 0) {
                return (t.partID && byMid.find((x) => x.ref.partID === t.partID))
                    || (typeof t.index === "number" && byMid.find((x) => x.ref.index === t.index))
                    || (t.toolName && byMid.find((x) => x.ref.toolName === t.toolName || lc(x.wire).includes(lc(t.toolName))))
                    || (name && byMid.find((x) => lc(x.ref.name) === name || lc(x.title).includes(name)))
                    || (src && byMid.find((x) => lc(x.ref.source) === src))
                    || (tCat && byMid.find((x) => x.cat === tCat))
                    || byMid.find((x) => x.ref.kind === t.kind)
                    || byMid[0];
            }
        }
        if (t.kind === "instruction") {
            const sys = items.filter((x) => x.slot === "system");
            const hit = (src && typeof t.index === "number" && sys.find((x) => (x.ref && lc(x.ref.source) === src && x.ref.index === t.index) || lc(x.wire).includes(`${src}[${t.index}]`)))
                || (src && name && sys.find((x) => x.ref && lc(x.ref.source) === src && lc(x.ref.name) === name))
                || (tLbl && sys.find((x) => lc(x.title) === tLbl))
                || (tLbl && sys.find((x) => lc(x.title).includes(tLbl)))
                || (name && sys.find((x) => (x.ref && lc(x.ref.name) === name) || lc(x.title).includes(name)))
                || (src && tCat && sys.find((x) => x.cat === tCat && ((x.ref && lc(x.ref.source) === src) || lc(x.wire).includes(src))))
                || (src && sys.find((x) => (x.ref && lc(x.ref.source) === src) || lc(x.wire).includes(src)))
                || (tCat && sys.find((x) => x.cat === tCat));
            if (hit) return hit;
        }
    }

    if (tLbl) {
        const hit = items.find((x) => (!tCat || x.cat === tCat) && lc(x.title) === tLbl)
            || items.find((x) => (!tCat || x.cat === tCat) && lc(x.title).includes(tLbl));
        if (hit) return hit;
    }
    return (tCat && items.find((x) => x.cat === tCat)) || items[0];
}

function buildRailEntries(allItems, filter) {
    const visible = allItems.filter((it) => filter === "all" || it.slot === filter);
    const slotCount = { system: 0, tools: 0, messages: 0 };
    const slotTok = { system: 0, tools: 0, messages: 0 };
    for (const it of allItems) {
        if (slotCount[it.slot] !== undefined) {
            slotCount[it.slot] += 1;
            slotTok[it.slot] += it.estTok || 0;
        }
    }
    const entries = [];
    let lastSlot = null;
    for (let i = 0; i < visible.length; i++) {
        const it = visible[i];
        if (it.slot !== lastSlot) {
            lastSlot = it.slot;
            entries.push({
                kind: "header",
                key: `rr-h-${it.slot}`,
                slot: it.slot,
                first: i === 0,
                count: slotCount[it.slot] || 0,
                tokens: slotTok[it.slot] || 0,
            });
        }
        entries.push({ kind: "item", key: `rr-i-${it.idx}`, item: it });
    }
    return entries;
}

const RAW_HOVER_LEAVE_MS = 60;

function rowIndexForPart(entries, partIdx) {
    for (let i = 0; i < entries.length; i++) {
        if (entries[i].kind === "item" && entries[i].item.idx === partIdx) return i;
    }
    return undefined;
}

function getRailCache(rm, allItems, filter) {
    if (rm._railCache && rm._railCache.filter === filter) return rm._railCache;
    const entries = buildRailEntries(allItems, filter);
    const partToRow = Object.create(null);
    const rowVersions = new Array(entries.length);
    let firstItem = null;
    let hasDupIdx = false;
    for (let i = 0; i < entries.length; i++) {
        const ent = entries[i];
        if (ent.kind === "header") {
            rowVersions[i] = `h:${ent.count}:${ent.tokens}`;
        } else {
            const idx = ent.item.idx;
            if (!firstItem) firstItem = ent.item;
            if (partToRow[idx] !== undefined) hasDupIdx = true;
            else partToRow[idx] = i;
            rowVersions[i] = 0;
        }
    }
    const cache = { filter, entries, firstItem, partToRow, hasDupIdx, rowVersions, prevSelRow: -1, prevHovRow: -1 };
    rm._railCache = cache;
    return cache;
}

function syncRailVersions(rc, selectedIdx, hoveredIdx) {
    const rv = rc.rowVersions;
    if (rc.hasDupIdx) {
        for (let i = 0; i < rc.entries.length; i++) {
            const ent = rc.entries[i];
            if (ent.kind === "item") {
                const isSel = ent.item.idx === selectedIdx ? 1 : 0;
                const isHov = hoveredIdx !== null && ent.item.idx === hoveredIdx ? 2 : 0;
                rv[i] = isSel | isHov;
            }
        }
        return { curSelRow: selectedIdx, curHovRow: hoveredIdx !== null ? hoveredIdx : -1 };
    }
    if (rc.prevSelRow >= 0 && rc.prevSelRow < rv.length) rv[rc.prevSelRow] = 0;
    if (rc.prevHovRow >= 0 && rc.prevHovRow < rv.length) rv[rc.prevHovRow] = 0;
    const rawSel = rc.partToRow[selectedIdx];
    const rawHov = hoveredIdx !== null ? rc.partToRow[hoveredIdx] : undefined;
    const curSelRow = rawSel !== undefined ? rawSel : -1;
    const curHovRow = rawHov !== undefined ? rawHov : -1;
    if (curSelRow >= 0) rv[curSelRow] = 1;
    if (curHovRow >= 0) rv[curHovRow] = curHovRow === curSelRow ? 3 : 2;
    rc.prevSelRow = curSelRow;
    rc.prevHovRow = curHovRow;
    return { curSelRow, curHovRow };
}

function releaseRawPreviews(env, rm) {
    if (!rm || !Array.isArray(rm.previewIds) || rm.previewIds.length === 0) return;
    for (const id of rm.previewIds) {
        if (id) { try { env.Images.Release(id); } catch (_e) {} }
    }
    rm.previewIds = [];
}

function hydratePreviewImages(env, rm, rawImages) {
    releaseRawPreviews(env, rm);
    if (!Array.isArray(rawImages) || rawImages.length === 0) return [];
    const out = [];
    for (const im of rawImages) {
        if (!im) continue;
        let imageId = null;
        if (!im.nonImage && !im.omitted && typeof im.dataUrl === "string" && im.dataUrl.length > 0) {
            try { imageId = env.Images.Load(im.dataUrl, { maxSize: 800 }) || null; }
            catch (_e) { try { imageId = env.Images.Load(im.dataUrl) || null; } catch (_e2) {} }
            if (imageId) rm.previewIds.push(imageId);
        }
        out.push({
            name: im.name || "",
            mime: im.mime || "image",
            bytes: im.bytes || 0,
            width: im.width || 0,
            height: im.height || 0,
            omitted: !!im.omitted,
            nonImage: !!im.nonImage,
            modality: im.modality || "",
            imageId,
        });
    }
    return out;
}

function applyLoadedPart(env, rm, part, res) {
    rm.partRev = (rm.partRev || 0) + 1;
    if (res && res.ok) {
        const hasImgs = Array.isArray(res.images) && res.images.length > 0;
        const previews = hasImgs ? hydratePreviewImages(env, rm, res.images) : (releaseRawPreviews(env, rm), []);
        const text = res.text !== undefined && res.text !== "" ? res.text : "";
        const sections = Array.isArray(res.sections) && res.sections.length > 0 ? res.sections : null;
        const toolView = views.computeToolView(sections);
        const entry = { text, sections, toolView, meta: res.meta || part.meta || "", chars: res.chars || part.chars || 0, hasImgs };
        if (!hasImgs) {
            if (!rm.partCache[part.idx]) {
                rm.partCacheOrder.push(part.idx);
                if (rm.partCacheOrder.length > 8) delete rm.partCache[rm.partCacheOrder.shift()];
            }
            rm.partCache[part.idx] = entry;
        }
        rm.partState = { idx: part.idx, status: "ready", text: entry.text, sections, toolView, meta: entry.meta, chars: entry.chars, images: previews };
    } else {
        releaseRawPreviews(env, rm);
        rm.partState = { idx: part.idx, status: "error", text: "", sections: null, toolView: null, meta: "", chars: 0, images: [], error: (res && res.error) || "" };
    }
}

function loadRawPart(env, rm, part, scrollIntoView) {
    if (!rm || !part || env.state.rawModal !== rm) return;
    rm.selectedIdx = part.idx;
    rm.toolTab = "all";
    rm.toolScrollSec = "input";
    if (scrollIntoView && rm.data && Array.isArray(rm.data.items)) {
        const rc = getRailCache(rm, rm.data.items, rm.filter);
        rm.scrollToRow = rc.partToRow[part.idx];
    } else {
        rm.scrollToRow = undefined;
    }

    const pSeq = (rm.partSeq = (rm.partSeq || 0) + 1);
    const cached = rm.partCache[part.idx];
    if (cached && !cached.hasImgs) {
        releaseRawPreviews(env, rm);
        rm.partRev = (rm.partRev || 0) + 1;
        rm.partState = { idx: part.idx, status: "ready", text: cached.text, sections: cached.sections, toolView: cached.toolView, meta: cached.meta, chars: cached.chars, images: [] };
        rm.partLoading = false;
        S.bump(env);
        return;
    }
    rm.partLoading = true;
    S.bump(env);
    task.spawn(async () => {
        const res = await analyze.fetchItemText(env, rm.sid, part, rm.data && rm.data.throughSeq);
        if (env.state.rawModal !== rm || rm.partSeq !== pSeq) return;
        rm.partLoading = false;
        applyLoadedPart(env, rm, part, res);
        S.bump(env);
    });
}

function selectPartFromNav(env, rm, target) {
    if (env.state.rawModal !== rm) return;
    if (rm.filter !== "all" && rm.filter !== target.slot) {
        S.clearHover(rm);
        rm.filter = "all";
    }
    loadRawPart(env, rm, target, true);
}

function applyRawHover(env, rm, event) {
    if (env.state.rawModal !== rm) return;
    const res = S.stepHover(rm.hover, event);
    rm.hover = res.state;
    const redraw = S.runHoverEffects(
        rm,
        res.effects,
        (leaving) => {
            if (env.state.rawModal !== rm) return;
            const exp = S.stepHover(rm.hover, { type: "expire", id: leaving });
            rm.hover = exp.state;
            if (S.runHoverEffects(rm, exp.effects)) S.bump(env);
        },
        RAW_HOVER_LEAVE_MS
    );
    if (redraw) S.bump(env);
}

function hoverHandler(env, view, rm, idx) {
    return view.Handler((ev) => {
        applyRawHover(env, rm, ev && ev.entered ? { type: "enter", id: idx } : { type: "leave", id: idx });
    });
}

function openRawModal(env, sid, targetItem) {
    if (!sid) return;
    // Monotonic `rawOpenSeq` never resets to 0 so `rm.seq` memo keys stay unique across close+reopen.
    const seq = (env.state.rawOpenSeq = (env.state.rawOpenSeq || 0) + 1);
    env.state.rawOpening = seq;
    S.bump(env);
    task.spawn(async () => {
        const idxRes = await analyze.fetchRawIndex(env, sid);
        if (env.state.rawOpening !== seq) return;
        if (!idxRes || !idxRes.ok) {
            env.state.rawOpening = 0;
            S.bump(env);
            env.Toast.Error(
                env.I18n.T("rawModal.error.openTitle"),
                idxRes && idxRes.error ? analyze.formatError(env, idxRes.error) : env.I18n.T("rawModal.error.requestFailed")
            );
            return;
        }
        const items = Array.isArray(idxRes.items) ? idxRes.items : [];
        const picked = items.length > 0 ? (targetItem ? findMatchingRawPart(items, targetItem) : items[0]) : null;
        const partRes = picked ? await analyze.fetchItemText(env, sid, picked, idxRes.throughSeq) : null;
        if (env.state.rawOpening !== seq) return;
        if (env.state.rawModal) {
            S.clearHover(env.state.rawModal);
            releaseRawPreviews(env, env.state.rawModal);
        }

        const rm = {
            seq,
            sid,
            filter: "all",
            data: idxRes,
            selectedIdx: picked ? picked.idx : 0,
            hover: S.HOVER_IDLE,
            scrollToRow: undefined,
            partSeq: 1,
            partRev: 0,
            partLoading: false,
            partState: null,
            partCache: Object.create(null),
            partCacheOrder: [],
            previewIds: [],
            toolTab: "all",
            toolScrollSec: "input",
            _railCache: null,
            _tapeCache: null,
        };
        if (picked && targetItem) {
            rm.scrollToRow = getRailCache(rm, items, "all").partToRow[picked.idx];
        }
        if (picked && partRes) applyLoadedPart(env, rm, picked, partRes);
        env.state.rawOpening = 0;
        env.state.rawModal = rm;
        S.bump(env);
        env.Dialog.Open("raw");
    });
}

function closeRawModal(env) {
    if (env.state.rawModal) {
        S.clearHover(env.state.rawModal);
        releaseRawPreviews(env, env.state.rawModal);
        env.state.rawModal = null;
        S.bump(env);
    }
}

function rawDialog(env, view) {
    const rm = env.state.rawModal;
    const localeId = env.I18n.Locale().id;
    if (!rm || !rm.data) {
        return ui.col({ w: "full", h: "full", center: true }, [
            ui.text(env.I18n.T("rawModal.noSession"), { ...S.SUB, color: "text-faint" }),
        ]);
    }
    const pal = palette.resolve(env.Theme);
    const data = rm.data;
    const allItems = Array.isArray(data.items) ? data.items : [];
    const totalTok = data.totalEstTok || 0;
    const hovIdx = S.hoverId(rm.hover);

    const rc = getRailCache(rm, allItems, rm.filter);
    const railEntries = rc.entries;
    const { curSelRow, curHovRow } = syncRailVersions(rc, rm.selectedIdx, hovIdx);

    const railNode = view.Memo(
        `rm-rail-${rm.filter}`,
        `${rm.seq}:${rm.filter}:${pal.key}:${localeId}:${curSelRow}:${curHovRow}:${rm.scrollToRow ?? -1}`,
        () => {
            if (railEntries.length === 0) {
                return ui.box({ w: 276, shrink: false, h: "full", py: 32, center: true }, [
                    ui.text(env.I18n.T("rawModal.noParts"), { ...S.SUB, color: "text-faint" }),
                ]);
            }
            const renderRailRow = (ri) => {
                const ent = railEntries[ri];
                if (!ent) return ui.box({ w: "full", h: 32 });
                if (ent.kind === "header") {
                    const sLabel = env.I18n.T(ent.slot === "system" ? "category.system" : ent.slot === "tools" ? "rawModal.slot.tools" : "category.messages");
                    return ui.row(
                        { key: ent.key, w: "full", h: ent.first ? 28 : 40, pt: ent.first ? 0 : 12, pb: 2, px: 8, align: "center", justify: "between", shrink: false },
                        S.compact([
                            ui.text(`${sLabel}  ${ent.count}`, { size: 11, weight: "medium", color: "text-faint" }),
                            ent.tokens > 0 && ui.text(analyze.fmtTok(ent.tokens), { size: 11, tabular: true, color: "text-faint" }),
                        ])
                    );
                }
                const it = ent.item;
                const isSel = it.idx === rm.selectedIdx;
                const isHov = it.idx === S.hoverId(rm.hover);
                const title = analyze.itemLabel(env, it);
                return ui.row(
                    {
                        key: ent.key,
                        role: "button",
                        label: title,
                        w: "full",
                        h: 32,
                        px: 8,
                        gap: 9,
                        radius: 6,
                        align: "center",
                        shrink: false,
                        fill: isSel ? "surface-2" : isHov ? "surface-hover" : undefined,
                        hover: isSel ? "surface-2" : "surface-hover",
                        press: "surface-press",
                        hoverTransition: 0,
                        onHover: hoverHandler(env, view, rm, it.idx),
                        onPress: view.Handler(() => loadRawPart(env, rm, it, false)),
                    },
                    [
                        ui.box({ w: 5, h: 5, radius: 1.5, fill: palette.cat(pal, it.cat).dotHex, opacity: isSel || isHov ? 1 : 0.52, shrink: false }),
                        ui.text(title, { size: 12.5, tracking: -0.02, weight: isSel ? "medium" : "regular", color: isSel ? "text-chrome" : "text-muted", truncate: true, shrink: true, minW: 0, grow: 1 }),
                        S.rText(it.estTok > 0 ? analyze.fmtTok(it.estTok) : "\u2014", 36, { size: 11, tabular: true, weight: isSel ? "medium" : "regular", color: isSel ? "text-chrome" : "text-faint", opacity: isSel ? 1 : 0.78, noWrap: true }),
                    ]
                );
            };
            // Wrap `ui.virtualList` so `view.Memo`'s root `.key(...)` does not overwrite `rr-vlist-*`
            // (preserving per-filter `scrollToIndex` tracking in `rune-psychoscript`).
            return ui.col({ w: 276, h: "full", minH: 0, shrink: false }, [
                ui.virtualList({
                    key: `rr-vlist-${rm.filter}`,
                    w: "full",
                    h: "full",
                    pr: 4,
                    gap: 1,
                    count: railEntries.length,
                    estimatedRowHeight: 32,
                    version: `${rm.seq}:${rm.filter}:${railEntries.length}:${pal.key}:${localeId}`,
                    rowVersions: rc.rowVersions,
                    rowKey: (ri) => (railEntries[ri] ? railEntries[ri].key : String(ri)),
                    renderRow: renderRailRow,
                    scrollToIndex: rm.scrollToRow,
                }),
            ]);
        }
    );

    const sel = allItems[rm.selectedIdx] || rc.firstItem || null;
    const ps = rm.partState && sel && (rm.partState.idx === sel.idx || rm.partLoading) ? rm.partState : null;
    const isSwapping = !!rm.partLoading && (!rm.partState || (sel && rm.partState.idx !== sel.idx));
    const toolView = views.resolveToolView(ps);
    const tMode = toolView ? (rm.toolTab || "all") : "all";
    const imgSample = ps && ps.status === "ready" ? views.sampleImageStates(env, ps.images) : { states: null, sig: "" };

    // Entire right-hand reader pane is hover-independent: memoized so sweeping the rail or tape
    // never rebuilds/re-wraps large selectable monospace payloads.
    const bodyKey = !sel
        ? "rm-body-empty"
        : !ps
            ? "rm-body-loading"
            : ps.status === "error"
                ? "rm-body-err"
                : toolView
                    ? `rm-body-${ps.idx}-${tMode}`
                    : `rm-body-${ps.idx}`;
    const bodyVer = `${rm.seq}:${sel ? sel.idx : -1}:${ps ? rm.partRev : 0}:${tMode}:${isSwapping ? 1 : 0}:${imgSample.sig}:${pal.key}:${localeId}`;
    const readerBody = view.Memo(bodyKey, bodyVer, () => {
        const I18n = env.I18n;
        const bodyAlpha = isSwapping ? 0.45 : 1;
        const monoText = (txt, color) => ui.text(txt, { size: 12, mono: true, lineHeight: 20, wrap: true, selectable: true, color, opacity: bodyAlpha });
        const fmtOrEmpty = (raw) => (raw ? analyze.formatBody(env, raw) : I18n.T("rawModal.empty"));
        if (!sel) {
            return ui.box({ w: "full", grow: 1, center: true }, [ui.text(I18n.T("rawModal.selectPart"), { ...S.SUB, color: "text-faint" })]);
        }
        if (!ps) {
            return ui.box({ w: "full", grow: 1, center: true }, [ui.text(I18n.T("rawModal.loading"), { ...S.SUB, color: "text-faint" })]);
        }
        if (ps.status === "error") {
            return ui.box({ w: "full", grow: 1, center: true, px: 28 }, [ui.text(ps.error ? analyze.formatError(env, ps.error) : I18n.T("rawModal.error.loadPart"), { ...S.SUB, color: "text-muted", wrap: true })]);
        }
        const imgCards = views.buildImagePreviews(env, S, ps.images, imgSample.states, bodyAlpha);
        if (toolView) {
            let contentNodes;
            if (tMode === "input") {
                contentNodes = [monoText(fmtOrEmpty(toolView.inp), "text-chrome")];
            } else if (tMode === "output") {
                contentNodes = S.compact([monoText(fmtOrEmpty(toolView.out), "text-chrome"), ...imgCards]);
            } else if (tMode === "error" && toolView.err) {
                contentNodes = [monoText(analyze.formatBody(env, toolView.err), "status-danger")];
            } else {
                contentNodes = [
                    ui.col({ w: "full", gap: 8 }, [ui.text(I18n.T("rawModal.section.input"), { size: 11, weight: "medium", color: "text-faint", opacity: bodyAlpha }), monoText(fmtOrEmpty(toolView.inp), "text-chrome")]),
                    ui.box({ w: "full", h: 0.5, fill: "border-weak", opacity: bodyAlpha, my: 4 }),
                    ui.col({ w: "full", gap: 8 }, [ui.text(I18n.T("rawModal.section.output"), { size: 11, weight: "medium", color: "text-faint", opacity: bodyAlpha }), monoText(fmtOrEmpty(toolView.out), "text-muted")]),
                    ...imgCards,
                ];
                if (toolView.err) {
                    contentNodes.push(
                        ui.box({ w: "full", h: 0.5, fill: "border-weak", opacity: bodyAlpha, my: 4 }),
                        ui.col({ w: "full", gap: 8 }, [ui.text(I18n.T("rawModal.section.error"), { size: 11, weight: "medium", color: "status-danger", opacity: bodyAlpha }), monoText(analyze.formatBody(env, toolView.err), "status-danger")])
                    );
                }
            }
            const scrollHandler = tMode === "all"
                ? view.Handler((ev) => {
                    if (env.state.rawModal !== rm) return;
                    const fy = ev && typeof ev.fy === "number" ? ev.fy : 0;
                    const sec = toolView.err && fy >= Math.max(0.05, toolView.errFrac - 0.04)
                        ? "error"
                        : fy >= Math.max(0.05, toolView.outFrac - 0.04) ? "output" : "input";
                    if (sec !== rm.toolScrollSec) { rm.toolScrollSec = sec; S.bump(env); }
                })
                : undefined;
            return ui.col(
                { key: `rp-body-${ps.idx}-${tMode}`, w: "full", grow: 1, minH: 0, scrollY: true, onScroll: scrollHandler, px: 24, py: 18, gap: 12 },
                contentNodes
            );
        }
        const plainBody = ps.text ? analyze.formatBody(env, ps.text) : (imgCards.length === 0 ? I18n.T("rawModal.empty") : "");
        return ui.col(
            { key: `rp-body-${ps.idx}`, w: "full", grow: 1, minH: 0, scrollY: true, px: 24, py: 18, gap: 14 },
            S.compact([plainBody && monoText(plainBody, "text-chrome"), ...imgCards])
        );
    });

    const stickyBar = toolView
        ? view.Memo("rm-sticky-bar", `${rm.seq}:${rm.partRev}:${tMode}:${rm.toolScrollSec}:${pal.key}:${localeId}`, () => {
            const I18n = env.I18n;
            const secTab = (key, id, label, tok, danger) => {
                const active = tMode === id;
                const scrollHere = id !== "all" && tMode === "all" && rm.toolScrollSec === id;
                const fg = danger ? (active || scrollHere ? "status-danger" : "text-faint") : (active || scrollHere ? "text-chrome" : "text-faint");
                return views.pillBtn(
                    view,
                    { key, label, h: 22, px: 6, gap: 5, radius: 4, active, transition: 0, onPress: () => { if (env.state.rawModal !== rm) return; rm.toolTab = id === "all" || active ? "all" : id; S.bump(env); } },
                    S.compact([
                        ui.text(label, { size: 11, weight: active || scrollHere ? "medium" : "regular", color: fg, noWrap: true }),
                        tok > 0 && ui.text(analyze.fmtTok(tok), { size: 10.5, tabular: true, color: "text-faint", opacity: active || scrollHere ? 0.9 : 0.6, noWrap: true }),
                    ])
                );
            };
            return ui.row({ w: "full", h: 32, px: 18, gap: 4, align: "center", shrink: false }, [
                ui.row({ gap: 2, align: "center" }, S.compact([
                    secTab("ts-all", "all", I18n.T("rawModal.filter.all"), 0, false),
                    secTab("ts-in", "input", I18n.T("rawModal.section.input"), toolView.inTok, false),
                    secTab("ts-out", "output", I18n.T("rawModal.section.output"), toolView.outTok, false),
                    toolView.err && secTab("ts-err", "error", I18n.T("rawModal.section.error"), toolView.errTok, true),
                ])),
            ]);
        })
        : null;

    const readerHeader = sel
        ? view.Memo(
            "rm-reader-hdr",
            `${rm.seq}:${sel.idx}:${ps ? rm.partRev : 0}:${tMode}:${pal.key}:${localeId}`,
            () => {
                const I18n = env.I18n;
                const selSt = palette.cat(pal, sel.cat);
                const hasPrev = sel.idx > 0;
                const hasNext = sel.idx < allItems.length - 1;
                const rawCopy = toolView
                    ? (tMode === "input" ? toolView.inp : tMode === "output" ? toolView.out : tMode === "error" ? toolView.err : ps.text)
                    : (ps && ps.text) || "";
                const copyText = rawCopy ? analyze.formatBody(env, rawCopy) : "";
                const copyDisabled = !(ps && ps.status === "ready" && copyText);
                const copyAlpha = copyDisabled ? 0.42 : 1;
                const ch = (ps && ps.chars) || sel.chars || 0;
                const selSubShort = S.compact([
                    sel.wire,
                    sel.estTok > 0 ? I18n.T("rawModal.approxTokens", { tokens: S.fmtNum(env, sel.estTok) }) : I18n.T("rawModal.requestTime"),
                ]).join(" \u00b7 ");
                const selTitle = analyze.itemLabel(env, sel);
                const selSubHelp = S.compact([
                    ch > 0 ? I18n.T("rawModal.chars", { count: Math.round(ch) }) : "",
                    totalTok > 0 ? I18n.T("rawModal.offsetTokens", { tokens: S.fmtNum(env, sel.offsetTok) }) : "",
                    analyze.formatMeta(env, (ps && ps.meta) || sel.meta || "", sel.ref),
                ]).join(" \u00b7 ");
                const stepBtn = (key, label, glyph, enabled, delta) => views.pillBtn(
                    view,
                    { key, label, w: 26, disabled: !enabled, onPress: () => selectPartFromNav(env, rm, allItems[sel.idx + delta]) },
                    [ui.text(glyph, { size: 15, color: "text-muted", opacity: enabled ? 1 : 0.25 })]
                );
                const copyLabelKey = !toolView || tMode === "all"
                    ? "action.copy"
                    : tMode === "input" ? "rawModal.copyInput" : tMode === "output" ? "rawModal.copyOutput" : "rawModal.copyError";
                const copiedKey = !toolView || tMode === "all"
                    ? "rawModal.copiedPart"
                    : tMode === "input" ? "rawModal.copiedInput" : tMode === "output" ? "rawModal.copiedOutput" : "rawModal.copiedError";
                return ui.row(
                    { w: "full", h: 60, pl: 24, pr: 15, gap: 12, align: "center", justify: "between", shrink: false },
                    [
                        ui.col({ grow: 1, shrink: true, minW: 0, gap: 3 }, [
                            ui.row({ gap: 8, align: "center" }, S.compact([
                                selSt && ui.icon(S.CAT_ICON[sel.cat] || "file-document", { size: 13, color: selSt.iconHex }),
                                ui.text(selTitle, { size: 13.5, tracking: -0.03, weight: "medium", color: "text-chrome", truncate: true, shrink: true, minW: 0 }),
                            ])),
                            ui.text(selSubShort, { size: 11, tabular: true, color: "text-faint", truncate: true, shrink: true, minW: 0, help: selSubHelp || undefined }),
                        ]),
                        ui.row({ gap: 4, align: "center", shrink: false }, [
                            stepBtn("rp-prev", I18n.T("rawModal.prevPart"), "\u2039", hasPrev, -1),
                            stepBtn("rp-next", I18n.T("rawModal.nextPart"), "\u203a", hasNext, 1),
                            views.pillBtn(
                                view,
                                {
                                    key: "rp-copy",
                                    label: I18n.T(copyLabelKey),
                                    px: 9,
                                    gap: 5,
                                    disabled: copyDisabled,
                                    onPress: () => {
                                        if (env.state.rawModal !== rm || !copyText) return;
                                        env.System.CopyText(copyText);
                                        env.Toast.Info(env.I18n.T(copiedKey), selTitle);
                                    },
                                },
                                [
                                    ui.icon("copy", { size: 12, color: "icon-weak", opacity: copyAlpha }),
                                    ui.text(I18n.T("action.copy"), { size: 11.5, tracking: -0.01, color: "text-muted", opacity: copyAlpha, noWrap: true }),
                                ]
                            ),
                        ]),
                    ]
                );
            }
        )
        : null;

    const dlgHeader = view.Memo("rm-dlg-hdr", `${pal.key}:${localeId}`, () =>
        ui.dialogHeader({ title: env.I18n.T("rawModal.title"), closeLabel: env.I18n.T("action.close"), wrapTitle: false })
    );

    const filterBar = view.Memo("rm-filter-bar", `${rm.seq}:${rm.filter}:${pal.key}:${localeId}`, () => {
        const I18n = env.I18n;
        const summaryText = `${I18n.T("rawModal.partCount", { count: allItems.length })} \u00b7 ${data.measuredPrompt > 0 ? analyze.fmtTok(data.measuredPrompt) : `~${analyze.fmtTok(totalTok)}`}`;
        const filterTab = (key, id, label, keepSelection) => {
            const active = rm.filter === id;
            return views.pillBtn(
                view,
                {
                    key,
                    label,
                    px: 8,
                    active,
                    onPress: () => {
                        if (env.state.rawModal !== rm) return;
                        S.clearHover(rm);
                        rm.filter = id;
                        rm.scrollToRow = keepSelection ? (getRailCache(rm, allItems, id).partToRow[rm.selectedIdx] ?? (id === "all" ? undefined : 0)) : 0;
                        S.bump(env);
                    },
                },
                [ui.text(label, { size: 12, tracking: -0.02, weight: active ? "medium" : "regular", color: active ? "text-chrome" : "text-muted", noWrap: true })]
            );
        };
        return ui.row({ w: "full", h: 28, align: "center", justify: "between", gap: 12, shrink: false }, [
            ui.row({ gap: 2, align: "center" }, [
                filterTab("rm-f-all", "all", I18n.T("rawModal.filter.all"), true),
                filterTab("rm-f-sys", "system", I18n.T("category.system"), false),
                filterTab("rm-f-tls", "tools", I18n.T("rawModal.slot.tools"), false),
                filterTab("rm-f-msg", "messages", I18n.T("category.messages"), true),
            ]),
            ui.text(summaryText, { size: 11, tabular: true, color: "text-faint", opacity: 0.8, noWrap: true }),
        ]);
    });

    return ui.col({ key: "ctx-raw-dlg", w: "full", h: "full" }, [
        dlgHeader,
        ui.col({ w: "full", grow: 1, minH: 0, px: 24, pt: 2, pb: 22, gap: 16 }, [
            filterBar,
            ui.col({ w: "full", grow: 1, minH: 0, gap: 16 }, [
                views.buildOrderTape(S, env, view, pal, localeId, rm, allItems, totalTok, hovIdx, hoverHandler, selectPartFromNav),
                ui.row({ w: "full", grow: 1, minH: 0, gap: 18 }, [
                    railNode,
                    ui.col(
                        { w: "full", grow: 1, minW: 0, h: "full", radius: 8, fill: "surface-1", border: "border-weak", borderWidth: 0.5, pad: 0.5 },
                        S.compact([
                            readerHeader,
                            sel && ui.box({ w: "full", h: 0.5, fill: "border-weak", shrink: false }),
                            stickyBar,
                            stickyBar && ui.box({ w: "full", h: 0.5, fill: "border-weak", opacity: 0.65, shrink: false }),
                            readerBody,
                        ])
                    ),
                ]),
            ]),
        ]),
    ]);
}

function create(shared) {
    S = shared;
    return { openRawModal, closeRawModal, rawDialog };
}

module.exports = {
    create,
    openRawModal,
    closeRawModal,
    rawDialog,
    findMatchingRawPart,
    buildRailEntries,
    rowIndexForPart,
};
