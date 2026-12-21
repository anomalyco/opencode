// A single view of the current server/session. Resource owns the JSON; every loaded page stays
// read by the panel, so scrolling back never refetches.
const plugin = require("@opencode/plugin");

module.exports = plugin.defineWindow((ctx) => {
    const I18n = ctx.GetService("I18n");
    const Layout = ctx.GetService("Layout");
    const Server = ctx.GetService("Server");
    const Servers = ctx.GetService("Servers");
    const Sessions = ctx.GetService("Sessions");
    const Diagnostics = ctx.GetService("Diagnostics");
    const changed = ctx.CreateSignal();
    const state = {
        server: "", session: "", turn: null, filter: "all", pages: 1, scroll: 0,
        shown: null, collected: null, collectSeq: 0, prompts: null, view: null,
        files: new Map(), group: false, revision: 0,
        playback: { status: "idle" },
    };
    const enabled = () => Diagnostics.Get("media.enabled") === "on";
    const kinds = ["image", "video", "audio", "document"];

    function stopPlayback() {
        if (state.playback.status !== "idle") require("./player").dispatch(env, { type: "stop" });
        if (env.Dialog.IsOpen("video")) env.Dialog.Close();
    }

    function clearCache() {
        state.collected = null;
        state.prompts = null;
        state.view = null;
    }

    function select(session) {
        const server = Servers.Current() || "local";
        if (state.session === session && state.server === server) return;
        stopPlayback();
        state.server = server;
        state.session = session;
        state.turn = null;
        state.filter = "all";
        state.pages = 1;
        state.scroll = 0;
        state.shown = null;
        clearCache();
        state.files.clear();
        state.revision++;
    }

    // Refetches the loaded pages in place; the list keeps its scroll position.
    function reset() {
        state.revision++;
        clearCache();
        changed.Fire();
    }

    // Back to the first page, for a new filter or turn.
    function restart() {
        stopPlayback();
        state.pages = 1;
        state.scroll = 0;
        reset();
    }

    // Index events come in bursts while a reply streams, and a refresh refetches every loaded
    // page in turn, so refresh at most every two seconds.
    let queued = false;
    function update(event) {
        if (queued || event.data.sessionID !== state.session || event.serverId !== state.server) return;
        queued = true;
        setTimeout(() => {
            queued = false;
            reset();
        }, 2000);
    }

    Server.OnEvent("session.asset.").Connect(update);
    Server.OnEvent("session.revert.").Connect(update);
    Server.OnEvent("session.moved").Connect(update);
    Server.Connected.Connect((up) => {
        if (up && state.session) reset();
    });

    function page(session, filter, cursor, turn) {
        if (turn) return turnPage(session, filter, turn);
        const path = `/api/experimental/session/${Server.EncodeUri(session)}/asset` +
            `?order=desc&distinct=true&counts=true&limit=48` +
            (filter === "all" ? "" : `&type=${filter}`) +
            (cursor ? `&cursor=${Server.EncodeUri(cursor)}` : "");
        return Server.Resource(path, state.revision);
    }

    // The session-wide distinct view keeps a file's first occurrence, which can be in
    // another turn. Walk consecutive rows for this turn before deduplicating by key. The whole
    // turn is one page: the panel windows the rows it draws.
    function turnPage(session, filter, turn) {
        const base = `/api/experimental/session/${Server.EncodeUri(session)}/asset?order=desc&limit=128`;
        const items = [];
        const seen = new Set();
        const counts = { image: 0, video: 0, audio: 0, document: 0 };
        const stamp = [];
        let next = "";
        for (let n = 0; n < 8; n++) {
            const res = Server.Resource(base + (next ? `&cursor=${Server.EncodeUri(next)}` : ""), state.revision);
            stamp.push(`${res.status || ""}:${res.generation === undefined ? "" : res.generation}`);
            if (!res.json || res.status === "error") return { status: res.status, generation: stamp.join(",") };
            next = res.json.cursor.next;
            for (const item of res.json.data) {
                if (!turn.messages.has(item.messageID)) {
                    if (!seen.size) continue;
                    next = "";
                    break;
                }
                if (seen.has(item.key)) continue;
                seen.add(item.key);
                counts[item.type]++;
                if (filter === "all" || filter === item.type) items.push(item);
            }
            if (!next) break;
        }
        const generation = stamp.join(",");
        if (next) return { status: "error", generation };
        return { status: "ready", generation, json: { data: items, counts, cursor: { next: null } } };
    }

    function total(counts) {
        return kinds.reduce((n, kind) => n + (counts[kind] || 0), 0);
    }

    const env = {
        state, Server, Sessions, I18n, changed, reset, restart, page, total, kinds,
        App: ctx.GetService("App"),
        Audio: ctx.GetService("Audio"),
        Video: ctx.GetService("Video"),
        Dialog: ctx.GetService("Dialog"),
        Menu: ctx.GetService("Menu"),
        System: ctx.GetService("System"),
        Workspace: ctx.GetService("Workspace"),
        Timeline: ctx.GetService("Timeline"),
        Images: ctx.GetService("Images"),
    };

    const link = "opencode-media:";
    ctx.AddLinkHandler({
        id: "turn",
        match: (target) => target.href.startsWith(link) && enabled(),
        open(target) {
            const session = Sessions.Routed();
            if (!session) return;
            let ids;
            try {
                ids = JSON.parse(target.href.slice(link.length));
            } catch {
                return;
            }
            if (!Array.isArray(ids) || !ids.length || !ids.every((id) => typeof id === "string")) return;
            select(session.id);
            state.turn = { id: ids[0], messages: new Set(ids) };
            state.filter = "all";
            restart();
            Layout.OpenPanel("main", { sessionId: session.id });
        },
    });

    ctx.AddDialog({
        id: "image",
        title: I18n.T("preview"),
        size: "fullscreen",
        render: (view, props) => require("./panel").preview(env, props.data),
    });

    ctx.AddDialog({
        id: "video",
        title: I18n.T("expand"),
        size: "fullscreen",
        render: (view, props) => require("./panel").videoPreview(env, props.data),
    });

    ctx.AddPanel({
        id: "main",
        title: I18n.T("title"),
        description: I18n.T("open"),
        icon: "photo",
        order: 35,
        width: 456,
        enabled,
        mobile: { title: I18n.T("title"), order: 35, kind: "menu", icon: "photo" },
        onClose() {
            stopPlayback();
            state.pages = 1;
            state.scroll = 0;
            state.turn = null;
            clearCache();
        },
        render(view, props) {
            select(props.sessionId);
            return require("./panel").render(env, props);
        },
    });

    ctx.AddComposerPill({
        id: "media",
        show(props) {
            // Resource retries 503 while plugins start. A disabled index also returns 503;
            // avoid those extra reads just to put a count in the composer.
            if (!props.sessionId || !enabled() || !Diagnostics.Get("media.indexed")) return null;
            select(props.sessionId);
            const res = page(props.sessionId, "all", "");
            const counts = res.json && res.json.counts;
            const n = counts && res.status !== "error" ? total(counts) : 0;
            return n ? { label: `${I18n.T("title")} · ${I18n.Number(n)}`, icon: "photo" } : null;
        },
        run: (props) => Layout.OpenPanel("main", { sessionId: props.sessionId }),
    });

    ctx.AddCommand({
        id: "open",
        title: I18n.T("open"),
        group: I18n.T("view"),
        section: "session",
        slash: { name: "media" },
        requiresSession: true,
        keywords: "gallery images audio videos documents",
        enabled,
        run: () => Layout.OpenPanel("main"),
    });
});
