// The built-in /btw command normally generates one reply without adding to the conversation.
// With side_questions enabled, new questions use independent sessions. Existing one-shot
// tabs keep their original retry and close behavior when the setting changes.

const plugin = require("@opencode/plugin");
const machine = require("./machine");

let _panel = null;
function getPanel() {
    return _panel || (_panel = require("./panel"));
}

const INSTRUCTIONS =
    "The user is asking a quick side question about the conversation so far. Answer directly and concisely in markdown from what you already know. Do not call any tools and do not take any actions.";

module.exports = plugin.defineWindow((ctx) => {
    const I18n = ctx.GetService("I18n");
    const Sessions = ctx.GetService("Sessions");
    const Server = ctx.GetService("Server");
    const Layout = ctx.GetService("Layout");
    const System = ctx.GetService("System");
    const Toast = ctx.GetService("Toast");
    const Store = ctx.GetService("Store");
    const chats = Store.SessionValue("chats", { chats: [] });
    const state = machine.new();
    // Window-half redraw signal: bumps only this plugin half's epoch without invalidating unrelated plugins.
    const changed = ctx.CreateSignal();
    function refresh() {
        changed.Fire();
    }
    // Ids handed out by this window, so two asks in one millisecond differ.
    let counter = 0;

    function saved(session) {
        const v = chats.Get(session);
        return v && typeof v === "object" && Array.isArray(v.chats) ? v.chats : [];
    }

    function update(session, f) {
        const list = [...saved(session)];
        f(list);
        chats.Set(session, { chats: list });
    }

    // Tabs whose answer or failure arrived while they were open but not shown (`model.ts`'s
    // `unread`), by `${session}\n${tab id}`.
    const unread = {};

    // A request's answer or failure. A closed tab or a superseded retry no longer runs
    // this attempt, so only a current attempt marks its tab.
    function settle(session, id, attempt, event) {
        const chat = state.sessions[session] && state.sessions[session][id];
        const current = chat != null && chat.status.kind === "running" && chat.status.attempt === attempt;
        dispatch(session, event);
        if (current && Layout.PanelState(id, session) !== "visible") {
            unread[`${session}\n${id}`] = true;
            refresh();
        }
    }

    function generate(session, id, attempt, question) {
        // No client deadline: the server ends a stalled request with the provider's timeouts and
        // answers it as a failure (`packages/gui-plugins/src/btw/model.ts`, `opencode#67674`).
        task.spawn(async () => {
            const res = await Server.RequestAsync("POST", `/api/session/${session}/generate`, {
                prompt: `${INSTRUCTIONS}\n\n${question}`,
            });
            if (!res.ok) {
                const message = res.error ? res.error.trim() : null;
                settle(session, id, attempt, {
                    type: "failed",
                    session,
                    id,
                    attempt,
                    failure: { reason: "error", message: message === "" ? null : message },
                });
                return;
            }
            const json = res.json || {};
            const text =
                json.data && typeof json.data === "object" && typeof json.data.text === "string"
                    ? json.data.text
                    : json.text;
            settle(session, id, attempt, {
                type: "succeeded",
                session,
                id,
                attempt,
                text: typeof text === "string" ? text : "",
                now: System.Now(),
            });
        });
    }

    function dispatch(session, event) {
        const before = state.sessions[session] && state.sessions[session][event.id];
        const effects = machine.step(state, event);
        if (before !== (state.sessions[session] && state.sessions[session][event.id])) {
            refresh();
        }
        for (const effect of effects) {
            if (effect.type === "persist-question") {
                const info = effect.info;
                update(session, (list) => {
                    list.push({
                        id: effect.id,
                        question: info.question,
                        agent: info.agent,
                        model: info.model,
                        created: info.created,
                    });
                });
            } else if (effect.type === "open-tab") {
                Layout.OpenPanel("main", { instance: effect.id });
            } else if (effect.type === "persist-answer") {
                update(session, (list) => {
                    for (const c of list) {
                        if (c.id === effect.id) {
                            c.answer = effect.answer;
                            c.duration = effect.duration;
                            if (effect.agent && effect.agent !== "") {
                                c.agent = effect.agent;
                            }
                            if (effect.model) {
                                c.model = effect.model;
                            }
                        }
                    }
                });
            } else if (effect.type === "delete-chat") {
                update(session, (list) => {
                    for (let i = list.length - 1; i >= 0; i--) {
                        if (list[i].id === effect.id) {
                            list.splice(i, 1);
                        }
                    }
                });
            } else if (effect.type === "generate") {
                generate(session, effect.id, effect.attempt, effect.question);
            }
        }
    }

    // The routed session's agent and model, as the app has them.
    function routed() {
        const s = Sessions.Routed();
        if (s == null || s.id === "") {
            return [null, null, null];
        }
        const model =
            s.modelId && s.modelId !== ""
                ? { providerID: s.providerId || "", id: s.modelId, variant: s.variant }
                : null;
        return [s, s.agent, model];
    }

    const env = {
        I18n,
        Models: ctx.GetService("Models"),
        Theme: ctx.GetService("Theme"),
        System,
        state,
        saved,
        copied: {},
        refresh,
        unread: (session, id) => unread[`${session}\n${id}`] === true,
        retry: (session, id) => {
            const [, agent, model] = routed();
            dispatch(session, {
                type: "retried",
                session,
                id,
                now: System.Now(),
                saved: machine.find(saved(session), id),
                agent,
                model,
            });
        },
    };

    // Original tabs use hexadecimal keys. A saved tab keeps its identity across
    // restarts and can be restored before the server sends the directory flags.
    const persistent = (id) => id?.startsWith("sq-");
    const enabled = (id) => !!id && Sessions.SideQuestionsEnabled(id);
    const threads = require("./threads")(ctx);
    ctx.AddMenuItem({
        menu: "session.panel",
        id: "new",
        title: I18n.T("sideQuestion"),
        icon: "comment",
        order: 40,
        when: (session) => enabled(session) && Sessions.Get(session) != null && Server.CanWrite(),
        run: (session) => threads.ask(session),
    });
    ctx.AddMenuItem({
        menu: "session.panel",
        id: "history",
        title: I18n.T("sideQuestions"),
        icon: "clock",
        order: 41,
        when: (session) => enabled(session) && Sessions.Get(session) != null,
        run: (session) => threads.history(session),
    });

    ctx.AddCommand({
        id: "ask",
        title: I18n.T("command.title"),
        description: I18n.T("command.description"),
        group: I18n.T("category.session"),
        section: "session",
        slash: { name: "btw", arguments: true },
        hidden: true,
        requiresSession: true,
        enabled: () => enabled(Sessions.Routed()?.id) ? Server.CanWrite() : !Layout.Narrow(),
        run: (input) => {
            const question = (input || "").trim();
            const origin = Sessions.Routed()?.id;
            if (enabled(origin)) return threads.ask(origin, question);
            if (question === "") {
                Toast.Info(I18n.T("question.required"));
                return null;
            }
            const [session, agent, model] = routed();
            if (session == null) {
                return null;
            }
            const now = System.Now();
            counter += 1;
            const id = `${now.toString(16)}${counter.toString(16).padStart(4, "0")}`;
            dispatch(session.id, {
                type: "asked",
                session: session.id,
                id,
                info: { question, created: now, agent, model },
            });
            return null;
        },
    });

    // One tab per question, titled by it.
    ctx.AddPanel({
        id: "main",
        title: I18n.T("tab.title"),
        icon: "comment",
        transient: true,
        list: (session, open) => {
            const stored = saved(session);
            const tabs = [];
            for (const id of open) {
                const question = machine.tab(state, stored, session, id);
                if (question) {
                    tabs.push({ instance: id, title: question });
                }
            }
            const savedTabs = open.filter(persistent);
            return savedTabs.length ? tabs.concat(threads.list(session, savedTabs)) : tabs;
        },
        render: (view, props) => {
            if (persistent(props.instance)) return threads.render(view, props);
            // Shown on screen, the tab's answer is read (`renderer.tsx`: `btw.seen` while the panel
            // is visible).
            const id = props.instance ?? "";
            const key = `${props.sessionId}\n${id}`;
            if (unread[key] && Layout.PanelState(id, props.sessionId) === "visible") {
                delete unread[key];
                task.defer(refresh);
            }
            return getPanel().render(env, view, props);
        },
        label: (view, props) => persistent(props.instance)
            ? threads.label(view, props) : getPanel().label(env, view, props),
        onFocus: (props) => {
            if (persistent(props.instance)) threads.onFocus(props);
        },
        onClose: (props) => {
            if (persistent(props.instance)) return threads.onClose(props);
            if (props.instance) {
                delete env.copied[props.instance];
                delete unread[`${props.sessionId}\n${props.instance}`];
                dispatch(props.sessionId, {
                    type: "removed",
                    session: props.sessionId,
                    id: props.instance,
                });
            }
        },
    });
});
