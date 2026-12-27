// View helpers for the Raw context `x-large` modal: pill buttons, image/media preview cards,
// wire-order tape, and tool section splitting. All opacity dimming stays on leaf nodes and
// padded preview frames omit redundant rounded `clip: true` wrappers.

const ui = require("@opencode/ui");
const palette = require("./palette");
const analyze = require("./analyze");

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
            hover: disabled ? undefined : (active ? "surface-2" : "surface-hover"),
            press: disabled ? undefined : "surface-press",
            hoverTransition: opts.transition ?? 0.12,
            onPress: disabled ? undefined : view.Handler(opts.onPress),
        },
        children
    );
}

// Probes `env.Images.State` once per preview image outside `view.Memo` so `Dep::Image` stays
// registered while off-thread thumbnail decodes settle, returning a compact memo signature.
function sampleImageStates(env, images) {
    if (!Array.isArray(images) || images.length === 0) return { states: null, sig: "" };
    const states = new Array(images.length);
    const parts = new Array(images.length);
    for (let i = 0; i < images.length; i++) {
        const im = images[i];
        if (im && !im.nonImage && im.imageId) {
            const st = env.Images.State(im.imageId);
            states[i] = st;
            parts[i] = st ? `${im.imageId}:${st.status}:${st.width || 0}x${st.height || 0}` : `${im.imageId}:0`;
        } else {
            states[i] = null;
            parts[i] = "n";
        }
    }
    return { states, sig: parts.join(",") };
}

function buildImagePreviews(env, S, images, states, alpha) {
    if (!Array.isArray(images) || images.length === 0) return [];
    const I18n = env.I18n;
    const op = alpha === undefined ? 1 : alpha;
    const cards = [];
    for (let i = 0; i < images.length; i++) {
        const im = images[i];
        if (im.nonImage) {
            const modLbl = I18n.T(
                im.modality === "pdf"
                    ? "rawModal.media.pdf"
                    : im.modality === "audio"
                        ? "rawModal.media.audio"
                        : im.modality === "video"
                            ? "rawModal.media.video"
                            : "rawModal.media.binary"
            );
            const subLine = S.compact([im.mime, im.bytes > 0 ? analyze.fmtBytes(im.bytes) : "", I18n.T("rawModal.media.sentBinary")]).join(" \u00b7 ");
            cards.push(
                ui.row(
                    { key: `rp-media-${i}`, w: "full", px: 14, py: 12, gap: 10, align: "center", fill: "bg-base", radius: 6, border: "border-weak", borderWidth: 0.5 },
                    [
                        ui.icon("file-document", { size: 15, color: "icon-weak", opacity: op }),
                        ui.col({ grow: 1, shrink: true, minW: 0, gap: 2 }, [
                            ui.text(im.name || modLbl, { size: 12.5, weight: "medium", color: "text-chrome", opacity: op, truncate: true }),
                            ui.text(subLine, { size: 11, tabular: true, color: "text-faint", opacity: op, truncate: true }),
                        ]),
                    ]
                )
            );
            continue;
        }
        const fmt = String(im.mime || "image").replace(/^image\//, "").toUpperCase();
        const st = states ? states[i] : null;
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
            ? ui.box({ w: "full", h: 72, center: true, fill: "surface-2", radius: 6 }, [ui.text(I18n.T("rawModal.media.previewSkipped"), { size: 11, color: "text-faint", opacity: op })])
            : st && st.status === "loaded" && im.imageId
                ? ui.box({ w: "full", py: 10, px: 10, center: true, fill: "bg-base", radius: 6, border: "border-weak", borderWidth: 0.5 }, [ui.image({ image: im.imageId, w: boxW, h: boxH, fit: "contain", radius: 4, opacity: op })])
                : st && st.status === "failed"
                    ? ui.box({ w: "full", h: 64, center: true, fill: "surface-2", radius: 6 }, [ui.text(I18n.T("rawModal.media.decodeFailed"), { size: 11, color: "text-faint", opacity: op })])
                    : ui.box({ w: "full", h: 120, center: true, fill: "bg-base", radius: 6, border: "border-weak", borderWidth: 0.5 }, [ui.text(I18n.T("rawModal.media.decoding"), { size: 11, color: "text-faint", opacity: op })]);
        cards.push(ui.col({ key: `rp-img-${i}-${im.imageId || 0}`, w: "full", gap: 6 }, [
            body,
            ui.text(meta, { size: 10.5, tabular: true, color: "text-faint", opacity: op, truncate: true }),
        ]));
    }
    return cards;
}

function getTapeBins(rm, allItems, safeTot) {
    if (rm._tapeCache && rm._tapeCache.selectedIdx === rm.selectedIdx) return rm._tapeCache.bins;
    const bins = [];
    const minShare = allItems.length > 180 ? 0.011 : allItems.length > 80 ? 0.006 : 0.003;
    for (let i = 0; i < allItems.length; i++) {
        const it = allItems[i];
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
    rm._tapeCache = { selectedIdx: rm.selectedIdx, bins };
    return bins;
}

function buildOrderTape(S, env, view, pal, localeId, rm, allItems, totalTok, hovIdx, hoverHandler, selectPartFromNav) {
    const safeTot = Math.max(1, totalTok);
    const bins = getTapeBins(rm, allItems, safeTot);

    let hovBinSig = "-1";
    if (hovIdx !== null) {
        let first = -1;
        let extra = "";
        for (let i = 0; i < bins.length; i++) {
            const b = bins[i];
            if (hovIdx >= b.startIdx && hovIdx <= b.endIdx) {
                if (first === -1) first = i;
                else extra += `,${i}`;
            }
        }
        hovBinSig = first === -1 ? "-2" : extra ? `${first}${extra}` : String(first);
    }

    const tapeBar = view.Memo("rm-rt-bar", `${rm.seq}:${rm.selectedIdx}:${pal.key}:${localeId}:${hovBinSig}`, () => {
        const segs = [];
        let prevSlot = null;
        for (let i = 0; i < bins.length; i++) {
            const b = bins[i];
            if (prevSlot !== null && prevSlot !== b.slot) {
                segs.push(ui.box({ key: `rt-div-${i}`, w: 1, h: 12, mx: 2, fill: "border-strong", opacity: 0.7, shrink: false }));
            }
            prevSlot = b.slot;
            const isSel = rm.selectedIdx >= b.startIdx && rm.selectedIdx <= b.endIdx;
            const isHov = hovIdx !== null && hovIdx >= b.startIdx && hovIdx <= b.endIdx;
            const segState = isSel ? 3 : isHov ? 2 : hovIdx !== null ? 1 : 0;
            const target = b.rep;
            segs.push(
                view.Memo(`rm-rt-${i}`, `${rm.seq}:${rm.selectedIdx}:${pal.key}:${localeId}:${segState}`, () =>
                    ui.box({
                        key: `rt-b-${i}`,
                        role: "button",
                        label: analyze.itemLabel(env, target),
                        grow: b.weight,
                        minW: isSel ? 3 : 1.5,
                        h: isSel ? 12 : isHov ? 10 : 6,
                        radius: 1.5,
                        fill: isSel ? "surface-inverse" : palette.cat(pal, target.cat).dotHex,
                        opacity: isSel ? 1 : isHov ? 0.96 : hovIdx !== null ? 0.22 : 0.46,
                        onHover: hoverHandler(env, view, rm, target.idx),
                        onPress: view.Handler(() => selectPartFromNav(env, rm, target)),
                    })
                )
            );
        }
        return ui.frame({ w: "full", h: 12 }, [
            ui.box({ pin: { left: 0, right: 0, top: 3 }, h: 6, radius: 1.5, fill: "surface-2" }),
            ui.row({ pin: { left: 0, right: 0, top: 0, bottom: 0 }, gap: 1, align: "center" }, segs),
        ]);
    });

    const active = allItems[hovIdx !== null ? hovIdx : rm.selectedIdx] || allItems[0];
    const readout = view.Memo("rm-rt-readout", `${rm.seq}:${active ? active.idx : -1}:${pal.key}:${localeId}`, () => {
        const activeCat = active ? palette.cat(pal, active.cat) : null;
        const offPct = active ? Math.round((active.offsetTok / safeTot) * 100) : 0;
        return ui.row({ w: "full", h: 14, align: "center", justify: "between", gap: 12 }, [
            active
                ? ui.row({ gap: 6, align: "center", shrink: true, minW: 0 }, S.compact([
                    activeCat && ui.box({ w: 5, h: 5, radius: 1.5, fill: activeCat.dotHex, opacity: 0.9, shrink: false }),
                    ui.text(analyze.itemLabel(env, active), { size: 11, color: "text-muted", truncate: true, shrink: true, minW: 0 }),
                    active.estTok > 0 && ui.text(analyze.fmtTok(active.estTok), { size: 11, tabular: true, color: "text-faint", noWrap: true }),
                ]))
                : ui.spacer({ grow: 1 }),
            ui.text(active ? `${offPct}%` : "", {
                size: 11,
                tabular: true,
                color: "text-faint",
                noWrap: true,
                help: active ? env.I18n.T("rawModal.tape.position", { tokens: analyze.fmtTok(active.offsetTok) }) : undefined,
            }),
        ]);
    });

    return ui.col({ w: "full", gap: 6, shrink: false }, [tapeBar, readout]);
}

// Linear in PsychoScript even on non-ASCII / truncated `\u2026` strings (`charCodeAt(i)` is O(N^2)).
function countLines(s) {
    return s ? s.split("\n").length + Math.floor(s.length / 72) : 1;
}

function buildToolInfo(inp, out, err, inTok, outTok, errTok) {
    const lIn = countLines(inp), lOut = countLines(out), lErr = err ? countLines(err) : 0;
    const lTot = Math.max(1, lIn + lOut + lErr);
    return { inp, out, err, inTok, outTok, errTok, outFrac: lIn / lTot, errFrac: (lIn + lOut) / lTot };
}

function computeToolView(sections) {
    if (!Array.isArray(sections) || sections.length === 0) return null;
    let sIn = null, sOut = null, sErr = null;
    for (let i = 0; i < sections.length; i++) {
        const x = sections[i];
        if (!x) continue;
        if (!sIn && x.kind === "input") sIn = x;
        else if (!sOut && x.kind === "output") sOut = x;
        else if (!sErr && x.kind === "error") sErr = x;
    }
    return buildToolInfo(
        (sIn && sIn.text) || "",
        (sOut && sOut.text) || "",
        (sErr && sErr.text) || "",
        (sIn && sIn.tokens) || 0,
        (sOut && sOut.tokens) || 0,
        (sErr && sErr.tokens) || 0
    );
}

function resolveToolView(ps) {
    if (!ps || ps.status !== "ready") return null;
    if (ps.toolView !== undefined) return ps.toolView;
    ps.toolView = computeToolView(ps.sections);
    return ps.toolView;
}

module.exports = {
    pillBtn,
    sampleImageStates,
    buildImagePreviews,
    buildOrderTape,
    computeToolView,
    resolveToolView,
};
