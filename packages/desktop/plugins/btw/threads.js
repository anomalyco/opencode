// The server owns the conversations. Closing a tab drops only its editor and tab title.
const HISTORY = "threads";
const path = (parent) => `/api/experimental/session/${parent}/side`;
const isThread = (id) => id && id.startsWith("ses_");

function step(tab, event) {
    switch (event.type) {
        case "submit":
            if (tab.phase !== "ready") return [];
            tab.phase = "sending";
            return [event];
        case "settled":
            tab.phase = "ready";
            tab.version++;
            return event.result.ok ? (event.sent ? [{ type: "clear" }] : []) : [{ type: "error", result: event.result }];
        case "changed":
            tab.version++;
            return [];
        case "older":
            tab.pages++;
            return [];
    }
    return [];
}

module.exports.create = function (ctx, env, unread) {
    const { Server, Layout, Store, Toast } = ctx.services;
    const titles = Store.SessionValue("titles", {});
    const tip = Store.Value("handoffTip", true);
    const tabs = new Map();
    // Rune keeps editor slots for the life of the plugin. Reuse them across closed tabs.
    const editors = [];
    const t = (key) => env.I18n.T(key);

    function title(parent, id) {
        if (id === HISTORY) return t("thread.history");
        if (isThread(id)) return titles.Get(parent)[id] || t("thread.label");
    }

    function open(parent, thread) {
        if (thread) titles.Set(parent, { ...titles.Get(parent), [thread.id]: thread.title });
        Layout.OpenPanel("main", { sessionId: parent, instance: thread ? thread.id : HISTORY });
    }

    function failed(result) {
        Toast.Error(t("requestFailed"), result.json?.message || result.error);
    }

    async function ask(session, question) {
        if (!question) {
            const history = tabs.get(session.id);
            if (history) dispatch(history, { type: "changed" });
            return open(session.id);
        }
        const result = await Server.RequestAsync("POST", path(session.id), { question }, { server: session.serverId });
        if (!result.ok) return failed(result);
        const history = tabs.get(session.id);
        if (history) dispatch(history, { type: "changed" });
        open(session.id, result.json.data);
    }

    function dispatch(tab, event) {
        for (const effect of step(tab, event)) {
            if (effect.type === "submit") {
                task.spawn(async () => {
                    const result = await Server.RequestAsync("POST", `/api/session/${tab.id}/${effect.route}`,
                        effect.body, { server: tab.server });
                    dispatch(tab, { type: "settled", result, sent: effect.route === "prompt" });
                });
            } else if (effect.type === "clear") {
                if (tabs.get(tab.id) === tab) tab.editor.SetText("");
            } else if (effect.type === "error") {
                failed(effect.result);
            }
        }
        env.refresh();
    }

    // Subscribe lazily and only to step boundaries, not the token stream. A refocus also
    // re-reads the thread, including changes made while the window was asleep.
    function changed(event) {
        const data = event.data?.data ?? event.data;
        const tab = tabs.get(data?.sessionID);
        if (!tab || tab.server !== event.serverId) return;
        if (event.type === "session.deleted") {
            Layout.ClosePanel("main", { sessionId: tab.parent, instance: tab.id });
            return;
        }
        if (event.type === "permission.asked" || event.type === "session.execution.succeeded" ||
            event.type === "session.execution.failed") {
            if (Layout.PanelState(tab.id, tab.parent) !== "visible") unread[`${tab.parent}\n${tab.id}`] = true;
        }
        dispatch(tab, { type: "changed" });
    }

    function subscribe() {
        return ["session.execution.", "session.step.ended", "session.inbox.delivered",
            "session.tool.called", "session.model.selected", "session.deleted", "permission."].map((prefix) =>
            Server.OnEvent(prefix, { server: "*" }).Connect(changed)
        );
    }

    let events;
    function get(props) {
        const id = props.instance;
        const key = id === HISTORY ? props.sessionId : id;
        if (!tabs.has(key)) {
            const server = ctx.services.Sessions.Get(props.sessionId)?.serverId;
            const tab = { id, parent: props.sessionId, server, phase: "ready", version: env.System.Now(), pages: 1 };
            if (id !== HISTORY) {
                events ??= subscribe();
                tab.editor = editors.pop() || ctx.CreateEditor();
                tab.editor.SetText("");
            }
            tabs.set(key, tab);
        }
        return tabs.get(key);
    }

    function focus(props) {
        if (title(props.sessionId, props.instance)) dispatch(get(props), { type: "changed" });
    }

    function close(props) {
        const id = props.instance;
        if (!title(props.sessionId, id)) return false;
        const key = id === HISTORY ? props.sessionId : id;
        const tab = tabs.get(key);
        if (tab?.editor) {
            tab.editor.Blur();
            tab.editor.SetText("");
            editors.push(tab.editor);
        }
        tabs.delete(key);
        if (id !== HISTORY) {
            const next = { ...titles.Get(props.sessionId) };
            delete next[id];
            titles.Set(props.sessionId, next);
        }
        return true;
    }

    function render(view, props) {
        const panel = require("./thread-panel");
        const tab = get(props);
        const read = (url) => Server.Resource(url, tab.version, false, { server: tab.server });
        const update = (event) => dispatch(tab, event);
        if (tab.id === HISTORY) {
            return panel.history(env, read(path(tab.parent)), (thread) => open(tab.parent, thread), async (id) => {
                const result = await Server.RequestAsync("DELETE", `/api/session/${id}`, null, { server: tab.server });
                if (!result.ok) return failed(result);
                Layout.ClosePanel("main", { sessionId: tab.parent, instance: id });
                update({ type: "changed" });
            }, update);
        }
        return panel.thread(env, view, tab, tip, read, update, (s) => Server.EncodeUri(s), props.width);
    }

    return { ask, title, focus, close, render };
};