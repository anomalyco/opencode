// Lazily loaded controller for the built-in BTW plugin: session/strip owner tracking,
// `/btw` ask and retry dispatch, generation lifecycle, and panel callbacks. Keeping these
// cold handlers (and `./machine`) out of `init.js` avoids loading them until `/btw` runs
// or a window has an open `/btw` tab.

const machine = require("./machine");

let _panel = null;
function getPanel() {
    return _panel || (_panel = require("./panel"));
}

const INSTRUCTIONS =
    "The user is asking a quick side question about the conversation so far. Answer directly and concisely in markdown from what you already know. Do not call any tools and do not take any actions.";

function create(deps) {
    const I18n = deps.I18n;
    const Sessions = deps.Sessions;
    const Servers = deps.Servers;
    const Tabs = deps.Tabs;
    const Server = deps.Server;
    const Layout = deps.Layout;
    const System = deps.System;
    // The host retains editors for the window's lifetime, so reuse closed drafts' editors.
    const editors = [];
    const Models = deps.Models;
    const Theme = deps.Theme;
    const chats = deps.chats;
    const changed = deps.changed;
    const state = machine.new();
    let refreshQueued = false;
    function refresh() {
        changed.Fire();
    }
    function scheduleRefresh() {
        if (refreshQueued) {
            return;
        }
        refreshQueued = true;
        task.defer(() => {
            refreshQueued = false;
            refresh();
        });
    }
    // Ids handed out by this window, so two asks in one millisecond differ.
    let counter = 0;
    const hasOwn = Object.prototype.hasOwnProperty;
    const MAX_OWNERS = 256;
    const MAX_PARENT_HOPS = 32;
    const owners = Object.create(null);
    const ownerOrder = [];
    let prewarmOwners = true;

    function rememberOwner(id, sid) {
        if (!id || !sid) {
            return;
        }
        if (!hasOwn.call(owners, id)) {
            ownerOrder.push(id);
            if (ownerOrder.length > MAX_OWNERS) {
                delete owners[ownerOrder.shift()];
            }
        }
        owners[id] = sid;
    }

    function touchOwner(id) {
        const last = ownerOrder.length - 1;
        if (last <= 0 || ownerOrder[last] === id) {
            return;
        }
        const idx = ownerOrder.indexOf(id);
        if (idx !== -1) {
            ownerOrder.splice(idx, 1);
            ownerOrder.push(id);
        }
    }

    function forgetOwner(id) {
        if (!id || !hasOwn.call(owners, id)) {
            return;
        }
        delete owners[id];
        const idx = ownerOrder.indexOf(id);
        if (idx !== -1) {
            ownerOrder.splice(idx, 1);
        }
    }

    function saved(session) {
        const v = chats.Get(session);
        const list = v && typeof v === "object" && Array.isArray(v.chats) ? v.chats : [];
        if (session && prewarmOwners && list.length <= MAX_OWNERS) {
            for (const c of list) {
                if (ownerOrder.length >= MAX_OWNERS) {
                    break;
                }
                if (c && c.id && !hasOwn.call(owners, c.id)) {
                    rememberOwner(c.id, session);
                }
            }
        }
        return list;
    }

    function activeTabServer(tabs) {
        if (Array.isArray(tabs)) {
            for (const t of tabs) {
                if (t && t.active && t.server) {
                    return t.server;
                }
            }
        }
        return "";
    }

    function resolveServer(sid, initial) {
        let serverId = initial || "";
        let tabs = null;
        if (!serverId) {
            const current = Sessions.Routed();
            if (current && current.id === sid && current.serverId) {
                serverId = current.serverId;
            } else {
                tabs = Tabs.List();
                serverId = activeTabServer(tabs);
            }
        }
        if (!serverId) {
            serverId = Servers.Current() || "";
        }
        return [serverId, tabs];
    }

    // Anchors a side question to the open tab's root session when asked inside a subagent so the
    // shared side strip keeps listing it across parent/subagent navigation. Falls back to
    // `Tabs.List()` when an open root tab or intermediate ancestor is not yet loaded in `Sessions`.
    function stripSession(sid, serverId) {
        if (!sid) {
            return sid;
        }
        let [resolvedServer, tabs] = resolveServer(sid, serverId);
        if (!resolvedServer) {
            return sid;
        }
        const open = Object.create(null);
        const list = Sessions.Open();
        if (Array.isArray(list)) {
            for (const s of list) {
                if (s && s.id && s.serverId === resolvedServer) {
                    open[s.id] = true;
                }
            }
        }
        if (hasOwn.call(open, sid)) {
            return sid;
        }
        const visited = Object.create(null);
        let cur = sid;
        for (let i = 0; i < MAX_PARENT_HOPS && cur && !hasOwn.call(visited, cur); i++) {
            visited[cur] = true;
            const info = Sessions.Get(cur);
            const parent = info && info.parentId ? info.parentId : "";
            if (!parent) {
                break;
            }
            cur = parent;
        }
        if (hasOwn.call(open, cur)) {
            return cur;
        }
        if (tabs === null) {
            tabs = Tabs.List();
        }
        if (Array.isArray(tabs)) {
            let activeSid = "";
            let matchedCur = "";
            for (const t of tabs) {
                const tabSid = t && t.sessionId ? t.sessionId : "";
                if (!tabSid || t.server !== resolvedServer) {
                    continue;
                }
                if (tabSid === sid) {
                    return sid;
                }
                if (tabSid === cur && !matchedCur) {
                    matchedCur = tabSid;
                }
                if (t.active && !activeSid) {
                    activeSid = tabSid;
                }
            }
            if (matchedCur) {
                return matchedCur;
            }
            if (activeSid) {
                return activeSid;
            }
        }
        return sid;
    }

    function recordColdOwner(id, sid, deferRefresh) {
        rememberOwner(id, sid);
        // The host caches the initial `list` dep set (`Dep::Session*` / `Dep::Tabs`). Schedule one
        // coalesced redraw so `list` re-evaluates from `owners` + `Dep::Store` alone and restores
        // `PANEL_TABS_STAMP` / `PANELS_POLL_CLEAN` fast-key coverage.
        if (deferRefresh) {
            scheduleRefresh();
        }
        return sid;
    }

    // Resolves the session owning chat `id`. Steady-state calls hit `owners` or `saved(session)`
    // (`Dep::Store` only) so the host's `PANEL_TABS_STAMP` / `PANELS_POLL_CLEAN` fast keys stay on.
    function owner(session, id, deferRefresh) {
        if (!session || !id) {
            return session;
        }
        if (hasOwn.call(owners, id)) {
            return owners[id];
        }
        if (machine.tab(state, saved(session), session, id) != null) {
            rememberOwner(id, session);
            return session;
        }
        const checked = Object.create(null);
        checked[session] = true;
        let cur = session;
        let serverId = "";
        for (let i = 0; i < MAX_PARENT_HOPS && cur; i++) {
            const info = Sessions.Get(cur);
            if (!serverId && info && info.serverId) {
                serverId = info.serverId;
            }
            const parent = info && info.parentId ? info.parentId : "";
            if (!parent || hasOwn.call(checked, parent)) {
                break;
            }
            checked[parent] = true;
            cur = parent;
            if (machine.tab(state, saved(cur), cur, id) != null) {
                return recordColdOwner(id, cur, deferRefresh);
            }
        }
        let [resolvedServer, tabs] = resolveServer(session, serverId);
        if (!resolvedServer) {
            return session;
        }
        const open = Sessions.Open();
        if (Array.isArray(open)) {
            for (const s of open) {
                const openId = s && s.id ? s.id : "";
                if (!openId || hasOwn.call(checked, openId) || s.serverId !== resolvedServer) {
                    continue;
                }
                checked[openId] = true;
                if (machine.tab(state, saved(openId), openId, id) != null) {
                    return recordColdOwner(id, openId, deferRefresh);
                }
            }
        }
        if (tabs === null) {
            tabs = Tabs.List();
        }
        if (Array.isArray(tabs)) {
            const rest = [];
            for (const t of tabs) {
                const tabSid = t && t.sessionId ? t.sessionId : "";
                if (!tabSid || hasOwn.call(checked, tabSid) || t.server !== resolvedServer) {
                    continue;
                }
                if (t.active) {
                    checked[tabSid] = true;
                    if (machine.tab(state, saved(tabSid), tabSid, id) != null) {
                        return recordColdOwner(id, tabSid, deferRefresh);
                    }
                } else {
                    rest.push(tabSid);
                }
            }
            for (const tabSid of rest) {
                if (hasOwn.call(checked, tabSid)) {
                    continue;
                }
                checked[tabSid] = true;
                if (machine.tab(state, saved(tabSid), tabSid, id) != null) {
                    return recordColdOwner(id, tabSid, deferRefresh);
                }
            }
        }
        return session;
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

    function generate(session, target, id, attempt, question, model) {
        // No client deadline: the server ends a stalled request with the provider's timeouts and
        // answers it as a failure (`packages/gui-plugins/src/btw/model.ts`, `opencode#67674`).
        task.spawn(async () => {
            const res = await Server.RequestAsync("POST", `/api/session/${target}/generate`, {
                prompt: `${INSTRUCTIONS}\n\n${question}`,
                ...(model ? { experimental: { model } } : {}),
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
        const after = state.sessions[session] && state.sessions[session][event.id];
        if (before !== after) {
            if (before?.status.kind === "draft" && after?.status.kind !== "draft") {
                before.status.editor.Blur();
                before.status.editor.SetText("");
                editors.push(before.status.editor);
            }
            refresh();
        }
        for (const effect of effects) {
            if (effect.type === "persist-question") {
                const info = effect.info;
                const entry = {
                    id: effect.id,
                    question: info.question,
                    agent: info.agent,
                    model: info.model,
                    created: info.created,
                    pinned: info.pinned,
                };
                if (info.target && info.target !== session) {
                    entry.target = info.target;
                }
                update(session, (list) => {
                    list.push(entry);
                });
            } else if (effect.type === "open-tab") {
                Layout.OpenPanel("main", { sessionId: session, instance: effect.id });
                if (effect.editor) {
                    effect.editor.Focus();
                }
            } else if (effect.type === "focus") {
                effect.editor.Focus();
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
                forgetOwner(effect.id);
            } else if (effect.type === "generate") {
                const info = effect.info;
                generate(session, info.target || session, effect.id, effect.attempt, info.question, info.pinned ? info.model : null);
            }
        }
    }

    function sessionMeta(s) {
        if (s == null || s.id === "") {
            return [null, null, null];
        }
        const model =
            s.modelId && s.modelId !== ""
                ? { providerID: s.providerId || "", id: s.modelId, variant: s.variant }
                : null;
        return [s, s.agent, model];
    }

    // The routed session's agent and model, as the app has them.
    function routed() {
        return sessionMeta(Sessions.Routed());
    }

    const search = deps.createEditor();
    const env = {
        Popover: deps.Popover,
        search,
        // The model picker: the draft it is open for, its highlighted row, the levels picked in it
        // by model, and the server catalog's version.
        picking: null,
        highlight: 0,
        efforts: {},
        catalog: 0,
        Sessions,
        Server,
        I18n,
        Models,
        Theme,
        System,
        state,
        saved,
        owner,
        copied: {},
        refresh,
        unread: (session, id) => unread[`${session}\n${id}`] === true,
        choose: (session, id, model) => {
            deps.Popover.Close();
            dispatch(session, { type: "model-selected", session, id, model });
        },
        // Picks a level for `m` in the open picker; the model in use takes it at once.
        tune: (session, id, m, variant, inUse) => {
            env.efforts = { ...env.efforts, [`${m.providerId}/${m.modelId}`]: variant };
            if (inUse) {
                dispatch(session, {
                    type: "model-selected",
                    session,
                    id,
                    model: { providerID: m.providerId, id: m.modelId, variant },
                    tuning: true,
                });
            }
            // The press took the keyboard; Enter and the arrows belong to the search box.
            search.Focus();
            refresh();
        },
        submit: (session, id, question) => {
            dispatch(session, { type: "submitted", session, id, question, now: System.Now() });
        },
        retry: (session, id) => {
            const sid = owner(session, id);
            const current = state.sessions[sid] && state.sessions[sid][id];
            const entry = machine.find(saved(sid), id);
            const target = (current && current.info && current.info.target) || (entry && entry.target) || sid;
            const [cur, routedAgent, routedModel] = routed();
            let agent = routedAgent;
            let model = routedModel;
            if (target && (!cur || cur.id !== target)) {
                const [, targetAgent, targetModel] = sessionMeta(Sessions.Get(target));
                agent =
                    (targetAgent && targetAgent !== "" ? targetAgent : null) ??
                    (current && current.info && current.info.agent) ??
                    (entry && entry.agent) ??
                    routedAgent;
                model =
                    targetModel ??
                    (current && current.info && current.info.model) ??
                    (entry && entry.model) ??
                    routedModel;
            }
            dispatch(sid, {
                type: "retried",
                session: sid,
                id,
                now: System.Now(),
                saved: entry,
                agent,
                model,
            });
        },
    };

    search.Changed.Connect(() => {
        env.highlight = 0;
        refresh();
    });
    search.KeyPressed.Connect((key) => {
        require("./picker").move(env, key === "ArrowDown" ? 1 : -1);
    });
    Models.Changed.Connect(() => {
        env.catalog += 1;
    });

    return {
        run: (input) => {
            const question = (input || "").trim();
            const [session, agent, model] = routed();
            if (session == null) {
                return null;
            }
            const strip = stripSession(session.id, session.serverId || "");
            const now = System.Now();
            counter += 1;
            const id = `${now.toString(16)}${counter.toString(16).padStart(4, "0")}`;
            rememberOwner(id, strip);
            const target = session.id !== strip ? session.id : null;
            if (question === "") {
                const selected = deps.Composer.Model();
                const initial = selected
                    ? { providerID: selected.providerId, id: selected.modelId, variant: selected.variant }
                    : model;
                dispatch(strip, {
                    type: "drafted",
                    session: strip,
                    id,
                    info: { agent, model: initial, target },
                    editor: editors.pop() || deps.createEditor(),
                    title: I18n.T("tab.title"),
                });
                return null;
            }
            dispatch(strip, {
                type: "asked",
                session: strip,
                id,
                info: { question, created: now, agent, model, target },
            });
            return null;
        },
        list: (session, open) => {
            const canDefer = open.length <= MAX_OWNERS;
            const keepWarm = canDefer && ownerOrder.length + open.length >= MAX_OWNERS;
            const prevPrewarm = prewarmOwners;
            prewarmOwners = false;
            const bySession = Object.create(null);
            const tabs = [];
            try {
                if (keepWarm) {
                    for (const id of open) {
                        if (id && hasOwn.call(owners, id)) {
                            touchOwner(id);
                        }
                    }
                }
                for (const id of open) {
                    const sid = owner(session, id, canDefer);
                    if (!sid) {
                        continue;
                    }
                    const stored = hasOwn.call(bySession, sid) ? bySession[sid] : (bySession[sid] = saved(sid));
                    const question = machine.tab(state, stored, sid, id);
                    if (question) {
                        tabs.push({ instance: id, title: question });
                    }
                }
            } finally {
                prewarmOwners = prevPrewarm;
            }
            return tabs;
        },
        models: (view, data) => require("./picker").render(env, view, data),
        render: (view, props) => {
            // Shown on screen, the tab's answer is read (`renderer.tsx`: `btw.seen` while the panel
            // is visible).
            const id = props.instance ?? "";
            const sid = owner(props.sessionId, id);
            const key = `${sid}\n${id}`;
            if (unread[key] && Layout.PanelState(id, sid) === "visible") {
                delete unread[key];
                scheduleRefresh();
            }
            return getPanel().render(env, view, props);
        },
        label: (view, props) => getPanel().label(env, view, props),
        onClose: (props) => {
            if (props.instance) {
                const id = props.instance;
                const sid = owner(props.sessionId, id);
                delete env.copied[id];
                delete unread[`${sid}\n${id}`];
                dispatch(sid, {
                    type: "removed",
                    session: sid,
                    id,
                });
                forgetOwner(id);
            }
        },
    };
}

module.exports = { create };
