// A single view of the current server/session. Resource owns the JSON and evicts unused pages.
const plugin = require("@opencode/plugin");

module.exports = plugin.defineWindow((ctx) => {
    const I18n = ctx.GetService("I18n");
    const Layout = ctx.GetService("Layout");
    const Server = ctx.GetService("Server");
    const Servers = ctx.GetService("Servers");
    const Sessions = ctx.GetService("Sessions");
    const Diagnostics = ctx.GetService("Diagnostics");
    const changed = ctx.CreateSignal();
    const state = { server: "", session: "", turn: null, filter: "all", cursors: [], group: false, revision: 0 };
    const enabled = () => Diagnostics.Get("media.enabled") === "on";
    const kinds = ["image", "video", "audio", "document"];

    function select(session) {
        const server = Servers.Current() || "local";
        if (state.session === session && state.server === server) return;
        state.server = server;
        state.session = session;
        state.turn = null;
        state.cursors = [];
        state.filter = "all";
        state.revision++;
    }

    function reset() {
        state.cursors = [];
        state.revision++;
        changed.Fire();
    }

    function update(event) {
        if (event.data.sessionID === state.session && event.serverId === state.server) reset();
    }

    Server.OnEvent("session.asset.").Connect(update);
    Server.OnEvent("session.revert.").Connect(update);
    Server.OnEvent("session.moved").Connect(update);
    Server.Connected.Connect((up) => {
        if (up && state.session) reset();
    });

    function page(session, filter, cursor, turn) {
        if (turn) return turnPage(session, filter, cursor, turn);
        const path = `/api/experimental/session/${Server.EncodeUri(session)}/asset` +
            `?order=desc&distinct=true&counts=true&limit=24` +
            (filter === "all" ? "" : `&type=${filter}`) +
            (cursor ? `&cursor=${Server.EncodeUri(cursor)}` : "");
        return Server.Resource(path, state.revision);
    }

    // The session-wide distinct view keeps a file's first occurrence, which can be in
    // another turn. Walk consecutive rows for this turn before deduplicating by key.
    function turnPage(session, filter, cursor, turn) {
        const base = `/api/experimental/session/${Server.EncodeUri(session)}/asset?order=desc&limit=128`;
        const items = [];
        const seen = new Set();
        const counts = { image: 0, video: 0, audio: 0, document: 0 };
        let next = "";
        for (let n = 0; n < 8; n++) {
            const res = Server.Resource(base + (next ? `&cursor=${Server.EncodeUri(next)}` : ""), state.revision);
            if (!res.json || res.status === "error") return res;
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
        if (next) return { status: "error" };
        const start = cursor || 0;
        const data = items.slice(start, start + 24);
        return { json: { data, counts, cursor: { next: start + 24 < items.length ? start + 24 : null } } };
    }

    function total(counts) {
        return kinds.reduce((n, kind) => n + (counts[kind] || 0), 0);
    }

    const env = {
        state, Server, I18n, changed, reset, page, total, kinds,
        Dialog: ctx.GetService("Dialog"),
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
            reset();
            Layout.OpenPanel("main", { sessionId: session.id });
        },
    });

    ctx.AddDialog({
        id: "image",
        title: I18n.T("preview"),
        size: "fullscreen",
        render: (view, props) => require("./panel").preview(env, props.data),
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
            state.cursors = [];
            state.turn = null;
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
        run: (props) => Layout.TogglePanel("main", { sessionId: props.sessionId }),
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
