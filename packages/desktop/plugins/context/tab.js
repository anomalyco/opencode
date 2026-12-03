// The Context tab (tab.tsx): the session's figures in a two-column grid (one column under 32rem)
// and its raw messages, each opening to its JSON, with Export session. The messages are those
// Desktop's timeline would hold (the host's `windowStart` on), read off the server again whenever
// the session changes.

const ui = require("@opencode/ui");
const json = require("./json");

const tab = {};

function messagesPath(session) {
    return `/api/session/${session}/message?limit=200&order=asc`;
}

// The session's newest 80 messages, newest first: Desktop's first read (40, then up to three
// pages of 20 for a cut turn) and a little room, without the whole of a long session's newest
// 200 (2.6 MB on a long real one).
function latestPath(session) {
    return `/api/session/${session}/message?limit=80&order=desc`;
}

// Props every use shares, frozen: the host decodes a frozen object once and copies the node.
// What Desktop's formatter writes for a figure it doesn't have (`format.ts`).
const DASH = "\u2014";
const STAT = Object.freeze({ gap: 4, w: 0, grow: 1, minW: 0 });
// `packages/gui-plugins/src/context/tab.tsx:34-35` (`4d4a95a3239c`), `utilities.css:21-37`,
// `theme.css:8,12-13,16,19`: `.text-12-regular` & `.text-12-medium` are both `13px`, `line-height: 150%` (`19.5px`).
const STAT_NAME = Object.freeze({ size: 13, weight: "regular", lineHeight: 19.5, color: "text-weak", wrap: true });
const STAT_VALUE = Object.freeze({
    size: 13,
    weight: "medium",
    lineHeight: 19.5,
    color: "text-strong",
    wrap: true,
    selectable: true,
});
const STAT_LINE = Object.freeze({ w: "full", gap: 16 });
const STATS = Object.freeze({ key: "context-stats", w: "full", gap: 16 });
const CURRENCY = Object.freeze({ style: "currency" });
const HEADING = Object.freeze({ size: 13, weight: "regular", lineHeight: 19.5, color: "text-weak" });
const CONTENT = Object.freeze({ key: "session-usage-content", w: "full", pl: 24, pr: 32, pt: 16, pb: 40, gap: 40 });
const TAB = Object.freeze({ key: "context-tab", w: "full", h: "full", pt: 8 });
const TAB_MOBILE = Object.freeze({ key: "context-tab", w: "full", h: "full", pt: 0 });
const SCROLL = Object.freeze({ key: "context-scroll", w: "full", grow: 1, minH: 0, scrollY: true });
const EXPORT = Object.freeze({
    key: "context-export",
    role: "button",
    h: 24,
    px: 8,
    gap: 6,
    align: "center",
    radius: 4,
    hover: "surface-hover",
    press: "surface-press",
    hoverTransition: "instant",
    hoverGroup: true,
});
const EXPORT_ICON = Object.freeze({ size: 16, color: "text-weak", hoverGroupColor: "text-chrome" });
const EXPORT_TEXT = Object.freeze({
    size: 13,
    weight: "medium",
    lineHeight: 20,
    tracking: -0.04,
    tabular: true,
    color: "text-weak",
    hoverGroupColor: "text-chrome",
});
const RAW_SECTION = Object.freeze({ key: "context-raw-section", w: "full", gap: 8 });
const RAW_HEAD = Object.freeze({ w: "full", align: "center", justify: "between" });
// A message's row: its kind and id at the start (the id cut to fit), its time and the chevron
// at the end. One row of four: the id grows into the space between, 16 short of the time, as
// the kind and id's group, a spacer and the time's group laid out 8 apart.
const RAW_ROW = Object.freeze({
    role: "button",
    w: "full",
    h: 32,
    // `accordion-trigger` (`accordion.css:35-46`): 1 pt border + 12 pt inline padding = 13 pt inset.
    px: 13,
    gap: 8,
    align: "center",
    border: "border-base",
    fill: "bg-base",
    hover: "surface-hover",
    hoverTransition: "instant",
});
// Subsequent rows omit the top border (`h = 31`) so adjacent 1 pt seams stay single without a negative virtualList gap.
const RAW_ROW_NEXT = Object.freeze({
    role: "button",
    w: "full",
    h: 31,
    px: 13,
    gap: 8,
    align: "center",
    border: "border-base",
    borderSides: [0, 1, 1, 1],
    fill: "bg-base",
    hover: "surface-hover",
    hoverTransition: "instant",
});
// By whether the row starts the list, then whether it ends it shut: its corners.
const RAW_CORNERS = Object.freeze([
    Object.freeze([Object.freeze([0, 0, 0, 0]), Object.freeze([0, 0, 8, 8])]),
    Object.freeze([Object.freeze([8, 8, 0, 0]), Object.freeze([8, 8, 8, 8])]),
]);
const RAW_BODY = Object.freeze({
    w: "full",
    pad: 12,
    corners: [0, 0, 0, 0],
    border: "border-base",
    mt: -1,
    fill: "bg-base",
});
const RAW_BODY_LAST = Object.freeze({
    w: "full",
    pad: 12,
    corners: [0, 0, 8, 8],
    border: "border-base",
    mt: -1,
    fill: "bg-base",
});
const RAW_WRAP_FIRST = Object.freeze({ w: "full" });
const RAW_WRAP = Object.freeze({ w: "full" });
const RAW_KIND = Object.freeze({
    size: 13,
    weight: "regular",
    lineHeight: 19.5,
    color: "text-chrome",
    noWrap: true,
});
const RAW_ID = Object.freeze({
    size: 13,
    weight: "regular",
    lineHeight: 19.5,
    color: "text-base",
    truncate: true,
    shrink: true,
    minW: 0,
    grow: 1,
    ml: -8,
});
const RAW_TIME = Object.freeze({
    size: 13,
    weight: "regular",
    lineHeight: 19.5,
    color: "text-weak",
    noWrap: true,
    ml: 8,
});
const RAW_CHEVRON = Object.freeze({ size: 16, color: "text-weak", ml: 4 });
const RAW_JSON = Object.freeze({
    size: 12,
    weight: "regular",
    lineHeight: 18,
    mono: true,
    wrap: true,
    selectable: true,
    color: "text-chrome",
});

// `raws`: the messages Desktop holds, null until they're read; the counts wait for them, the step's
// figures (the host's, off the same messages) don't.
function stats(env, session, sid, raws, wide) {
    const I18n = env.I18n;
    // The step whose tokens fill the context window, as the header reads it (`lastAssistantWithUsage`
    // on the messages the app holds, after the last finished compaction and before a staged revert).
    let tokens = null;
    let provider = null;
    let model = null;
    if (session && session.usage) {
        const u = session.usage;
        tokens = {
            input: u.input,
            output: u.output,
            reasoning: u.reasoning,
            read: u.cacheRead,
            write: u.cacheWrite,
        };
        provider = session.usageProviderId;
        model = session.usageModelId;
    }
    const catalog = provider && model ? env.Models.Get(provider, model) : null;
    const total = tokens
        ? tokens.input + tokens.output + tokens.reasoning + tokens.read + tokens.write
        : null;
    const limit = catalog ? catalog.contextLimit : null;
    const usage = total != null && limit != null && limit > 0 ? Math.round((total / limit) * 100) : null;
    function num(v) {
        return v != null ? I18n.Number(v) : DASH;
    }
    function count(kind) {
        if (raws == null) {
            return DASH;
        }
        let n = 0;
        for (const m of raws) {
            if (kind == null || m.kind === kind) {
                n += 1;
            }
        }
        return I18n.Number(n);
    }
    function time(ms) {
        return ms != null && ms > 0 ? I18n.Date(ms, "dateTime") : DASH;
    }
    const providerName = provider ? ((catalog ? catalog.providerName : null) || provider) : DASH;
    const modelName = model ? ((catalog ? catalog.modelName : null) || model) : DASH;
    const title = session ? session.title : sid === "" ? DASH : sid;
    function stat(name, value) {
        return ui.col(STAT, [ui.text(I18n.T(name), STAT_NAME), ui.text(value, STAT_VALUE)]);
    }
    // `tab.tsx`: omit Total Cost when no session is selected, or when spend is zero on OpenCode Go.
    let costProvider =
        session && session.modelId && session.modelId !== ""
            ? session.providerId
            : session ? session.usageProviderId : null;
    let costValue = null;
    if (sid !== "") {
        const spent = session ? session.cost : 0;
        if (spent === 0 && costProvider == null && raws) {
            for (let i = raws.length - 1; i >= 0; i--) {
                if (raws[i].kind === "assistant") {
                    const modelJson = json.member(raws[i].text, "model");
                    if (modelJson) {
                        costProvider = json.string(json.member(modelJson, "providerID"));
                    }
                    break;
                }
            }
        }
        if (!(spent === 0 && costProvider === "opencode-go")) {
            costValue = I18n.Number(spent, CURRENCY);
        }
    }
    const cells = [
        stat("stats.session", title),
        stat("stats.messages", count(null)),
        stat("stats.provider", providerName),
        stat("stats.model", modelName),
        stat("stats.limit", num(limit)),
        stat("stats.totalTokens", num(total)),
        stat("stats.usage", usage != null ? `${I18n.Number(usage)}%` : DASH),
        stat("stats.inputTokens", num(tokens ? tokens.input : null)),
        stat("stats.outputTokens", num(tokens ? tokens.output : null)),
        stat("stats.reasoningTokens", num(tokens ? tokens.reasoning : null)),
        ui.col(STAT, [
            ui.text(I18n.T("stats.cacheTokens"), STAT_NAME),
            ui.text(`${num(tokens ? tokens.read : null)} / ${num(tokens ? tokens.write : null)}`, STAT_VALUE),
        ]),
        stat("stats.userMessages", count("user")),
        stat("stats.assistantMessages", count("assistant")),
    ];
    if (costValue != null) {
        cells.push(stat("stats.totalCost", costValue));
    }
    cells.push(stat("stats.sessionCreated", time(session ? session.created : null)));
    cells.push(stat("stats.lastActivity", time(session ? session.usageCreated : null)));
    const lines = [];
    if (wide) {
        for (let i = 0; i < cells.length; i += 2) {
            lines.push(ui.row(STAT_LINE, [cells[i], cells[i + 1] ?? ui.col(STAT, [])]));
        }
    } else {
        for (const cell of cells) {
            lines.push(ui.row(STAT_LINE, [cell]));
        }
    }
    return ui.col(STATS, lines);
}

// `sessionExportFilename`: the title (or slug, or id) lowercased, runs of anything but letters,
// digits, `_` and `-` as one `-`, at most 250, trimmed of `-`, plus `.json`.
function filename(info, id) {
    let name = id;
    for (const k of ["title", "slug"]) {
        const v = info && typeof info === "object" ? info[k] : null;
        if (typeof v === "string" && v !== "") {
            name = v;
            break;
        }
    }
    let clean = name.toLowerCase().replace(/[^a-z0-9_-]+/g, "-").replace(/--+/g, "-");
    clean = clean.slice(0, 250).replace(/^-+/, "").replace(/-+$/, "");
    return `${clean === "" ? id : clean}.json`;
}

function startExport(env, sid) {
    env.state.export = { kind: "exporting", sessionId: sid };
    env.refresh();
    task.spawn(async () => {
        const I18n = env.I18n;
        function failed(err) {
            env.state.export = { kind: "idle" };
            env.refresh();
            env.Toast.Error(
                I18n.T("export.failed.title"),
                err && err !== "" ? err : I18n.T("export.failed.description")
            );
        }
        // Matches `packages/app/src/session/export.ts:11` (60 s export timeout).
        const res = await env.Server.RequestAsync("GET", `/api/session/${sid}`, null, { timeout: 60 });
        if (!res.ok || res.json == null || typeof res.json !== "object") {
            return failed(res.error);
        }
        const info = json.member(res.text, "data") || res.text;
        const messages = [];
        let cursor = null;
        do {
            // A cursor carries its order; the server refuses both together.
            const path = cursor
                ? `/api/session/${sid}/message?limit=200&cursor=${env.Server.EncodeUri(cursor)}`
                : messagesPath(sid);
            const pageRes = await env.Server.RequestAsync("GET", path, null, { timeout: 60 });
            if (!pageRes.ok || pageRes.json == null || typeof pageRes.json !== "object") {
                return failed(pageRes.error);
            }
            for (const item of json.items(json.member(pageRes.text, "data") || "[]")) {
                messages.push(item);
            }
            const next =
                pageRes.json &&
                typeof pageRes.json === "object" &&
                pageRes.json.cursor &&
                typeof pageRes.json.cursor === "object"
                    ? pageRes.json.cursor.next
                    : null;
            cursor = typeof next === "string" ? next : null;
        } while (cursor != null);
        const raw = `{"info":${info === "" ? "{}" : info},"messages":[${messages.join(",")}]}`;
        const name = filename(
            res.json && typeof res.json === "object" ? (res.json.data || res.json) : null,
            sid
        );
        const saved = await env.Workspace.SaveDownloadAsync(name, json.pretty(raw));
        env.state.export = { kind: "idle" };
        env.refresh();
        if (saved.error) {
            env.Toast.Error(I18n.T("export.failed.title"), saved.error);
        } else {
            env.Toast.Info(
                I18n.T("export.success.title"),
                I18n.T("export.success.description", { filename: name })
            );
        }
    });
}

function rawMessages(env, view, sid, raws, generation, exporting, look) {
    const disabled = exporting || sid === "";
    const words = env.I18n.T("export.session");
    const exportBtn = ui.row(
        EXPORT,
        {
            label: words,
            opacity: disabled ? 0.5 : 1,
            onPress: disabled
                ? null
                : view.Handler(() => {
                      startExport(env, sid);
                  }),
        },
        [ui.icon("download", EXPORT_ICON), ui.text(words, EXPORT_TEXT)]
    );
    const head = ui.row(RAW_HEAD, [ui.text(env.I18n.T("rawMessages.title"), HEADING), exportBtn]);
    const open = env.state.open;
    // Each row's own version: whether it shows its JSON. The list's moves with the messages and
    // the look, so opening one row rebuilds that row alone.
    const opened = raws.map((m) => open[m.id] === true);
    function row(i) {
        const m = raws[i];
        const id = m.id;
        const kind = m.kind;
        const isOpen = opened[i];
        const first = i === 0;
        const last = i === raws.length - 1;
        const created = m.created;
        const header = ui.row(
            first ? RAW_ROW : RAW_ROW_NEXT,
            {
                key: `raw-${id}`,
                label: `${kind} ${id}`,
                corners: RAW_CORNERS[first ? 1 : 0][last && !isOpen ? 1 : 0],
                onPress: view.Handler(() => {
                    if (open[id]) {
                        delete open[id];
                    } else {
                        open[id] = true;
                    }
                    env.state.toggles += 1;
                    env.refresh();
                }),
            },
            [
                ui.text(`${kind} `, RAW_KIND),
                ui.text(`\u2022 ${id}`, RAW_ID),
                ui.text(typeof created === "number" ? env.I18n.Date(created, "dateTime") : "-", RAW_TIME),
                ui.icon("chevron-grabber-vertical", RAW_CHEVRON),
            ]
        );
        const body = isOpen
            ? ui.col(last ? RAW_BODY_LAST : RAW_BODY, { key: `raw-body-${id}` }, [
                  ui.text(json.pretty(m.text), RAW_JSON),
              ])
            : false;
        // The list keys a row's root, so the row's own key sits a level down.
        return ui.col(i > 0 ? RAW_WRAP : RAW_WRAP_FIRST, [header, body]);
    }
    return ui.col(RAW_SECTION, [
        head,
        // Only the rows the scroll shows are built, as they come into view.
        ui.virtualList({
            key: "context-raw",
            scrollY: false,
            w: "full",
            count: raws.length,
            estimatedRowHeight: 32,
            version: `${generation}:${look}`,
            rowVersions: opened,
            renderRow: row,
        }),
    ]);
}

// One page of a session's messages, newest first, and the cursor past it; split once per answer.
// Null while it loads.
function page(env, path, version) {
    // The host splits the page off the UI thread (`items`).
    const res = env.Server.Resource(path, version, true);
    if (res.status !== "ready") {
        return [null, null, res.generation];
    }
    const cached = env.state.pages[path];
    if (cached && cached.generation === res.generation) {
        return [cached.raws, cached.next, res.generation];
    }
    const items = res.items || [];
    const raws = [];
    for (const item of items) {
        raws.push({ text: item.text, id: item.id, kind: item.kind, created: item.created });
    }
    const data = res.json && typeof res.json === "object" ? res.json : {};
    const next =
        data.cursor && typeof data.cursor === "object" && typeof data.cursor.next === "string"
            ? data.cursor.next
            : null;
    env.state.pages[path] = { generation: res.generation, raws, next };
    return [raws, next, res.generation];
}

// Desktop's rows for the inbox's undelivered prompts and synthetic inputs, after `shown`: each
// `{ id, type, ...payload, time: { created } }` (`data.ts` `materializeInboxMessage`), unless the
// transcript already holds it.
function pending(inbox, shown) {
    if (inbox.status !== "ready") {
        return;
    }
    const have = {};
    for (const m of shown) {
        have[m.id] = true;
    }
    const listed = inbox.items || [];
    for (const item of listed) {
        const kind = item.kind;
        const id = item.id;
        if ((kind === "user" || kind === "synthetic") && !have[id]) {
            const payload = json.member(item.text, "payload") || "{}";
            const match = payload.match(/^\s*\{([\s\S]*)\}\s*$/);
            const inner = match ? match[1] : "";
            const members = /\S/.test(inner) ? `${inner},` : "";
            const raw = `{"id":${json.member(item.text, "id") || '""'},"type":"${kind}",${members}"time":{"created":${item.created ?? 0}}}`;
            shown.push({ text: raw, id, kind, created: item.created });
        }
    }
}

// Session `sid`'s messages as Desktop holds them (`data.session.message.list`), oldest first: from
// the host's `windowStart` (the window's arithmetic is the host's, `context_window.rs`) to the
// newest, read newest first in pages (80, then 100 at a time) until the start shows. Null until
// they're known; what showed stays while a page loads.
function prunePages(env, keep) {
    for (const cachedPath of Object.keys(env.state.pages)) {
        if (!keep[cachedPath]) {
            delete env.state.pages[cachedPath];
            env.Server.Invalidate(cachedPath);
        }
    }
}

function held(env, sid, session) {
    // Switching sessions releases the previous session's cached pages and Server.Resource entries
    // immediately so multi-megabyte raw message histories do not accumulate toward the VM heap cap.
    const prev = env.state.session;
    if (prev !== sid) {
        if (prev != null && prev !== "") {
            delete env.state.parsed[prev];
            const prefix = `/api/session/${prev}/`;
            for (const cachedPath of Object.keys(env.state.pages)) {
                if (cachedPath.startsWith(prefix)) {
                    delete env.state.pages[cachedPath];
                }
            }
            env.Server.Invalidate(prefix);
        }
        env.state.session = sid;
    }
    const start = session ? session.windowStart : null;
    if (start === "") {
        return [null, "unknown"];
    }
    // The newest page is read again only as new messages come (`messagesVersion`); a window
    // that grows as the reader scrolls back reads further pages, each once.
    let path = latestPath(sid);
    let version = session ? session.messagesVersion : 0;
    // Desktop lists each undelivered prompt and synthetic input after the messages (`data.ts`
    // `materializeInboxMessage`).
    // Asked for with the newest page, so both reads go at once.
    const inbox = env.Server.Resource(`/api/session/${sid}/inbox`, version, true);
    page(env, path, version);
    if (inbox.status === "loading") {
        const cached = env.state.parsed[sid];
        return [cached ? cached.raws : null, cached ? cached.key : "loading"];
    }
    let key = `${start}:${inbox.generation}`;
    const newest = [];
    const used = {};
    while (true) {
        used[path] = true;
        const [raws, next, generation] = page(env, path, version);
        if (raws == null) {
            const cached = env.state.parsed[sid];
            return [cached ? cached.raws : null, cached ? cached.key : key];
        }
        key += `:${generation}`;
        const cached = env.state.parsed[sid];
        if (cached && cached.key === key) {
            prunePages(env, used);
            return [cached.raws, key];
        }
        let found = false;
        for (const m of raws) {
            newest.push(m);
            if (m.id === start) {
                found = true;
                break;
            }
        }
        if (found || start == null || next == null) {
            prunePages(env, used);
            const shown = [];
            for (let i = newest.length - 1; i >= 0; i--) {
                shown.push(newest[i]);
            }
            pending(inbox, shown);
            env.state.parsed[sid] = { key, raws: shown };
            return [shown, key];
        }
        // Older pages hardly change; the newest page's read carries the session's version.
        path = `/api/session/${sid}/message?limit=100&cursor=${env.Server.EncodeUri(next)}`;
        version = 0;
    }
}

tab.panel = function (env, view, props) {
    const sid = props.sessionId;
    const session = env.Sessions.Get(sid);
    const [raws, generation] = held(env, sid, session);
    const wide = props.width >= 512;
    const exp = env.state.export;
    const exporting = exp.kind === "exporting" && exp.sessionId === sid;
    const look = `${env.Theme.Current().id}:${env.Theme.IsDark()}:${env.I18n.Locale().id}`;
    const version = `${session ? session.version : null}:${generation}:${env.state.toggles}:${exporting}:${wide}:${Math.round(props.width)}:${props.placement}:${look}`;
    return view.Memo(`panel-${sid}`, version, () => {
        // The figures move only with the session and its messages: a rebuild for a raw message
        // opening or an export reuses them.
        const figures = `${session ? session.version : null}:${generation}:${wide}:${look}`;
        const content = ui.col(CONTENT, [
            view.Memo(`stats-${sid}`, figures, () => stats(env, session, sid, raws, wide)),
            rawMessages(env, view, sid, raws || [], generation, exporting, look),
        ]);
        // The side region's tab sits 8 under the strip; a narrow window's view has no strip.
        return ui.col(props.placement === "mobile" ? TAB_MOBILE : TAB, [
            ui.col(SCROLL, [content]),
        ]);
    });
};

module.exports = tab;
