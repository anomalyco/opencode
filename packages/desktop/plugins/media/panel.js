const ui = require("@opencode/ui");

const icons = { image: "photo", video: "outline-video", audio: "waveform", document: "file-document" };
const thumbnailSize = 384;
// Rows past the visible ones that get their thumbnails, and how close to the end the next page loads.
const overscan = 6;
const prefetch = 4;
const gap = 10;

function sameParts(a, b) {
    if (!a || a.length !== b.length) return false;
    for (let i = 0; i < a.length; i++) {
        if (a[i] !== b[i]) return false;
    }
    return true;
}

function clearView(state) {
    state.prompts = null;
    state.view = null;
}

function firstLineOf(text) {
    if (!text) return "";
    const nl = text.indexOf("\n");
    return nl >= 0 ? text.slice(0, nl) : text;
}

function rowAt(tops, y) {
    if (tops.length <= 1) return 0;
    let lo = 0;
    let hi = tops.length - 1;
    while (lo < hi) {
        const mid = (lo + hi + 1) >>> 1;
        if (tops[mid] <= y) lo = mid;
        else hi = mid - 1;
    }
    return lo;
}

function action(key, text, onPress, selected) {
    return ui.button({ key, text, size: "small", variant: selected ? "neutral" : "ghost-muted", onPress });
}

function caption(value, color) {
    return ui.text(value, { size: 12, lineHeight: 18, color, noWrap: true, fadeOut: true, shrink: true, minW: 0 });
}

function infoText(env, item) {
    const source = env.I18n.T(item.source);
    if (!item.bytes) return source;
    const size = item.bytes < 1024 ? `${item.bytes} B`
        : item.bytes < 1048576 ? `${env.I18n.Number(Math.ceil(item.bytes / 1024))} KB`
        : `${env.I18n.Number(Math.round(item.bytes / 104857.6) / 10)} MB`;
    return `${source}  ·  ${size}`;
}

// Inline and legacy images have no blob ID. Only fetch the owning message when the card is visible.
function attachmentImage(env, item, maxSize) {
    const path = `/api/session/${env.Server.EncodeUri(item.sessionID)}/message/${env.Server.EncodeUri(item.messageID)}`;
    const message = env.Server.Resource(path, env.state.revision).json?.data;
    if (!message) return null;
    // Both file:<index> and tool:<callID>:<index> end in the file's position in its list.
    const index = Number(item.id.slice(item.id.lastIndexOf(":") + 1));
    const file = message.type === "user" ? message.files?.[index]
        : message.content?.find((part) => part.type === "tool" && part.id === item.callID)?.state.content?.[index];
    if (file?.data) return env.Images.Load(`data:${file.mime};base64,${file.data}`, { maxSize });
    if (file?.uri?.startsWith("data:")) return env.Images.Load(file.uri, { maxSize });
    if (file?.uri?.startsWith("media:")) {
        const hash = env.Server.EncodeUri(file.uri.slice("media:".length));
        return env.Images.Load(`/api/experimental/media/${hash}`, { maxSize });
    }
    return null;
}

function load(env, file, maxSize) {
    if (file.attachment) {
        // Reuse the handle across redraws unless the host evicted it while the card was off screen.
        const image = file.attachment[maxSize];
        if (image && env.Images.State(image).status !== "failed") return image;
        file.attachment[maxSize] = attachmentImage(env, file.attachment.item, maxSize);
        return file.attachment[maxSize];
    }
    return file.src ? env.Images.Load(file.src, { maxSize })
        : env.Images.LoadWorkspace(file.path, { maxSize });
}

function fileMenu(env, file) {
    if (!file.local) return undefined;
    return async (event) => {
        const platform = env.App.Platform;
        const reveal = platform === "macos" ? "showInFinder"
            : platform === "windows" ? "rune.image.revealExplorer" : "rune.image.revealFolder";
        const picked = await env.Menu.OpenAsync({
            x: event.x, y: event.y, label: file.name,
            items: [
                ...(file.clip && file.path ? [{ id: "open", title: env.I18n.T("openFile") }] : []),
                { id: "reveal", title: env.I18n.T(reveal) },
                { id: "copy", title: env.I18n.T("copyUrl") },
            ],
        });
        if (picked === "open") env.Workspace.OpenFile(env.state.session, file.path);
        if (picked === "reveal") env.System.Reveal(file.local);
        if (picked === "copy") {
            const parts = file.local.split("/");
            const drive = platform === "windows" ? `/${parts.shift()}/` : "";
            env.System.CopyText(`file://${drive}${parts.map((part) => env.Server.EncodeUri(part)).join("/")}`);
        }
    };
}

function preview(env, { images, index }) {
    const file = images[index];
    const full = load(env, file, 2048);
    // Keep the thumbnail visible while the larger copy decodes.
    const image = full && env.Images.State(full).status === "loading" ? load(env, file, thumbnailSize) : full;
    const rtl = env.I18n.Direction() === "rtl";
    const forward = rtl ? "ArrowLeft" : "ArrowRight";
    function step(delta) {
        const next = index + delta;
        if (images[next]) env.Dialog.Open("image", { images, index: next });
    }
    const unavailable = caption(env.I18n.T("unavailable"), "text-muted");
    const body = [
        ui.dialogHeader({ title: file.name, wrapTitle: false }),
        ui.frame({ direction: "row", w: "full", grow: 1, minH: 0, center: true, px: 12, pb: 12, onContextMenu: fileMenu(env, file) }, [
            image ? ui.image({ image, label: file.name, w: "full", h: "full", fit: "contain" }, unavailable) : unavailable,
        ]),
    ];
    if (images.length > 1) {
        // Focus inside the frame so it receives arrows as soon as the dialog opens.
        const last = index === images.length - 1;
        body.push(ui.row({ w: "full", center: true, gap: 12, pb: 12 }, [
            ui.iconButton({
                key: "media-previous", icon: rtl ? "outline-arrow-right" : "outline-arrow-left",
                label: env.I18n.T("previousImage"), autofocus: last,
                disabled: index === 0, onPress: () => step(-1),
            }),
            caption(`${env.I18n.Number(index + 1)} / ${env.I18n.Number(images.length)}`, "text-muted"),
            ui.iconButton({
                key: "media-next", icon: rtl ? "outline-arrow-left" : "outline-arrow-right",
                label: env.I18n.T("nextImage"), autofocus: !last,
                disabled: last, onPress: () => step(1),
            }),
        ]));
    }
    return ui.frame({
        direction: "col", w: "full", h: "full", keys: ["ArrowLeft", "ArrowRight"],
        onKey: (event) => step(event.keyName === forward ? 1 : -1),
    }, body);
}

function localFile(env, absolute) {
    if (!absolute || !env.Server.IsLocal() || env.App.Platform === "web") return null;
    // Match the timeline's local paths: no UNC shares, device paths or machine prefixes.
    if (env.App.Platform === "windows") {
        return /^[a-z]:[/\\]/i.test(absolute) ? absolute.replace(/\\/g, "/") : null;
    }
    return absolute.startsWith("/") && !absolute.startsWith("//") ? absolute : null;
}

function mediaSource(env, item, local, path) {
    if (item.type !== "image" && item.type !== "audio" && item.type !== "video") return null;
    if (item.blobID) return `/api/experimental/blob/${env.Server.EncodeUri(item.blobID)}/content`;
    if (path || !local) return null;
    // Like timeline images, read indexed exports outside the workspace through
    // the server in their own directory. Preserve the slash in / and C:/.
    const slash = local.lastIndexOf("/");
    const directory = local.slice(0, slash === 0 || local[slash - 1] === ":" ? slash + 1 : slash);
    const name = local.slice(slash + 1);
    return `/api/fs/read/${env.Server.EncodeUri(name)}?location%5Bdirectory%5D=${env.Server.EncodeUri(directory)}`;
}

// Cached per item: each landing thumbnail redraws the panel, which lays out every loaded item again.
function file(env, props, item) {
    const key = `${item.id}:${item.blobID || item.key}:${item.environmentID || ""}:${item.path || ""}:${props.directory || ""}`;
    const cached = env.state.files.get(key);
    if (cached) return cached;
    const name = item.name || item.path || item.mime;
    const absolute = item.environmentID === "local" ? item.path : null;
    const path = absolute ? env.Workspace.Relative(absolute, props.directory) : null;
    const local = localFile(env, absolute);
    const src = mediaSource(env, item, local, path);
    const playable = (item.type === "audio" || item.type === "video") && env.App.Platform !== "web";
    const clip = playable ? src || local : null;
    const attachment = item.type === "image" && !src && item.key.startsWith("sha256:") ? { item } : null;
    const preview = item.type === "image" && Boolean(src || attachment || (path && local));
    const out = { name, path, local, src, clip, attachment, preview };
    env.state.files.set(key, out);
    return out;
}

function videoPreview(env, item) {
    const player = require("./player").player(env, item, true);
    return ui.col({ w: "full", h: "full" }, [
        ui.dialogHeader({ title: item.file.name, wrapTitle: false }),
        ui.frame({
            direction: "col", w: "full", grow: 1, minH: 0, px: 12, pb: 12,
            role: "button", label: env.I18n.T(player.help), onPress: player.press, onContextMenu: fileMenu(env, item.file),
        }, [player.face]),
    ]);
}

function card(env, props, item, width) {
    const { name, path } = item.file;
    const player = item.file.clip ? require("./player").player(env, item) : null;
    const image = item.file.preview ? load(env, item.file, thumbnailSize) : null;
    const fallback = player ? player.face : ui.icon(icons[item.type], { size: 24, color: "text-muted" });
    const open = player ? player.press
        : item.file.preview ? () => env.Dialog.Open("image", { images: props.images, index: props.images.indexOf(item.file) })
        : path ? () => env.Workspace.OpenFile(props.sessionId, path) : undefined;
    const height = Math.floor(width * 0.68);
    const face = image ? ui.image({ image, w: "full", h: height, fit: "cover", radius: 6 }, fallback) : fallback;
    return ui.frame({
        direction: "col",
        key: `media-card-${item.id}`, w: width, gap: 4, radius: 6, label: name,
        help: env.I18n.T(player ? player.help : item.file.preview ? "preview" : path ? "openFile" : "unavailable"),
        role: open ? "button" : undefined, hover: open ? "surface-hover" : undefined, onPress: open,
        onContextMenu: fileMenu(env, item.file),
    }, [
        ui.row({ w: "full", h: height, center: true, fill: "surface-2", radius: 6, clip: true }, [face]),
        ui.col({ w: "full", px: 4, py: 2 }, [
            caption(name, "text-chrome"), caption(player?.info || infoText(env, item), "text-muted"),
        ]),
    ]);
}

function chunk(rows, items, columns) {
    for (let i = 0; i < items.length; i += columns) {
        const slice = items.slice(i, i + columns);
        rows.push({ key: `cards-${slice[0].id}`, items: slice });
    }
}

// Project user turns to minimal records so assistant strings release immediately for GC.
// Keep a strictly increasing frontier of truthy timestamps so binary search matches the
// backward scan bit-for-bit across missing (0), duplicate, and out-of-order timestamps.
function loadPrompts(env, sessionId, promptStamp) {
    const state = env.state;
    if (state.prompts && sameParts(state.prompts.stamp, promptStamp)) return state.prompts.data;
    const turns = env.Timeline.Turns(sessionId);
    const list = [];
    const firstById = new Map();
    const lastById = new Map();
    const timed = [];
    for (let i = 0; i < turns.length; i++) {
        const turn = turns[i];
        if (turn.role !== "user") continue;
        const index = list.length;
        const timestamp = turn.timestamp;
        list.push({ messageId: turn.messageId, timestamp, firstLine: firstLineOf(turn.text) });
        if (!firstById.has(turn.messageId)) firstById.set(turn.messageId, index);
        lastById.set(turn.messageId, index);
        if (timestamp) {
            while (timed.length && timed[timed.length - 1].timestamp >= timestamp) timed.pop();
            timed.push({ timestamp, index });
        }
    }
    const data = { list, firstById, lastById, timed };
    // Defer caching while the transcript is empty/unloaded so `Dep::TimelineTurns` stays
    // registered until turns arrive; once populated, the next render drops it.
    state.prompts = turns.length ? { stamp: promptStamp, data } : null;
    return data;
}

function findPrompt(prompts, item) {
    const byId = prompts.lastById.get(item.messageID);
    const idIndex = byId === undefined ? -1 : byId;
    const timed = prompts.timed;
    let tsIndex = -1;
    if (timed.length) {
        const created = item.time.created;
        let lo = 0;
        let hi = timed.length - 1;
        while (lo <= hi) {
            const mid = (lo + hi) >>> 1;
            if (timed[mid].timestamp > created) {
                hi = mid - 1;
            } else {
                tsIndex = timed[mid].index;
                lo = mid + 1;
            }
        }
    }
    return idIndex > tsIndex ? idIndex : tsIndex;
}

// Earlier messages have no loaded turn to jump to.
function grouped(env, props, items, columns, promptStamp) {
    const prompts = loadPrompts(env, props.sessionId, promptStamp);
    const turn = env.state.turn;
    const found = turn ? prompts.firstById.get(turn.id) : undefined;
    const selected = found === undefined ? -1 : found;
    const groups = [];
    for (const item of items) {
        const index = selected >= 0 ? selected : findPrompt(prompts, item);
        let group = groups[groups.length - 1];
        if (!group || group.index !== index) {
            group = { index, items: [] };
            groups.push(group);
        }
        group.items.push(item);
    }
    const rows = [];
    for (const group of groups) {
        rows.push({ key: `turn-${group.items[0].id}`, prompt: prompts.list[group.index], index: group.index, first: !rows.length });
        chunk(rows, group.items, columns);
    }
    return rows;
}

function heading(env, props, row) {
    const prompt = row.prompt;
    const title = prompt ? env.I18n.T("turn", { number: row.index + 1 }) : env.I18n.T("earlier");
    const label = prompt && prompt.firstLine ? `${title}  ·  ${prompt.firstLine}` : title;
    const text = caption(label, "text-muted");
    const header = prompt ? ui.row({
        key: `media-turn-${prompt.messageId}`, role: "button", label, help: env.I18n.T("jump"),
        w: "full", align: "center", px: 4, py: 4, gap: 4, radius: 4, hover: "surface-hover",
        onPress: () => env.Timeline.ScrollToMessage(props.sessionId, prompt.messageId, { highlight: true }),
    }, [text, ui.icon("arrow-up-right", { size: 14, color: "text-muted" })]) : ui.row({ w: "full", px: 4, py: 4 }, [text]);
    return ui.col({ key: `media-${row.key}`, w: "full", h: row.h, justify: "end" }, [header]);
}

// Every loaded page, newest first. While a refresh moves a later page's cursor, the list keeps
// what it showed instead of shrinking back to the first page. Still reads each loaded page via
// `env.page` so `Server.Resource` keeps `Dep::Resource` subscribed across cache hits.
function collect(env, props) {
    const state = env.state;
    const turnKey = state.turn ? state.turn.id : "";
    const key = `${props.sessionId}:${turnKey}:${state.filter}`;
    const stamp = [props.sessionId, state.server, turnKey, state.filter, state.revision, state.pages];
    const fetched = [];
    let cursor = "";
    let status = "ready";
    for (let n = 0; n < state.pages; n++) {
        const res = env.page(props.sessionId, state.filter, cursor, state.turn);
        stamp.push(res.status, res.generation);
        const page = res.json;
        if (res.status === "error" || !page || !Array.isArray(page.data) || !page.counts) {
            status = res.status === "loading" ? "loading" : "failed";
            break;
        }
        fetched.push(page);
        cursor = page.cursor && page.cursor.next;
        if (!cursor) break;
    }
    const cached = state.collected;
    if (cached && sameParts(cached.stamp, stamp)) return cached;
    if (cached && (cached.stamp[0] !== props.sessionId || cached.stamp[1] !== state.server || cached.stamp[4] !== state.revision)) {
        clearView(state);
    }
    const items = [];
    const seen = new Set();
    let counts = null;
    for (const page of fetched) {
        counts = counts || page.counts;
        for (const item of page.data) {
            if (seen.has(item.id)) continue;
            seen.add(item.id);
            items.push(item);
        }
    }
    const last = state.shown;
    let result;
    if (status === "loading" && last && last.key === key && last.items.length > items.length) {
        result = last;
    } else {
        state.shown = { key, items, counts, status, pages: state.pages, more: status === "ready" && Boolean(cursor) };
        result = state.shown;
    }
    state.collectSeq = (state.collectSeq || 0) + 1;
    state.collected = { stamp, id: state.collectSeq, result };
    return state.collected;
}

function project(env, props, collected, columns, cardHeight) {
    const state = env.state;
    const byTurn = Boolean(state.turn || state.group);
    // Read `Sessions.Get` before the cache check in turn-grouped modes so `Dep::Session` stays
    // subscribed (invariant across intra-step streaming text deltas, unlike `Dep::TimelineTurns`)
    // and older history prepends invalidate cached turn grouping and indices.
    const session = byTurn ? env.Sessions.Get(props.sessionId) : null;
    const messageCount = session && session.messages !== undefined && session.messages !== null ? session.messages : null;
    const windowStart = session && session.windowStart !== undefined && session.windowStart !== null ? session.windowStart : null;
    const turnKey = state.turn ? state.turn.id : "";
    const directory = props.directory || "";
    const stamp = [collected.id, messageCount, windowStart, directory, byTurn, turnKey, columns, cardHeight];
    if (state.view && sameParts(state.view.stamp, stamp)) return state.view.data;
    if (!byTurn) state.prompts = null;
    const list = collected.result;
    const items = list.items.map((item) => ({ ...item, file: file(env, props, item) }));
    // Keep the loaded image order across turn headings, even if the index refreshes while open.
    const images = items.filter((item) => item.file.preview).map((item) => item.file);
    const rows = byTurn ? grouped(env, props, items, columns, [collected.id, messageCount, windowStart]) : [];
    if (!byTurn) chunk(rows, items, columns);
    if (list.more || list.status !== "ready") rows.push({ key: "footer", footer: true });

    // Rows have fixed heights, so the column windows itself: only rows near the view are built
    // (and load thumbnails); spacers stand in for the rest.
    const tops = [];
    let total = 0;
    for (const row of rows) {
        row.h = row.items ? cardHeight + 44 : row.footer ? 34 : row.first ? 26 : 34;
        tops.push(total);
        total += row.h + gap;
    }
    const data = { rows, images, tops, total };
    state.view = !byTurn || state.prompts ? { stamp, data } : null;
    return data;
}

function render(env, props) {
    const { I18n, state, kinds } = env;
    const collected = collect(env, props);
    const list = collected.result;
    const counts = list.counts || {};
    const count = state.filter === "all" ? env.total(counts) : counts[state.filter];
    const filters = ["all", ...kinds].map((kind) => ({
        id: kind, key: `media-filter-${kind}`, icon: icons[kind] || "dot-grid",
        label: I18n.T(kind) + (list.counts && kind !== "all" ? ` (${counts[kind]})` : ""),
    }));
    const toolbar = ui.row({ w: "full", align: "center", gap: 6, px: 12, py: 8 }, [
        ui.segmented({
            key: "media-filter", items: filters, value: state.filter,
            onChange(event) {
                state.filter = event.value || "all";
                env.restart();
            },
        }),
        ui.row({ grow: 1 }, []),
        state.turn ? action("media-session", I18n.T("session"), () => {
            state.turn = null;
            env.restart();
        }, false) : action("media-group", I18n.T(state.group ? "grid" : "byTurn"), () => {
            state.group = !state.group;
            state.scroll = 0;
            env.changed.Fire();
        }, false),
    ]);
    const frame = (children) => ui.col({ key: "media-panel", w: "full", h: "full", fill: "bg-base" }, [toolbar, ...children]);
    if (!list.counts) {
        clearView(state);
        const body = list.status === "loading" ? [caption(I18n.T("loading"), "text-muted")] : [
            ui.text(I18n.T("failed"), { size: 13, lineHeight: 20, color: "text-muted", wrap: true }),
            action("media-retry", I18n.T("retry"), env.reset, true),
        ];
        return frame([ui.col({ w: "full", gap: 12, px: 12, pb: 16 }, body)]);
    }
    const summary = ui.row({ w: "full", align: "center", gap: 6, px: 12, pb: 8 }, [
        caption(`${I18n.T(state.filter)}  ·  ${I18n.Number(count)}`, "text-muted"),
        ui.row({ grow: 1 }, []),
        ui.iconButton({ key: "media-refresh", icon: "refresh", size: "small", variant: "ghost-muted", label: I18n.T("refresh"), onPress: env.reset }),
    ]);
    if (!list.items.length) {
        clearView(state);
        return frame([summary, ui.col({ w: "full", px: 12 }, [caption(I18n.T("empty"), "text-muted")])]);
    }

    const available = Math.max(96, props.width - 28);
    const columns = Math.max(1, Math.min(4, Math.floor((available + 10) / 206)));
    const width = Math.floor((available - (columns - 1) * 10) / columns);
    const cardHeight = Math.floor(width * 0.68);
    const { rows, images, tops, total } = project(env, props, collected, columns, cardHeight);
    const viewport = Math.max(200, props.height);
    const first = rowAt(tops, state.scroll);
    const last = rowAt(tops, state.scroll + viewport);
    // Load the next page before the end comes into view.
    if (list.more && last >= rows.length - prefetch && state.pages === list.pages) {
        state.pages++;
        return render(env, props);
    }
    const lo = Math.max(0, first - overscan);
    const hi = Math.min(rows.length, last + overscan + 1);
    const cardProps = { ...props, images };
    const built = rows.slice(lo, hi).map((row) => {
        if (row.footer) return ui.row({ key: "media-footer", w: "full", h: row.h, center: true, gap: 8 }, list.status === "failed"
            ? [caption(I18n.T("failed"), "text-muted"), action("media-retry", I18n.T("retry"), env.reset, true)]
            : [caption(I18n.T("loading"), "text-muted")]);
        if (!row.items) return heading(env, props, row);
        return ui.row({ key: `media-${row.key}`, gap: 10, w: "full", h: row.h }, row.items.map((item) => card(env, cardProps, item, width)));
    });
    const above = lo > 0 ? [ui.box({ key: "media-above", w: "full", h: tops[lo] - gap })] : [];
    const below = hi < rows.length ? [ui.box({ key: "media-below", w: "full", h: total - gap - tops[hi] })] : [];
    const listKey = `media-list-${state.turn ? state.turn.id : "session"}-${state.filter}-${state.group ? "turns" : "grid"}`;
    return frame([summary, ui.col({
        key: listKey, w: "full", grow: 1, minH: 0, scrollY: true,
        onScroll(event) {
            state.scroll = event.y;
            const top = rowAt(tops, event.y);
            const bottom = rowAt(tops, event.y + viewport);
            const escaped = (top < lo + 2 && lo > 0) || (bottom > hi - 3 && hi < rows.length);
            const more = list.more && bottom >= rows.length - prefetch;
            if (escaped || more) env.changed.Fire();
        },
    }, [
        ui.col({ w: "full", gap, px: 12, pb: 16 }, [...above, ...built, ...below]),
    ])]);
}

module.exports = { render, preview, videoPreview };
