// Thin Context API client backed by:
//   - GET /api/experimental/session/:id/context/usage (anomalyco/opencode#68429)
//   - GET /api/experimental/session/:id/context/raw?includePrompt=true
//   - GET /api/session/:id/message/:mid (lazy single-part text & on-demand media)
//
// Pure HTTP client: when an older server returns 404/501, shows an upgrade prompt.

const UPGRADE_SERVER_ERR = "error.upgradeServer";
const ERR_PREVIEW_UNAVAILABLE = "error.previewUnavailable";
const ERR_VERBATIM_UNAVAILABLE = "error.verbatimUnavailable";
const ERR_TOOLS_UNAVAILABLE = "error.toolsUnavailable";
const ERROR_KEYS = new Set([UPGRADE_SERVER_ERR, ERR_PREVIEW_UNAVAILABLE, ERR_VERBATIM_UNAVAILABLE, ERR_TOOLS_UNAVAILABLE]);
const CATS = ["compaction", "codemode", "files", "shell", "agents", "media", "skills", "agents_global", "agents_local", "mcp", "cm_catalog", "baseline", "reasoning", "chat", "notices"];
const CAT_SET = new Set(CATS);
const MAX_TEXT = 120000;
const MAX_IMG_BYTES = 4 * 1024 * 1024;
const ENCRYPTED_THINKING = "\u0000__ctx:encryptedThinking__";
const TRUNCATED_MARK = "\n\n\u0000__ctx:truncated__";
const NON_IMG_MIME_RE = /^(application\/pdf|pdf|audio|video)/i;
const NON_IMG_EXT_RE = /\.(pdf|mp3|wav|m4a|ogg|flac|mp4|webm|mov)$/i;
const REF_PREFIX_RE = /^ref:\s*/i;
const IMG_PREFIX_RE = /^image\//;

// Bounded caches: active + recent sessions stay warm for instant tab switches without unbounded growth.
const MAX_CACHED_SESSIONS = 6;
const MAX_KNOWN_SEQ = 32;
const BUSY_THROTTLE_MS = 500;
// 1-entry cache for `usage?includeText=true` keyed by `${sessionID}:${throughSeq}`.
let usageTextCache = null;
let activeSid = "";
let snapRevSeq = 0;
const knownSeq = Object.create(null);
const knownSeqOrder = [];
const dbOrder = [];
const fetchCtrl = Object.create(null);

function moveToBack(order, key) {
    const idx = order.indexOf(key);
    if (idx !== -1) order.splice(idx, 1);
    order.push(key);
}

function isRetainedSession(sid) {
    return !activeSid || sid === activeSid || dbOrder.includes(sid);
}

function recordSeq(sid, seq) {
    const prev = knownSeq[sid];
    if (typeof prev === "number" && typeof seq === "number" && seq < prev) return;
    knownSeq[sid] = seq;
    moveToBack(knownSeqOrder, sid);
    while (knownSeqOrder.length > MAX_KNOWN_SEQ) {
        const old = knownSeqOrder.shift();
        if (old !== sid) delete knownSeq[old];
    }
}

function touchDbSession(dbStates, sid) {
    if (!sid) return;
    if (activeSid === sid && dbOrder.length > 0 && dbOrder[dbOrder.length - 1] === sid && dbOrder.length <= MAX_CACHED_SESSIONS) {
        return;
    }
    activeSid = sid;
    moveToBack(dbOrder, sid);
    for (let i = 0; i < dbOrder.length && dbOrder.length > MAX_CACHED_SESSIONS; ) {
        const old = dbOrder[i];
        const entry = dbStates[old];
        const ctrl = fetchCtrl[old];
        if (old === sid || (entry && entry.kind === "loading") || (ctrl && ctrl.inFlight)) {
            i += 1;
            continue;
        }
        dbOrder.splice(i, 1);
        delete dbStates[old];
        if (ctrl) {
            clearFetchTimer(ctrl);
            delete fetchCtrl[old];
        }
        if (usageTextCache && usageTextCache.key.startsWith(`${old}:`)) {
            usageTextCache = null;
        }
    }
}

const num = (v, fb) => (typeof v === "number" && Number.isFinite(v) ? v : fb);
const estSecTok = (s) => (s && s.length > 0 ? Math.max(1, Math.round(s.length / 3.1)) : 0);

function truncateText(str) {
    const s = String(str || "");
    const truncated = s.length > MAX_TEXT;
    return { chars: s.length, truncated, text: truncated ? s.slice(0, MAX_TEXT) + TRUNCATED_MARK : s };
}

function formatError(env, err) {
    if (!err) return "";
    return ERROR_KEYS.has(err) ? env.I18n.T(err) : String(err);
}

function formatBody(env, str) {
    if (!str) return "";
    if (str === ENCRYPTED_THINKING) return env.I18n.T("rawModal.encryptedThinking");
    const hasMark = str.includes(TRUNCATED_MARK);
    return hasMark ? str.split(TRUNCATED_MARK).join(`\n\n${env.I18n.T("rawModal.truncated")}`) : str;
}

const META_KEYS = Object.freeze({
    "live server": "rawModal.meta.liveServer",
    "thinking": "rawModal.meta.thinking",
    "assistant message": "rawModal.meta.assistantMessage",
    "inline skill": "rawModal.meta.inlineSkill",
    "image attachment": "rawModal.meta.imageAttachment",
    "media attachment": "rawModal.meta.mediaAttachment",
    "pdf attachment": "rawModal.media.pdf",
    "audio attachment": "rawModal.media.audio",
    "video attachment": "rawModal.media.video",
    "binary attachment": "rawModal.media.binary",
    "native provider checkpoint": "rawModal.meta.nativeCheckpoint",
    "stored recent context": "rawModal.meta.recentContext",
    "compaction checkpoint summary": "rawModal.meta.compactionSummary",
});
const LIVE_PREFIX = "live server \u00b7 ";
const SER_PREFIX = "serialized into <recent-context> (";

const TOOL_DEFS_RE = /^Tool definitions \((\d+)\)$/;
const TOOL_COUNT_RE = /^(\d+) tools?$/;
const MODEL_SYS_RE = /^Model system prompt \((.+)\)$/;
const AGENT_PROMPT_PREFIX = "Agent prompt: ";

function isToolsEntry(it) {
    return !!it && ((it.ref && it.ref.kind === "tools") || it.id === "tools" || it.wire === "tools.definitions[]");
}

function formatMeta(env, meta, ref) {
    if (!meta) return "";
    if (META_KEYS[meta]) return env.I18n.T(META_KEYS[meta]);
    if (ref && ref.kind === "tools") {
        const m = TOOL_COUNT_RE.exec(meta);
        if (m) return env.I18n.T("rawModal.meta.toolCount", { count: Number(m[1]) });
    }
    if (meta.startsWith(LIVE_PREFIX)) {
        return env.I18n.T("rawModal.meta.liveServerSource", { source: meta.slice(LIVE_PREFIX.length) });
    }
    if (meta.startsWith(SER_PREFIX) && meta.endsWith(")")) {
        return env.I18n.T("rawModal.meta.serializedRecent", { type: meta.slice(SER_PREFIX.length, -1) });
    }
    return meta;
}

// Translates server-emitted structural labels (`packages/core/src/session/context-usage.ts`) only
// when gated on `system` / `tools` refs so user-authored text is never rewritten.
function formatStructuralLabel(env, raw, it) {
    if (isToolsEntry(it)) {
        const m = TOOL_DEFS_RE.exec(raw);
        return m ? env.I18n.T("ledger.item.toolDefinitionsCount", { count: Number(m[1]) }) : raw;
    }
    const ref = it && it.ref;
    if (ref && ref.kind === "system") {
        const src = ref.source || "";
        if (raw === "Base harness prompt" && (!src || src === "core/system")) {
            return env.I18n.T("ledger.item.baseHarnessPrompt");
        }
        if (raw === "Model identity" && (!src || src === "plugin/identity")) {
            return env.I18n.T("ledger.item.modelIdentity");
        }
        if (!src || src === "core/system-model") {
            const m = MODEL_SYS_RE.exec(raw);
            if (m) return env.I18n.T("ledger.item.modelSystemPrompt", { model: m[1] });
        }
        if ((!src || src.startsWith("agent/")) && raw.startsWith(AGENT_PROMPT_PREFIX)) {
            return env.I18n.T("ledger.item.agentPrompt", { agent: raw.slice(AGENT_PROMPT_PREFIX.length) });
        }
    }
    return raw;
}

function itemLabel(env, it) {
    if (!it) return "";
    if (it.labelKey) {
        return it.labelCount != null ? env.I18n.T(it.labelKey, { count: it.labelCount }) : env.I18n.T(it.labelKey);
    }
    const raw = it.label || it.title || "";
    return raw ? formatStructuralLabel(env, raw, it) : "";
}

function fmtTok(n) {
    const abs = Math.abs(n || 0), sign = n < 0 ? "-" : "";
    if (abs >= 1000000) {
        const v = abs / 1000000;
        if (v >= 10 || Math.abs(v - Math.round(v)) < 0.004) return `${sign}${Math.round(v)}M`;
        if (v < 2 && Math.abs(v * 10 - Math.round(v * 10)) >= 0.08) return `${sign}${v.toFixed(2)}M`;
        return `${sign}${v.toFixed(1)}M`;
    }
    if (abs >= 10000) return `${sign}${Math.round(abs / 1000)}k`;
    if (abs >= 1000) return `${sign}${(abs / 1000).toFixed(1)}k`;
    return `${sign}${Math.round(abs)}`;
}

function fmtBytes(b) {
    if (b >= 1024 * 1024) return `${(b / (1024 * 1024)).toFixed(1)} MB`;
    if (b >= 1024) return `${Math.round(b / 1024)} KB`;
    return `${Math.round(b || 0)} B`;
}

function fmtPct(ratio) {
    const p = (ratio || 0) * 100;
    if (p <= 0) return "0%";
    if (p < 0.1) return "<0.1%";
    return p < 1 ? `${p.toFixed(1)}%` : `${Math.round(p)}%`;
}

function bucketLabel(env, b, fb, mediaInfo) {
    if (!b) return fb || "";
    if (b.id === "agents_global") {
        return b.count > 1
            ? env.I18n.T("category.agentsGlobalCount", { count: b.count })
            : env.I18n.T("category.agentsGlobal");
    }
    if (b.id === "agents_local") {
        return b.count > 1
            ? env.I18n.T("category.agentsLocalCount", { count: b.count })
            : env.I18n.T("category.agentsLocal");
    }
    if (b.id === "media") {
        const mimes = mediaInfo && Array.isArray(mediaInfo.mimes) ? mediaInfo.mimes : [];
        let hasNonImg = false;
        for (let i = 0; i < mimes.length; i++) {
            if (NON_IMG_MIME_RE.test(String(mimes[i] || ""))) { hasNonImg = true; break; }
        }
        if (!hasNonImg && Array.isArray(b.items)) {
            for (let i = 0; i < b.items.length; i++) {
                const it = b.items[i];
                if (NON_IMG_EXT_RE.test(String((it && it.label) || ""))) { hasNonImg = true; break; }
            }
        }
        return env.I18n.T(hasNonImg ? "category.media" : "category.images");
    }
    return fb || b.id;
}

// Single authoritative reconciliation from measured provider prompt vs unscaled estimate.
function computeReconcile(measured, estTotal) {
    if (measured <= 0) return { reconcile: { kind: "no_request" }, scale: 1, unattributedTok: 0 };
    if (estTotal <= measured) {
        const residualTok = measured - estTotal;
        return { reconcile: { kind: "under", residualTok, residualPct: Math.round((residualTok / measured) * 100) }, scale: 1, unattributedTok: residualTok };
    }
    const over = (estTotal - measured) / measured;
    const overPct = Math.max(1, Math.round(over * 100));
    if (over <= 0.05) return { reconcile: { kind: "tolerance", overPct, scale: measured / estTotal }, scale: measured / estTotal, unattributedTok: 0 };
    if (over <= 0.15) return { reconcile: { kind: "drift", overPct, scale: measured / estTotal }, scale: measured / estTotal, unattributedTok: 0 };
    return { reconcile: { kind: "mismatch", overPct }, scale: 0, unattributedTok: 0 };
}

// Resolves context limit with a host `Models.Get` call only when the server omitted `win.limit`.
// Called on every `load()` before checking the snapshot cache so `Dep::Model` stays registered.
function resolveLimit(win, session, models) {
    const srvLimit = win ? num(win.limit, 0) : 0;
    if (srvLimit > 0) return srvLimit;
    const provider = (win && win.model && win.model.providerID) || (session && (session.usageProviderId || session.providerId)) || null;
    const modelId = (win && win.model && win.model.id) || (session && (session.usageModelId || session.modelId)) || null;
    const catalog = provider && modelId ? models.Get(provider, modelId) : null;
    return catalog && catalog.contextLimit > 0 ? catalog.contextLimit : null;
}

function computeContentSig(o, limit, compactionTrigger, reconcile, unattributedTok, buckets) {
    const parts = [
        `${o.sid}|${o.source}|${o.note || ""}|${o.measured}|${o.estTotal}|${limit || 0}|${compactionTrigger || 0}|${o.compacted ? 1 : 0}|${o.baseEstTok || 0}|${o.lastIn}|${o.lastRead}|${o.lastWrite}|${o.sessIn}|${o.sessRead}|${o.sessWrite}|${o.cacheMissCount}|${o.cacheStepCount}|${unattributedTok}|${reconcile.kind}|${reconcile.overPct || 0}`,
        `${o.media.count}:${o.media.bytes}:${o.media.sampleDims.join(",")}:${o.media.mimes.join(",")}`,
    ];
    for (let i = 0; i < buckets.length; i++) {
        const b = buckets[i];
        parts.push(`B:${b.id}:${b.estTok}:${b.displayTok}:${b.count}:${b.inTok ?? ""}:${b.outTok ?? ""}:${b.items.length}`);
        for (let j = 0; j < b.items.length; j++) {
            const it = b.items[j];
            const r = it.ref;
            const rs = r ? `${r.kind || ""}:${r.messageID || ""}:${r.partID || ""}:${r.toolName || ""}:${r.source || ""}:${r.name || ""}:${r.index ?? ""}:${r.idx ?? ""}` : "";
            parts.push(`I:${it.id || ""}:${it.label || ""}:${it.tokens}:${it.chars}:${it.inTok ?? ""}:${it.outTok ?? ""}:${rs}`);
        }
    }
    for (let i = 0; i < o.steps.length; i++) {
        const st = o.steps[i];
        parts.push(`S:${st.index}:${st.prompt}:${st.delta}:${st.cacheRead}:${st.primaryCat}:${st.label}`);
    }
    return parts.join(";");
}

function finalizeSnapshot(o, win, limit, prevSnap) {
    const srvTrig = win ? num(win.compactionTrigger, 0) : 0;
    const srvRes = win ? num(win.reserve, 0) : 0;
    const compactionTrigger = srvTrig > 0 ? srvTrig : limit ? Math.max(1, limit - (srvRes > 0 ? srvRes : Math.max(16000, Math.round(limit * 0.15)))) : null;

    const { measured, estTotal } = o;
    const { reconcile, scale, unattributedTok } = computeReconcile(measured, estTotal);
    const usedDenom = measured > 0 ? measured : Math.max(1, estTotal);
    const buckets = [];
    for (const b of o.rawBuckets) {
        if (!b || b.estTok <= 0) continue;
        const disp = reconcile.kind === "mismatch" ? 0 : measured > 0 ? Math.round(b.estTok * scale) : b.estTok;
        const shareUsed = (measured > 0 && reconcile.kind !== "mismatch" ? disp : b.estTok) / usedDenom;
        buckets.push({ id: b.id, estTok: b.estTok, displayTok: disp, shareUsed, count: b.count, inTok: b.inTok, outTok: b.outTok, items: b.items });
    }
    buckets.sort((a, b) => b.estTok - a.estTok);

    // Structural deduplication: reuse the previous snapshot (preserving `rev` and object identity)
    // when `/context/usage` returned identical content, so all ~80 `view.Memo`s hit in O(1).
    const contentSig = computeContentSig(o, limit, compactionTrigger, reconcile, unattributedTok, buckets);
    if (prevSnap && prevSnap.contentSig === contentSig) return prevSnap;

    const lastDenom = o.lastIn + o.lastRead + o.lastWrite;
    const cachePct = lastDenom > 0 ? Math.round((o.lastRead / lastDenom) * 100) : (measured > 0 ? Math.round((o.lastRead / measured) * 100) : 0);
    const sessDenom = o.sessIn + o.sessRead + o.sessWrite;
    const sessRatio = sessDenom > 0 ? (o.sessRead / sessDenom) * 100 : cachePct;

    return {
        sid: o.sid, source: o.source, note: o.note, measured,
        cacheRead: o.lastRead, cachePct,
        sessCachePct: Math.round(sessRatio), sessCachePctText: `${sessRatio.toFixed(2)}%`,
        sessCacheRead: o.sessRead, sessCacheIn: o.sessIn, sessCacheWrite: o.sessWrite,
        cacheMissCount: o.cacheMissCount, cacheStepCount: o.cacheStepCount,
        limit, compactionTrigger,
        usagePct: limit && measured > 0 ? Math.round((measured / limit) * 100) : null,
        estPct: limit && limit > 0 && measured <= 0 && estTotal > 0 ? Math.round((estTotal / limit) * 100) : null,
        overflow: limit != null && measured > limit,
        compacted: !!o.compacted, baseEstTok: o.baseEstTok || 0,
        estTotal, reconcile, buckets, unattributedTok, media: o.media, steps: o.steps,
        contentSig,
        rev: (snapRevSeq += 1),
        sig: `${o.sid}:${o.source}:${measured}:${estTotal}:${o.steps.length}:${o.media.count}:${limit || 0}`,
    };
}

// Direct single-pass mapping from slim `anomalyco/opencode#68429` `/context/usage` JSON.
function snapshotFromServer(sid, srv, limit, prevSnap) {
    const byId = Object.create(null);
    const rawBuckets = [];
    const getOrCreate = (id) => {
        let e = byId[id];
        if (!e) {
            e = { id, estTok: 0, count: 0, inTok: null, outTok: null, items: [] };
            byId[id] = e;
            rawBuckets.push(e);
        }
        return e;
    };

    for (let bi = 0; bi < srv.buckets.length; bi++) {
        const b = srv.buckets[bi];
        if (!b || !CAT_SET.has(b.id)) continue;
        const e = getOrCreate(b.id);
        e.estTok = Math.max(0, num(b.tokens, 0));
        e.count = Math.max(0, num(b.count, 0));
        if (b.inTok != null || b.outTok != null) { e.inTok = num(b.inTok, 0); e.outTok = num(b.outTok, 0); }
        const srcItems = Array.isArray(b.items) ? b.items : null;
        if (srcItems && srcItems.length > 0) {
            const isBase = b.id === "baseline";
            const items = new Array(srcItems.length);
            for (let ii = 0; ii < srcItems.length; ii++) {
                const it = srcItems[ii];
                items[ii] = {
                    id: it.id, cat: b.id,
                    label: isBase ? String(it.label || "").replace(REF_PREFIX_RE, "") : it.label,
                    tokens: num(it.tokens, 0), chars: num(it.chars, 0),
                    inTok: it.inTok != null ? num(it.inTok, 0) : undefined,
                    outTok: it.outTok != null ? num(it.outTok, 0) : undefined,
                    ref: it.ref && typeof it.ref === "object" ? it.ref : null,
                };
            }
            e.items = items;
        } else {
            e.items = [];
        }
    }

    // Derive prompt totals from arrays and fold request-time `system[0]` / `tools[]` if missing from `buckets`.
    const pr = srv.prompt;
    const sysArr = pr && Array.isArray(pr.system) ? pr.system : [];
    const toolArr = pr && Array.isArray(pr.tools) ? pr.tools : [];
    const available = sysArr.length > 0 || toolArr.length > 0;
    const s0 = sysArr[0];
    if (s0 && num(s0.tokens, 0) > 0 && !(byId.baseline && byId.baseline.items.some((x) => x.id === "srv-sys-base" || (x.ref && (x.ref.kind === "system" || x.ref.source === "core/system"))))) {
        const t = getOrCreate("baseline");
        t.estTok += num(s0.tokens, 0);
        t.count += 1;
        t.items.unshift({ id: "srv-sys-base", cat: "baseline", label: s0.label || "Base & model system prompt", labelKey: s0.label ? undefined : "ledger.item.baseSystemPrompt", tokens: num(s0.tokens, 0), chars: num(s0.chars, 0), ref: { kind: "system", source: s0.source || "core/system", index: 0, name: s0.label || "" } });
    }
    let toolTokens = 0, toolChars = 0;
    for (const tl of toolArr) { toolTokens += num(tl && tl.tokens, 0); toolChars += num(tl && tl.chars, 0); }
    if (toolTokens > 0 && !(byId.cm_catalog && byId.cm_catalog.items.some((x) => x.id === "srv-tool-schemas" || (x.ref && x.ref.kind === "tools")))) {
        const t = getOrCreate("cm_catalog");
        t.estTok += toolTokens;
        t.count += 1;
        t.items.push({
            id: "srv-tool-schemas",
            cat: "cm_catalog",
            label: `Native tool schemas (${toolArr.length || "core"})`,
            labelKey: toolArr.length > 0 ? "ledger.item.nativeToolSchemasCount" : "ledger.item.nativeToolSchemasCore",
            labelCount: toolArr.length > 0 ? toolArr.length : undefined,
            tokens: toolTokens,
            chars: toolChars,
            ref: { kind: "tools" },
        });
    }

    let bucketSum = 0;
    for (let i = 0; i < rawBuckets.length; i++) bucketSum += rawBuckets[i].estTok;
    const estTotal = Math.max(bucketSum, num(srv.estimatedTotal, 0));

    const rawSteps = Array.isArray(srv.steps) ? srv.steps : [];
    const steps = new Array(rawSteps.length);
    for (let i = 0; i < rawSteps.length; i++) {
        const s = rawSteps[i];
        const inp = num(s.input, 0), cr = num(s.cacheRead, 0), cw = num(s.cacheWrite, 0);
        const prompt = num(s.prompt, inp + cr + cw);
        const denom = inp + cr + cw || prompt;
        steps[i] = { index: i + 1, prompt, delta: num(s.delta, 0), cacheRead: cr, cachePct: denom > 0 ? Math.round((cr / denom) * 100) : 0, primaryCat: s.primary || "codemode", label: s.label || "" };
    }

    const w = srv.window || {}, c = srv.cache || {}, cl = c.last || {}, cs = c.session || {};
    const lastStep = steps.length ? steps[steps.length - 1] : null;
    const lastRead = num(cl.cacheRead, lastStep ? lastStep.cacheRead : 0);
    const lastWrite = num(cl.cacheWrite, 0);
    const rawMeasured = num(w.measured, 0);
    const lastIn = num(cl.input, rawMeasured > 0 ? Math.max(0, rawMeasured - lastRead - lastWrite) : 0);
    const measured = rawMeasured > 0 ? rawMeasured : (lastIn + lastRead + lastWrite || (lastStep ? lastStep.prompt : 0));

    const md = srv.media || {}, dims = Array.isArray(md.dims) ? md.dims : [];
    const sampleDims = [];
    const mimes = [];
    for (let i = 0; i < dims.length; i++) {
        const d = dims[i];
        if (sampleDims.length < 4) sampleDims.push(`${d.width}x${d.height}`);
        if (mimes.length < 4) {
            const m = String(d.mime || "").replace(IMG_PREFIX_RE, "");
            if (m && !mimes.includes(m)) mimes.push(m);
        }
        if (sampleDims.length >= 4 && mimes.length >= 4) break;
    }
    const media = { count: num(md.count, 0), bytes: num(md.bytes, 0), sampleDims, mimes };

    return finalizeSnapshot({
        sid, source: "server", note: "server /context/usage", measured, estTotal, rawBuckets, steps, media,
        lastIn, lastRead, lastWrite,
        sessIn: num(cs.input, lastIn), sessRead: num(cs.cacheRead, lastRead), sessWrite: num(cs.cacheWrite, lastWrite),
        cacheMissCount: num(c.misses, 0), cacheStepCount: steps.length,
        compacted: !!srv.compacted, baseEstTok: estTotal,
    }, w, limit, prevSnap);
}

function emptySnapshot(sid, source, note, lastIn, lastRead, lastWrite, limit) {
    return finalizeSnapshot({
        sid, source, note, measured: lastIn + lastRead + lastWrite, estTotal: 0, rawBuckets: [], steps: [],
        media: { count: 0, bytes: 0, sampleDims: [], mimes: [] },
        lastIn, lastRead, lastWrite, sessIn: lastIn, sessRead: lastRead, sessWrite: lastWrite,
        cacheMissCount: 0, cacheStepCount: 0, compacted: false,
    }, null, limit);
}

async function tryServerGet(env, path, timeout) {
    try {
        const res = await env.Server.RequestAsync("GET", path, null, { timeout });
        if (res && res.ok && res.json) return res.json.data || res.json;
    } catch (_e) {}
    return null;
}

async function getUsageWithText(env, sid, seqHint) {
    const seq = seqHint != null ? seqHint : knownSeq[sid];
    if (seq != null && usageTextCache && usageTextCache.key === `${sid}:${seq}`) return usageTextCache.data;
    const srv = await tryServerGet(env, `/api/experimental/session/${sid}/context/usage?includeText=true`, 4);
    if (srv) {
        const respSeq = srv.throughSeq != null ? srv.throughSeq : seq;
        if (respSeq != null && isRetainedSession(sid)) {
            const prevSeq = knownSeq[sid];
            const fresh = !(typeof prevSeq === "number" && typeof respSeq === "number" && respSeq < prevSeq);
            if (fresh) {
                recordSeq(sid, respSeq);
                if (!activeSid || sid === activeSid) {
                    usageTextCache = { key: `${sid}:${respSeq}`, data: srv };
                }
            }
        }
    }
    return srv;
}

function usageSigOf(session) {
    const u = session && session.usage;
    if (!u) return "";
    return `${num(u.input, 0)}:${num(u.output, 0)}:${num(u.reasoning, 0)}:${num(u.cacheRead, 0)}:${num(u.cacheWrite, 0)}`;
}

function clearFetchTimer(ctrl) {
    if (ctrl && ctrl.timer != null) {
        clearTimeout(ctrl.timer);
        ctrl.timer = null;
    }
}

function getFetchCtrl(sid) {
    let ctrl = fetchCtrl[sid];
    if (!ctrl) {
        ctrl = { inFlight: false, lastStartMs: 0, lastUsageSig: "", timer: null, pending: null };
        fetchCtrl[sid] = ctrl;
    }
    return ctrl;
}

function armTrailingFetch(sid, ctrl, delayMs) {
    if (ctrl.timer != null) return;
    ctrl.timer = setTimeout(() => {
        const c = fetchCtrl[sid];
        if (c) c.timer = null;
        flushUsageFetch(sid);
    }, Math.max(1, delayMs));
}

function flushUsageFetch(sid) {
    const ctrl = fetchCtrl[sid];
    if (!ctrl || ctrl.inFlight || !ctrl.pending) return;
    clearFetchTimer(ctrl);
    const job = ctrl.pending;
    ctrl.pending = null;
    ctrl.inFlight = true;
    ctrl.lastStartMs = Date.now();
    ctrl.lastUsageSig = job.usageSig;

    const { env, dbStates, key, fallbackLimit } = job;
    const existing = dbStates[sid];
    const hadError = !!(existing && existing.kind === "error");
    const prev = existing
        ? (existing.kind === "ready" ? { srv: existing.srv, _snap: existing._snap, _snapKey: existing._snapKey } : existing.prev)
        : job.prev;
    dbStates[sid] = { kind: "loading", key, prev };

    task.spawn(async () => {
        const commit = (next, skipRefresh) => {
            const cur = dbStates[sid];
            if (cur && cur.key === key) {
                dbStates[sid] = next;
                if (!skipRefresh) env.refresh();
            }
        };
        try {
            const res = await env.Server.RequestAsync("GET", `/api/experimental/session/${sid}/context/usage`, null, { timeout: 8 });
            const srv = res && res.ok && res.json ? res.json.data || res.json : null;
            if (srv && Array.isArray(srv.buckets)) {
                const cur = dbStates[sid];
                if (cur && cur.key === key) {
                    if (srv.throughSeq != null) recordSeq(sid, srv.throughSeq);
                    const limit = srv.window && num(srv.window.limit, 0) > 0 ? num(srv.window.limit, 0) : fallbackLimit;
                    const prevSnap = prev && prev._snap ? prev._snap : null;
                    const snap = snapshotFromServer(sid, srv, limit, prevSnap);
                    const sKey = `${sid}:${limit || 0}`;
                    const unchanged = !!(prevSnap && snap === prevSnap);
                    commit({ kind: "ready", key, srv, _snap: snap, _snapKey: sKey }, unchanged && !hadError);
                }
            } else if (res && (res.ok || res.status === 404 || res.status === 501)) {
                commit({ kind: "error", key, reason: UPGRADE_SERVER_ERR, prev }, false);
            } else {
                // Unreachable server, timeout or server error: not an outdated server.
                const failed = env.I18n.T("rawModal.error.requestFailed");
                commit({ kind: "error", key, reason: res && res.error ? `${failed} ${res.error}` : failed, prev }, false);
            }
        } catch (e) {
            commit({ kind: "error", key, reason: String(e), prev }, false);
        } finally {
            const c = fetchCtrl[sid];
            if (c) {
                c.inFlight = false;
                if (c.pending) {
                    const p = c.pending;
                    const immediate = !p.busy || p.usageSig !== c.lastUsageSig;
                    const elapsed = Date.now() - c.lastStartMs;
                    if (immediate || elapsed >= BUSY_THROTTLE_MS) {
                        flushUsageFetch(sid);
                    } else {
                        armTrailingFetch(sid, c, BUSY_THROTTLE_MS - elapsed);
                    }
                }
            }
        }
    });
}

// Coalesce `/context/usage` to at most 1 in-flight request per session, throttling trailing
// refreshes to 500 ms while `session.busy` holds and flushing immediately when `busy` clears
// or `session.usage` token totals change.
function startUsageFetch(env, dbStates, sid, key, prev, fallbackLimit, busy, usageSig) {
    const ctrl = getFetchCtrl(sid);
    ctrl.pending = { env, dbStates, key, prev, fallbackLimit, busy, usageSig };
    if (ctrl.inFlight) return;
    const immediate = !prev || !busy || usageSig !== ctrl.lastUsageSig;
    const elapsed = Date.now() - ctrl.lastStartMs;
    if (immediate || elapsed >= BUSY_THROTTLE_MS) {
        flushUsageFetch(sid);
    } else {
        armTrailingFetch(sid, ctrl, BUSY_THROTTLE_MS - elapsed);
    }
}

let lastEmptyKey = "";
let lastEmptySnap = null;

function cachedEmptySnapshot(sid, source, note, session, models) {
    const su = session && session.usage;
    const lastIn = su ? num(su.input, 0) : 0;
    const lastRead = su ? num(su.cacheRead, 0) : 0;
    const lastWrite = su ? num(su.cacheWrite, 0) : 0;
    const limit = resolveLimit(null, session, models);
    const eKey = `${sid}:${source}:${note || ""}:${lastIn}:${lastRead}:${lastWrite}:${limit || 0}`;
    if (lastEmptySnap && lastEmptyKey === eKey) return lastEmptySnap;
    lastEmptyKey = eKey;
    lastEmptySnap = emptySnapshot(sid, source, note, lastIn, lastRead, lastWrite, limit);
    return lastEmptySnap;
}

function load(env, dbStates, sid, session) {
    touchDbSession(dbStates, sid);
    const key = `${sid}:${session ? session.messagesVersion : 0}`;
    const busy = !!(session && session.busy);
    const usageSig = usageSigOf(session);
    const cur = dbStates[sid];
    if (sid && (!cur || cur.key !== key)) {
        const prev = cur
            ? (cur.kind === "ready" ? { srv: cur.srv, _snap: cur._snap, _snapKey: cur._snapKey } : cur.prev)
            : null;
        const fallbackLimit = prev && prev._snap && prev._snap.limit ? prev._snap.limit : resolveLimit(null, session, env.Models);
        startUsageFetch(env, dbStates, sid, key, prev, fallbackLimit, busy, usageSig);
    } else if (sid) {
        const ctrl = fetchCtrl[sid];
        if (ctrl && ctrl.pending && !ctrl.inFlight && (!busy || usageSig !== ctrl.lastUsageSig)) {
            ctrl.pending.busy = busy;
            ctrl.pending.usageSig = usageSig;
            flushUsageFetch(sid);
        }
    }
    const st = dbStates[sid];
    const entry = st && st.kind === "ready" ? st : st && st.prev;
    if (entry && entry.srv) {
        const limit = resolveLimit(entry.srv.window, session, env.Models);
        const sKey = `${sid}:${limit || 0}`;
        if (entry._snap && entry._snapKey === sKey) return entry._snap;
        const snap = snapshotFromServer(sid, entry.srv, limit, entry._snap);
        entry._snap = snap;
        entry._snapKey = sKey;
        return snap;
    }
    if (sid && st && st.kind === "loading") return cachedEmptySnapshot(sid, "loading", null, session, env.Models);
    if (sid && st && st.kind === "error") return cachedEmptySnapshot(sid, "error", st.reason || UPGRADE_SERVER_ERR, session, env.Models);
    return cachedEmptySnapshot(sid, "empty", null, session, env.Models);
}

function refreshError(dbStates, sid) {
    const st = sid ? dbStates[sid] : null;
    return st && st.kind === "error" ? (st.reason || UPGRADE_SERVER_ERR) : null;
}

function retry(dbStates, sid) {
    if (!sid) return;
    const cur = dbStates[sid];
    if (cur && cur.kind === "error" && cur.prev) {
        dbStates[sid] = { kind: "ready", key: "", ...cur.prev };
    } else {
        delete dbStates[sid];
    }
    const ctrl = fetchCtrl[sid];
    if (ctrl) {
        clearFetchTimer(ctrl);
        ctrl.pending = null;
        ctrl.lastStartMs = 0;
    }
}

async function fetchRawIndex(env, sid) {
    const srvRaw = await tryServerGet(env, `/api/experimental/session/${sid}/context/raw?includePrompt=true`, 8);
    if (srvRaw && Array.isArray(srvRaw.parts)) {
        if (srvRaw.throughSeq != null && isRetainedSession(sid)) recordSeq(sid, srvRaw.throughSeq);
        let totalChars = 0, totalEstTok = 0, msgParts = 0;
        const msgIds = new Set();
        const items = srvRaw.parts.map((p, i) => {
            const chars = num(p.chars, 0), estTok = num(p.tokens, 0), slot = p.slot || "messages";
            totalChars += chars;
            totalEstTok += estTok;
            if (slot === "messages") { msgParts += 1; if (p.ref && p.ref.messageID) msgIds.add(p.ref.messageID); }
            const ref = p.ref && typeof p.ref === "object" ? p.ref : null;
            const rawTitle = String(p.title || "");
            const keepFull = ref && (ref.kind === "system" || ref.kind === "tools");
            return {
                idx: typeof p.index === "number" ? p.index : i, slot, wire: p.wire || "", role: p.role || "user",
                cat: p.category || "baseline", title: keepFull ? rawTitle : rawTitle.slice(0, 56),
                chars, estTok, offsetTok: num(p.offsetTokens, 0),
                ref,
                meta: p.meta || "", inlineText: typeof p.text === "string" ? p.text : undefined,
            };
        });
        const m = srvRaw.model;
        return {
            ok: true, source: srvRaw.source === "live" ? "live-server+api" : "server-raw",
            throughSeq: srvRaw.throughSeq,
            model: m ? (typeof m === "string" ? m : `${m.providerID || ""}/${m.id || ""}`) : "",
            measuredPrompt: num(srvRaw.measuredPrompt, 0),
            messageCount: msgIds.size || msgParts, totalChars, totalEstTok, items,
        };
    }
    return { ok: false, error: UPGRADE_SERVER_ERR };
}

function createMediaCollector() {
    const images = [];
    const modOf = (m) => (m === "application/pdf" ? "pdf" : m.startsWith("audio/") ? "audio" : m.startsWith("video/") ? "video" : "binary");
    const add = (entry, fallbackName, allowNonImage) => {
        if (!entry || typeof entry !== "object") return;
        const mime = String(entry.mime || (entry.media && entry.media.mime) || "");
        if (!mime) return;
        const uri = typeof entry.uri === "string" ? entry.uri : "";
        const raw = entry.data || (entry.media && entry.media.data) || (uri.startsWith("data:") ? uri : "");
        const s = typeof raw === "string" ? raw : "";
        if (!s && uri.startsWith("media:") && mime.startsWith("image/")) return;
        const b64Len = s.startsWith("data:") ? Math.max(0, s.length - s.indexOf(",") - 1) : s.length;
        const bytes = b64Len > 0 ? Math.round(b64Len * 0.75) : 0;
        const name = String(entry.name || fallbackName || "");
        if (mime.startsWith("image/")) {
            if (images.length >= 4 || bytes <= 0) return;
            const base = { name, mime, bytes, width: entry.width || 0, height: entry.height || 0 };
            images.push(bytes <= MAX_IMG_BYTES ? { ...base, dataUrl: s.startsWith("data:") ? s : `data:${mime};base64,${s}` } : { ...base, omitted: true });
        } else if (allowNonImage) {
            images.push({ name, mime, bytes, modality: modOf(mime), nonImage: true });
        }
    };
    return { images, add };
}

function formatToolPart(p, media) {
    const st = p.state || {};
    const inpRaw = st.input && typeof st.input.code === "string" ? st.input.code : typeof st.input === "string" ? st.input : JSON.stringify(st.input || {}, null, 2);
    const list = Array.isArray(st.content) ? st.content : [];
    for (const c of list) if (c && c.type !== "text") media.add(c, p.name, false);
    const outRaw = list.map((c) => (c && c.type === "text" ? c.text || "" : `[${(c && (c.mime || c.type)) || "media"}${c && c.name ? ": " + c.name : ""}]`)).join("\n");
    const errRaw = st.error ? JSON.stringify(st.error, null, 2) : "";
    const inpT = truncateText(inpRaw), outT = truncateText(outRaw);
    const sections = [
        { kind: "input", label: "Input", text: inpT.text, tokens: estSecTok(inpRaw) },
        { kind: "output", label: "Output", text: outT.text || "", tokens: estSecTok(outRaw) },
    ];
    let chars = inpT.chars + outT.chars, truncated = inpT.truncated || outT.truncated;
    if (errRaw) {
        const errT = truncateText(errRaw);
        sections.push({ kind: "error", label: "Error", text: errT.text, tokens: estSecTok(errRaw) });
        chars += errT.chars;
        truncated = truncated || errT.truncated;
    }
    return { meta: p.name, chars, truncated, sections, text: sections.map((s) => `\u2500\u2500 ${s.label.toUpperCase()} \u2500\u2500\n${s.text}`).join("\n\n") };
}

function findPromptEntry(sys, ref, item) {
    const src = String(ref.source || "").toLowerCase(), name = String(ref.name || "").toLowerCase();
    const lbl = String((item && (item.label || item.title)) || ref.name || "").toLowerCase(), cat = (item && item.cat) || "";
    if (typeof ref.index === "number" && sys[ref.index] && sys[ref.index].text && (!src || String(sys[ref.index].source || "").toLowerCase().startsWith(src))) return sys[ref.index];
    return (src && typeof ref.index === "number" && sys.find((p) => p && p.text && String(p.source || "").toLowerCase() === `${src}[${ref.index}]`))
        || (src && name && sys.find((p) => p && p.text && String(p.source || "").toLowerCase() === src && String(p.label || "").toLowerCase().includes(name)))
        || (lbl && sys.find((p) => p && p.text && String(p.label || "").toLowerCase() === lbl))
        || (name && sys.find((p) => p && p.text && String(p.label || "").toLowerCase() === name))
        || (lbl && sys.find((p) => p && p.text && String(p.label || "").toLowerCase().includes(lbl)))
        || (src && sys.find((p) => p && p.text && String(p.source || "").toLowerCase() === src))
        || sys.find((p) => p && p.text && (
            (cat === "cm_catalog" && String(p.source || "").startsWith("core/codemode"))
            || (cat === "mcp" && p.source === "core/mcp-guidance")
            || (cat === "skills" && p.source === "core/skill-guidance")
            || ((cat === "agents_local" || cat === "agents_global") && String(p.source || "").startsWith("core/instructions") && (!lbl || String(p.label || "").toLowerCase().includes(lbl) || String(p.text || "").toLowerCase().includes(lbl)))
            || (cat === "baseline" && lbl && String(p.source || "").toLowerCase().includes(lbl))
        )) || null;
}

function extractMessageMedia(m, content, ref, media) {
    const fl = Array.isArray(m.files) ? m.files.filter((f) => f && f.mime && f.mime !== "text/plain" && f.mime !== "application/x-directory") : [];
    const idx = typeof ref.index === "number" ? ref.index : ref.idx;
    const pick = (typeof idx === "number" && fl[idx]) || (ref.name && fl.find((f) => f.name === ref.name)) || fl[0];
    if (pick) { media.add(pick, pick.name, true); return media.images[0] && media.images[0].nonImage ? `${media.images[0].modality} attachment` : "image attachment"; }
    for (const p of content) if (p && p.type === "tool" && p.state && Array.isArray(p.state.content)) for (const c of p.state.content) if (c && c.type !== "text") media.add(c, p.name, true);
    return "media attachment";
}

function formatCompaction(m, tag) {
    if (m.type !== "compaction") return { meta: `serialized into <recent-context> (${m.type})`, text: String(m.text || JSON.stringify(m, null, 2)) };
    if (tag === "native" || (m.native && m.native.messages && !m.summary)) return { meta: "native provider checkpoint", text: JSON.stringify((m.native && m.native.messages) || [], null, 2) };
    if (tag === "recent") return { meta: "stored recent context", text: String((m.metadata && m.metadata.recent) || "") };
    let text = String(m.summary || "");
    if (m.metadata && Array.isArray(m.metadata.subagents) && m.metadata.subagents.length) {
        text += "\n\n\u2500\u2500 SUBAGENTS \u2500\u2500\n" + m.metadata.subagents.map((s) => `- ${s.id} (${s.agent}, ${s.status}): ${s.title || ""}`).join("\n");
    }
    return { meta: "compaction checkpoint summary", text };
}

async function fetchItemText(env, sid, item, throughSeq) {
    if (item && typeof item.inlineText === "string") return { ok: true, meta: item.meta || "live server", ...truncateText(item.inlineText) };
    if (!item || !item.ref) return { ok: false, error: ERR_PREVIEW_UNAVAILABLE };
    const ref = item.ref;

    // 1. Prompt-backed refs (`system`, `instruction`, `tools`).
    if (ref.kind === "system") {
        const srv = await getUsageWithText(env, sid, throughSeq);
        const sys = srv && srv.prompt && Array.isArray(srv.prompt.system) ? srv.prompt.system : [];
        const hit = findPromptEntry(sys, ref, item) || sys[0];
        if (hit && hit.text) return { ok: true, meta: `live server \u00b7 ${hit.source || "system[0]"}`, ...truncateText(hit.text) };
        return { ok: false, error: UPGRADE_SERVER_ERR };
    }
    if (ref.kind === "instruction" && !ref.messageID) {
        const srv = await getUsageWithText(env, sid, throughSeq);
        const hit = findPromptEntry(srv && srv.prompt && Array.isArray(srv.prompt.system) ? srv.prompt.system : [], ref, item);
        return hit && hit.text ? { ok: true, meta: `live server \u00b7 ${hit.source || "system"}`, ...truncateText(hit.text) } : { ok: false, error: ERR_VERBATIM_UNAVAILABLE };
    }
    if (ref.kind === "tools") {
        const srv = await getUsageWithText(env, sid, throughSeq);
        const tools = srv && srv.prompt && Array.isArray(srv.prompt.tools) ? srv.prompt.tools : [];
        if (tools.length > 0) {
            const pick = ref.name ? tools.filter((t) => t && (t.label === ref.name || t.source === ref.name)) : tools;
            const joined = (pick.length ? pick : tools).map((t) => `=== ${t.label || "tool"}${t.tokens ? ` (~${t.tokens} tok)` : ""} ===\n${t.text || JSON.stringify(t, null, 2)}`).join("\n\n");
            return { ok: true, meta: "live server \u00b7 tools.definitions[]", ...truncateText(joined) };
        }
        return { ok: false, error: ERR_TOOLS_UNAVAILABLE };
    }

    // 2. Message-backed refs (`part`, `message`, `compaction`, `instruction` w/ messageID).
    if (ref.messageID) {
        const m = await tryServerGet(env, `/api/session/${sid}/message/${ref.messageID}`, 15);
        if (m) {
            const content = Array.isArray(m.content) ? m.content : [];
            const media = createMediaCollector();
            let text = "", meta = m.type || "", toolRes = null;
            const p = ref.kind === "part"
                ? ((ref.partID && content.find((x) => x && x.id === ref.partID))
                    || (typeof ref.index === "number" && content[ref.index])
                    || (ref.toolName && content.find((x) => x && x.type === "tool" && x.name === ref.toolName))
                    || null)
                : null;

            if (p && p.type === "tool") {
                toolRes = formatToolPart(p, media);
            } else if (p && p.type === "reasoning") {
                meta = "thinking"; text = p.text || ENCRYPTED_THINKING;
            } else if (p && p.type === "text") {
                meta = "assistant message"; text = p.text || "";
            } else if (ref.kind === "compaction") {
                ({ meta, text } = formatCompaction(m, ref.source || ref.name || ""));
            } else if (item.cat === "media") {
                meta = extractMessageMedia(m, content, ref, media);
            } else if (item.cat === "skills" && m.type === "user" && Array.isArray(m.skills)) {
                const sk = m.skills.find((s) => !ref.name || s.name === ref.name) || (typeof ref.index === "number" && m.skills[ref.index]);
                meta = "inline skill"; text = sk ? String(sk.text || "") : String(m.text || "");
            } else if (ref.kind === "part" && item.cat === "reasoning") {
                meta = "thinking"; text = content.filter((x) => x && x.type === "reasoning").map((x) => x.text || "").filter(Boolean).join("\n\n") || ENCRYPTED_THINKING;
            } else if (ref.kind === "part" && item.cat === "chat" && content.length) {
                meta = "assistant message"; text = content.filter((x) => x && x.type === "text").map((x) => x.text || "").join("\n\n");
            } else {
                text = p ? JSON.stringify(p, null, 2) : (m.text || m.summary || (m.command ? `$ ${m.command}\n\n${typeof m.output === "string" ? m.output : JSON.stringify(m.output || "", null, 2)}` : JSON.stringify(m, null, 2)));
            }

            const images = media.images.length ? media.images : undefined;
            return toolRes ? { ok: true, ...toolRes, images } : { ok: true, meta, ...truncateText(text), images };
        }
    }

    return { ok: false, error: UPGRADE_SERVER_ERR };
}

module.exports = { load, refreshError, retry, fetchItemText, fetchRawIndex, fmtTok, fmtBytes, fmtPct, bucketLabel, formatError, formatBody, formatMeta, itemLabel };
