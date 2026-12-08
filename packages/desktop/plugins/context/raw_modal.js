// Raw context `x-large` modal: wire-order tape, filterable virtualized rail,
// pinned `All | Input | Output [| Error]` bar, on-demand image previews, and
// non-image media metadata cards.

const ui = require("@opencode/ui");
const palette = require("./palette");
const analyze = require("./analyze");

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

function rowIndexForPart(entries, partIdx) {
    for (let i = 0; i < entries.length; i++) {
        if (entries[i].kind === "item" && entries[i].item.idx === partIdx) return i;
    }
    return undefined;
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
            name: im.name || "image",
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
    if (res && res.ok) {
        const hasImgs = Array.isArray(res.images) && res.images.length > 0;
        const previews = hasImgs ? hydratePreviewImages(env, rm, res.images) : (releaseRawPreviews(env, rm), []);
        const text = res.text !== undefined && res.text !== "" ? res.text : (hasImgs ? "" : "(empty)");
        const sections = Array.isArray(res.sections) && res.sections.length > 0 ? res.sections : null;
        const entry = { text, sections, meta: res.meta || part.meta || "", chars: res.chars || part.chars || 0, hasImgs };
        if (!hasImgs) {
            if (!rm.partCache[part.idx]) {
                rm.partCacheOrder.push(part.idx);
                if (rm.partCacheOrder.length > 8) delete rm.partCache[rm.partCacheOrder.shift()];
            }
            rm.partCache[part.idx] = entry;
        }
        rm.partState = { idx: part.idx, status: "ready", text: entry.text, sections, meta: entry.meta, chars: entry.chars, images: previews };
    } else {
        releaseRawPreviews(env, rm);
        rm.partState = { idx: part.idx, status: "error", text: "", sections: null, meta: "", chars: 0, images: [], error: (res && res.error) || "Could not load part." };
    }
}

function loadRawPart(env, rm, part, scrollIntoView) {
    if (!rm || !part) return;
    rm.selectedIdx = part.idx;
    rm.toolTab = "all";
    rm.toolScrollSec = "input";
    rm.scrollToRow = scrollIntoView && rm.data && Array.isArray(rm.data.items)
        ? rowIndexForPart(buildRailEntries(rm.data.items, rm.filter), part.idx)
        : undefined;

    const cached = rm.partCache[part.idx];
    if (cached && !cached.hasImgs) {
        releaseRawPreviews(env, rm);
        rm.partState = { idx: part.idx, status: "ready", text: cached.text, sections: cached.sections, meta: cached.meta, chars: cached.chars, images: [] };
        rm.partLoading = false;
        S.bump(env);
        return;
    }
    const pSeq = (rm.partSeq = (rm.partSeq || 0) + 1);
    rm.partLoading = true;
    S.bump(env);
    task.spawn(async () => {
        const res = await analyze.fetchItemText(env, rm.sid, part, rm.data && rm.data.throughSeq);
        if (!env.state.rawModal || env.state.rawModal.seq !== rm.seq || rm.partSeq !== pSeq) return;
        rm.partLoading = false;
        applyLoadedPart(env, rm, part, res);
        S.bump(env);
    });
}

function selectPartFromNav(env, rm, target) {
    if (rm.filter !== "all" && rm.filter !== target.slot) rm.filter = "all";
    loadRawPart(env, rm, target, true);
}

function hoverHandler(env, view, rm, idx) {
    return view.Handler((ev) => {
        const next = ev && ev.entered ? idx : (rm.hoveredIdx === idx ? null : rm.hoveredIdx);
        if (next !== rm.hoveredIdx) { rm.hoveredIdx = next; S.bump(env); }
    });
}

function openRawModal(env, sid, targetItem) {
    if (!sid) return;
    const seq = (env.state.rawOpening = (env.state.rawOpening || 0) + 1);
    S.bump(env);
    task.spawn(async () => {
        const idxRes = await analyze.fetchRawIndex(env, sid);
        if (env.state.rawOpening !== seq) return;
        if (!idxRes || !idxRes.ok) {
            env.state.rawOpening = 0;
            S.bump(env);
            env.Toast.Error("Could not open raw context", (idxRes && idxRes.error) || "Request failed.");
            return;
        }
        const items = Array.isArray(idxRes.items) ? idxRes.items : [];
        const picked = items.length > 0 ? (targetItem ? findMatchingRawPart(items, targetItem) : items[0]) : null;
        const partRes = picked ? await analyze.fetchItemText(env, sid, picked, idxRes.throughSeq) : null;
        if (env.state.rawOpening !== seq) return;
        if (env.state.rawModal) releaseRawPreviews(env, env.state.rawModal);

        const scrollRow = picked && targetItem ? rowIndexForPart(buildRailEntries(items, "all"), picked.idx) : undefined;
        const rm = {
            seq,
            sid,
            filter: "all",
            data: idxRes,
            selectedIdx: picked ? picked.idx : 0,
            hoveredIdx: null,
            scrollToRow: scrollRow,
            partSeq: 1,
            partLoading: false,
            partState: null,
            partCache: Object.create(null),
            partCacheOrder: [],
            previewIds: [],
            toolTab: "all",
            toolScrollSec: "input",
        };
        if (picked && partRes) applyLoadedPart(env, rm, picked, partRes);
        env.state.rawOpening = 0;
        env.state.rawModal = rm;
        S.bump(env);
        env.Dialog.Open("raw");
    });
}

function closeRawModal(env) {
    if (env.state.rawModal) {
        releaseRawPreviews(env, env.state.rawModal);
        env.state.rawModal = null;
    }
}

function pillBtn(view, opts, children) {
    const active = !!opts.active;
    const disabled = !!opts.disabled;
    return ui.row(
        {
            key: opts.key,
            role: "button",
            label: opts.label,
            w: opts.w,
            h: opts.h || 26,
            px: opts.px,
            gap: opts.gap || 0,
            center: true,
            radius: opts.radius || 5,
            fill: active ? "surface-2" : undefined,
            opacity: disabled ? (opts.disabledOpacity ?? 0.42) : 1,
            hover: disabled ? undefined : (active ? "surface-2" : "surface-hover"),
            press: disabled ? undefined : "surface-press",
            hoverTransition: opts.transition ?? 0.12,
            onPress: disabled ? undefined : view.Handler(opts.onPress),
        },
        children
    );
}

function buildImagePreviews(env, images) {
    if (!Array.isArray(images) || images.length === 0) return [];
    const cards = [];
    for (let i = 0; i < images.length; i++) {
        const im = images[i];
        if (im.nonImage) {
            const modLbl = im.modality === "pdf" ? "PDF document" : im.modality === "audio" ? "Audio clip" : im.modality === "video" ? "Video clip" : "Binary attachment";
            const subLine = S.compact([im.mime, im.bytes > 0 ? analyze.fmtBytes(im.bytes) : "", "Sent natively as binary part"]).join(" \u00b7 ");
            cards.push(
                ui.row(
                    { key: `rp-media-${i}`, w: "full", px: 14, py: 12, gap: 10, align: "center", fill: "bg-base", radius: 6, border: "border-weak", borderWidth: 0.5 },
                    [
                        ui.icon("file-document", { size: 15, color: "icon-weak" }),
                        ui.col({ grow: 1, shrink: true, minW: 0, gap: 2 }, [
                            ui.text(im.name || modLbl, { size: 12.5, weight: "medium", color: "text-chrome", truncate: true }),
                            ui.text(subLine, { size: 11, tabular: true, color: "text-faint", truncate: true }),
                        ]),
                    ]
                )
            );
            continue;
        }
        const fmt = String(im.mime || "image").replace(/^image\//, "").toUpperCase();
        const st = im.imageId ? env.Images.State(im.imageId) : null;
        const w = (st && st.width) || im.width || 0;
        const h = (st && st.height) || im.height || 0;
        let boxW = 480, boxH = 180;
        if (w > 0 && h > 0) {
            const sc = Math.min(1, 480 / w, 320 / h);
            boxW = Math.max(48, Math.round(w * sc));
            boxH = Math.max(48, Math.round(h * sc));
        }
        const meta = S.compact([im.name, fmt, im.bytes > 0 ? analyze.fmtBytes(im.bytes) : "", w > 0 && h > 0 ? `${w}\u00d7${h}` : ""]).join(" \u00b7 ");
        const body = im.omitted
            ? ui.box({ w: "full", h: 72, center: true, fill: "surface-2", radius: 6 }, [ui.text("Preview skipped (over 4 MB)", { size: 11, color: "text-faint" })])
            : st && st.status === "loaded" && im.imageId
                ? ui.box({ w: "full", py: 10, px: 10, center: true, fill: "bg-base", radius: 6, border: "border-weak", borderWidth: 0.5, clip: true }, [ui.image({ image: im.imageId, w: boxW, h: boxH, fit: "contain", radius: 4 })])
                : st && st.status === "failed"
                    ? ui.box({ w: "full", h: 64, center: true, fill: "surface-2", radius: 6 }, [ui.text("Could not decode image", { size: 11, color: "text-faint" })])
                    : ui.box({ w: "full", h: 120, center: true, fill: "bg-base", radius: 6, border: "border-weak", borderWidth: 0.5 }, [ui.text("Decoding thumbnail\u2026", { size: 11, color: "text-faint" })]);
        cards.push(ui.col({ key: `rp-img-${i}-${im.imageId || 0}`, w: "full", gap: 6 }, [
            body,
            ui.text(meta, { size: 10.5, tabular: true, color: "text-faint", truncate: true }),
        ]));
    }
    return cards;
}

function buildOrderTape(env, view, pal, rm, allItems, totalTok) {
    const safeTot = Math.max(1, totalTok);
    const bins = [];
    const minShare = allItems.length > 180 ? 0.011 : allItems.length > 80 ? 0.006 : 0.003;
    for (const it of allItems) {
        const w = Math.max(1, it.estTok || 0);
        const isSel = it.idx === rm.selectedIdx;
        const prev = bins.length > 0 ? bins[bins.length - 1] : null;
        if (!isSel && prev && !prev.hasSel && prev.slot === it.slot && w / safeTot < minShare && prev.weight / safeTot < minShare * 2.4) {
            prev.weight += w;
            prev.endIdx = it.idx;
            if (w > prev.maxW) { prev.maxW = w; prev.rep = it; }
        } else {
            bins.push({ slot: it.slot, weight: w, maxW: w, startIdx: it.idx, endIdx: it.idx, rep: it, hasSel: isSel });
        }
    }

    const segs = [];
    let prevSlot = null;
    for (let i = 0; i < bins.length; i++) {
        const b = bins[i];
        if (prevSlot !== null && prevSlot !== b.slot) {
            segs.push(ui.box({ key: `rt-div-${i}`, w: 1, h: 12, mx: 2, fill: "border-strong", opacity: 0.7, shrink: false }));
        }
        prevSlot = b.slot;
        const isSel = rm.selectedIdx >= b.startIdx && rm.selectedIdx <= b.endIdx;
        const isHov = rm.hoveredIdx !== null && rm.hoveredIdx >= b.startIdx && rm.hoveredIdx <= b.endIdx;
        const target = b.rep;
        segs.push(
            ui.box({
                key: `rt-b-${i}`,
                role: "button",
                label: target.title,
                grow: b.weight,
                minW: isSel ? 3 : 1.5,
                h: isSel ? 12 : isHov ? 10 : 6,
                radius: 1.5,
                fill: isSel ? "surface-inverse" : palette.cat(pal, target.cat).dotHex,
                opacity: isSel ? 1 : isHov ? 0.96 : rm.hoveredIdx !== null ? 0.22 : 0.46,
                onHover: hoverHandler(env, view, rm, target.idx),
                onPress: view.Handler(() => selectPartFromNav(env, rm, target)),
            })
        );
    }

    const active = allItems[rm.hoveredIdx !== null ? rm.hoveredIdx : rm.selectedIdx] || allItems[0];
    const activeCat = active ? palette.cat(pal, active.cat) : null;
    const offPct = active ? Math.round((active.offsetTok / safeTot) * 100) : 0;

    return ui.col({ w: "full", gap: 6, shrink: false }, [
        ui.frame({ w: "full", h: 12 }, [
            ui.box({ pin: { left: 0, right: 0, top: 3 }, h: 6, radius: 1.5, fill: "surface-2" }),
            ui.row({ pin: { left: 0, right: 0, top: 0, bottom: 0 }, gap: 1, align: "center" }, segs),
        ]),
        ui.row({ w: "full", h: 14, align: "center", justify: "between", gap: 12 }, [
            active
                ? ui.row({ gap: 6, align: "center", shrink: true, minW: 0 }, S.compact([
                    activeCat && ui.box({ w: 5, h: 5, radius: 1.5, fill: activeCat.dotHex, opacity: 0.9, shrink: false }),
                    ui.text(active.title, { size: 11, color: "text-muted", truncate: true, shrink: true, minW: 0 }),
                    active.estTok > 0 && ui.text(analyze.fmtTok(active.estTok), { size: 11, tabular: true, color: "text-faint", noWrap: true }),
                ]))
                : ui.spacer({ grow: 1 }),
            ui.text(active ? `${offPct}%` : "", {
                size: 11,
                tabular: true,
                color: "text-faint",
                noWrap: true,
                help: active ? `Position in sent prompt (~${analyze.fmtTok(active.offsetTok)} tokens before this part)` : undefined,
            }),
        ]),
    ]);
}

function buildToolInfo(inp, out, err, inTok, outTok, errTok) {
    const lines = (s) => (s ? s.split(/\r?\n/).length + Math.floor(s.length / 72) : 1);
    const lIn = lines(inp), lOut = lines(out), lErr = err ? lines(err) : 0;
    const lTot = Math.max(1, lIn + lOut + lErr);
    return { inp, out, err, inTok, outTok, errTok, outFrac: lIn / lTot, errFrac: (lIn + lOut) / lTot };
}

function resolveToolView(ps) {
    if (!ps || ps.status !== "ready" || !Array.isArray(ps.sections) || ps.sections.length === 0) return null;
    const byKind = (k) => ps.sections.find((x) => x && x.kind === k);
    const sIn = byKind("input"), sOut = byKind("output"), sErr = byKind("error");
    return buildToolInfo(
        (sIn && sIn.text) || "",
        (sOut && sOut.text) || "",
        (sErr && sErr.text) || "",
        (sIn && sIn.tokens) || 0,
        (sOut && sOut.tokens) || 0,
        (sErr && sErr.tokens) || 0
    );
}

function rawDialog(env, view) {
    const rm = env.state.rawModal;
    if (!rm || !rm.data) {
        return ui.col({ w: "full", h: "full", center: true }, [
            ui.text("No session selected.", { ...S.SUB, color: "text-faint" }),
        ]);
    }
    const pal = palette.resolve(env.Theme);
    const data = rm.data;
    const allItems = Array.isArray(data.items) ? data.items : [];
    const totalTok = data.totalEstTok || 0;
    const summaryText = `${allItems.length} parts \u00b7 ${data.measuredPrompt > 0 ? analyze.fmtTok(data.measuredPrompt) : `~${analyze.fmtTok(totalTok)}`}`;

    const railEntries = buildRailEntries(allItems, rm.filter);
    const firstItemEntry = railEntries.find((e) => e.kind === "item");
    const renderRailRow = (ri) => {
        const ent = railEntries[ri];
        if (!ent) return ui.box({ w: "full", h: 32 });
        if (ent.kind === "header") {
            const sLabel = ent.slot === "system" ? "System" : ent.slot === "tools" ? "Tools" : "Messages";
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
        const isHov = it.idx === rm.hoveredIdx;
        return ui.row(
            {
                key: ent.key,
                role: "button",
                label: it.title,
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
                ui.text(it.title, { size: 12.5, tracking: -0.02, weight: isSel ? "medium" : "regular", color: isSel ? "text-chrome" : "text-muted", truncate: true, shrink: true, minW: 0, grow: 1 }),
                S.rText(it.estTok > 0 ? analyze.fmtTok(it.estTok) : "\u2014", 36, { size: 11, tabular: true, weight: isSel ? "medium" : "regular", color: isSel ? "text-chrome" : "text-faint", opacity: isSel ? 1 : 0.78, noWrap: true }),
            ]
        );
    };
    const railRowVersions = railEntries.map((ent) =>
        ent.kind === "header"
            ? `h:${ent.count}:${ent.tokens}`
            : `${ent.item.idx === rm.selectedIdx ? 1 : 0}:${ent.item.idx === rm.hoveredIdx ? 1 : 0}`
    );

    const sel = allItems[rm.selectedIdx] || (firstItemEntry ? firstItemEntry.item : null);
    const selSt = sel ? palette.cat(pal, sel.cat) : null;
    const ps = rm.partState && sel && (rm.partState.idx === sel.idx || rm.partLoading) ? rm.partState : null;
    const isSwapping = !!rm.partLoading && (!rm.partState || (sel && rm.partState.idx !== sel.idx));
    const hasPrev = !!(sel && sel.idx > 0);
    const hasNext = !!(sel && sel.idx < allItems.length - 1);

    const toolView = resolveToolView(ps);
    const tMode = toolView ? (rm.toolTab || "all") : "all";
    const copyText = toolView
        ? (tMode === "input" ? toolView.inp : tMode === "output" ? toolView.out : tMode === "error" ? toolView.err : ps.text)
        : (ps && ps.text) || "";
    const imgCards = ps && ps.status === "ready" ? buildImagePreviews(env, ps.images) : [];
    const monoText = (txt, color) => ui.text(txt, { size: 12, mono: true, lineHeight: 20, wrap: true, selectable: true, color });

    let readerBody;
    if (!sel) {
        readerBody = ui.box({ w: "full", grow: 1, center: true }, [ui.text("Select a part to inspect.", { ...S.SUB, color: "text-faint" })]);
    } else if (!ps) {
        readerBody = ui.box({ w: "full", grow: 1, center: true }, [ui.text("Loading\u2026", { ...S.SUB, color: "text-faint" })]);
    } else if (ps.status === "error") {
        readerBody = ui.box({ w: "full", grow: 1, center: true, px: 28 }, [ui.text(ps.error || "Unavailable.", { ...S.SUB, color: "text-muted", wrap: true })]);
    } else if (toolView) {
        let contentNodes;
        if (tMode === "input") {
            contentNodes = [monoText(toolView.inp || "(empty)", "text-chrome")];
        } else if (tMode === "output") {
            contentNodes = S.compact([monoText(toolView.out || "(empty)", "text-chrome"), ...imgCards]);
        } else if (tMode === "error" && toolView.err) {
            contentNodes = [monoText(toolView.err, "status-danger")];
        } else {
            contentNodes = [
                ui.col({ w: "full", gap: 8 }, [ui.text("Input", { size: 11, weight: "medium", color: "text-faint" }), monoText(toolView.inp || "(empty)", "text-chrome")]),
                ui.box({ w: "full", h: 0.5, fill: "border-weak", my: 4 }),
                ui.col({ w: "full", gap: 8 }, [ui.text("Output", { size: 11, weight: "medium", color: "text-faint" }), monoText(toolView.out || "(empty)", "text-muted")]),
                ...imgCards,
            ];
            if (toolView.err) {
                contentNodes.push(
                    ui.box({ w: "full", h: 0.5, fill: "border-weak", my: 4 }),
                    ui.col({ w: "full", gap: 8 }, [ui.text("Error", { size: 11, weight: "medium", color: "status-danger" }), monoText(toolView.err, "status-danger")])
                );
            }
        }
        const scrollHandler = tMode === "all"
            ? view.Handler((ev) => {
                const fy = ev && typeof ev.fy === "number" ? ev.fy : 0;
                const sec = toolView.err && fy >= Math.max(0.05, toolView.errFrac - 0.04)
                    ? "error"
                    : fy >= Math.max(0.05, toolView.outFrac - 0.04) ? "output" : "input";
                if (sec !== rm.toolScrollSec) { rm.toolScrollSec = sec; S.bump(env); }
            })
            : undefined;
        readerBody = ui.col(
            { key: `rp-body-${ps.idx}-${tMode}`, w: "full", grow: 1, minH: 0, scrollY: true, onScroll: scrollHandler, px: 24, py: 18, gap: 12, opacity: isSwapping ? 0.45 : 1 },
            contentNodes
        );
    } else {
        readerBody = ui.col(
            { key: `rp-body-${ps.idx}`, w: "full", grow: 1, minH: 0, scrollY: true, px: 24, py: 18, gap: 14, opacity: isSwapping ? 0.45 : 1 },
            S.compact([ps.text && monoText(ps.text, "text-chrome"), ...imgCards])
        );
    }

    const secTab = (key, id, label, tok, danger) => {
        const active = tMode === id;
        const scrollHere = id !== "all" && tMode === "all" && rm.toolScrollSec === id;
        const fg = danger ? (active || scrollHere ? "status-danger" : "text-faint") : (active || scrollHere ? "text-chrome" : "text-faint");
        return pillBtn(
            view,
            { key, label, h: 22, px: 6, gap: 5, radius: 4, active, transition: 0, onPress: () => { rm.toolTab = id === "all" || active ? "all" : id; S.bump(env); } },
            S.compact([
                ui.text(label, { size: 11, weight: active || scrollHere ? "medium" : "regular", color: fg, noWrap: true }),
                tok > 0 && ui.text(analyze.fmtTok(tok), { size: 10.5, tabular: true, color: "text-faint", opacity: active || scrollHere ? 0.9 : 0.6, noWrap: true }),
            ])
        );
    };

    const stickyBar = toolView
        ? ui.row({ w: "full", h: 32, px: 18, gap: 4, align: "center", fill: "surface-1", shrink: false }, [
            ui.row({ gap: 2, align: "center" }, S.compact([
                secTab("ts-all", "all", "All", 0, false),
                secTab("ts-in", "input", "Input", toolView.inTok, false),
                secTab("ts-out", "output", "Output", toolView.outTok, false),
                toolView.err && secTab("ts-err", "error", "Error", toolView.errTok, true),
            ])),
        ])
        : null;

    const filterTab = (key, id, label, keepSelection) => {
        const active = rm.filter === id;
        return pillBtn(
            view,
            {
                key,
                label,
                px: 8,
                active,
                onPress: () => {
                    rm.filter = id;
                    rm.scrollToRow = keepSelection ? (rowIndexForPart(buildRailEntries(allItems, id), rm.selectedIdx) ?? (id === "all" ? undefined : 0)) : 0;
                    S.bump(env);
                },
            },
            [ui.text(label, { size: 12, tracking: -0.02, weight: active ? "medium" : "regular", color: active ? "text-chrome" : "text-muted", noWrap: true })]
        );
    };

    const stepBtn = (key, label, glyph, enabled, delta) => pillBtn(
        view,
        { key, label, w: 26, disabled: !enabled, disabledOpacity: 0.25, onPress: () => selectPartFromNav(env, rm, allItems[sel.idx + delta]) },
        [ui.text(glyph, { size: 15, color: "text-muted" })]
    );

    const ch = (ps && ps.chars) || (sel && sel.chars) || 0;
    const selSubShort = sel
        ? S.compact([sel.wire, sel.estTok > 0 ? `~${S.fmtNum(env, sel.estTok)} tok` : "request-time"]).join(" \u00b7 ")
        : "";
    const selSubHelp = sel
        ? S.compact([
            ch > 0 ? `${S.fmtNum(env, ch)} chars` : "",
            totalTok > 0 ? `offset ~${S.fmtNum(env, sel.offsetTok)} tok` : "",
            (ps && ps.meta) || sel.meta || "",
        ]).join(" \u00b7 ")
        : undefined;

    return ui.col({ key: "ctx-raw-dlg", w: "full", h: "full" }, [
        ui.dialogHeader({ title: "Raw context", closeLabel: "Close", wrapTitle: false }),
        ui.col({ w: "full", grow: 1, minH: 0, px: 24, pt: 2, pb: 22, gap: 16 }, [
            ui.row({ w: "full", h: 28, align: "center", justify: "between", gap: 12, shrink: false }, [
                ui.row({ gap: 2, align: "center" }, [
                    filterTab("rm-f-all", "all", "All", true),
                    filterTab("rm-f-sys", "system", "System", false),
                    filterTab("rm-f-tls", "tools", "Tools", false),
                    filterTab("rm-f-msg", "messages", "Messages", true),
                ]),
                ui.text(summaryText, { size: 11, tabular: true, color: "text-faint", opacity: 0.8, noWrap: true }),
            ]),
            ui.col({ w: "full", grow: 1, minH: 0, gap: 16 }, [
                buildOrderTape(env, view, pal, rm, allItems, totalTok),
                ui.row({ w: "full", grow: 1, minH: 0, gap: 18 }, [
                    railEntries.length > 0
                        ? ui.virtualList({
                            key: `rr-vlist-${rm.filter}`,
                            w: 276,
                            shrink: false,
                            h: "full",
                            pr: 4,
                            gap: 1,
                            count: railEntries.length,
                            estimatedRowHeight: 32,
                            version: `${rm.seq}:${rm.filter}:${railEntries.length}:${pal.key}`,
                            rowVersions: railRowVersions,
                            rowKey: (ri) => (railEntries[ri] ? railEntries[ri].key : String(ri)),
                            renderRow: renderRailRow,
                            scrollToIndex: rm.scrollToRow,
                        })
                        : ui.box({ w: 276, shrink: false, h: "full", py: 32, center: true }, [
                            ui.text("No parts in this section.", { ...S.SUB, color: "text-faint" }),
                        ]),
                    ui.col(
                        { w: "full", grow: 1, minW: 0, h: "full", radius: 8, fill: "surface-1", border: "border-weak", borderWidth: 0.5, clip: true },
                        S.compact([
                            sel && ui.row(
                                { w: "full", h: 60, pl: 24, pr: 15, gap: 12, align: "center", justify: "between", shrink: false },
                                [
                                    ui.col({ grow: 1, shrink: true, minW: 0, gap: 3 }, [
                                        ui.row({ gap: 8, align: "center" }, S.compact([
                                            selSt && ui.icon(S.CAT_ICON[sel.cat] || "file-document", { size: 13, color: selSt.iconHex }),
                                            ui.text(sel.title, { size: 13.5, tracking: -0.03, weight: "medium", color: "text-chrome", truncate: true, shrink: true, minW: 0 }),
                                        ])),
                                        ui.text(selSubShort, { size: 11, tabular: true, color: "text-faint", truncate: true, shrink: true, minW: 0, help: selSubHelp || undefined }),
                                    ]),
                                    ui.row({ gap: 4, align: "center", shrink: false }, [
                                        stepBtn("rp-prev", "Previous part", "\u2039", hasPrev, -1),
                                        stepBtn("rp-next", "Next part", "\u203a", hasNext, 1),
                                        pillBtn(
                                            view,
                                            {
                                                key: "rp-copy",
                                                label: toolView && tMode !== "all" ? `Copy ${tMode}` : "Copy",
                                                px: 9,
                                                gap: 5,
                                                disabled: !(ps && ps.status === "ready" && copyText),
                                                onPress: () => {
                                                    if (!copyText) return;
                                                    env.System.CopyText(copyText);
                                                    env.Toast.Info(toolView && tMode !== "all" ? `Copied ${tMode}` : "Copied part", sel.title);
                                                },
                                            },
                                            [
                                                ui.icon("copy", { size: 12, color: "icon-weak" }),
                                                ui.text("Copy", { size: 11.5, tracking: -0.01, color: "text-muted", noWrap: true }),
                                            ]
                                        ),
                                    ]),
                                ]
                            ),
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
