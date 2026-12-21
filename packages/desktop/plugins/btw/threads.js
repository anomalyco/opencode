// The shared web and desktop Side Question controller. Panel instances are window-local;
// closing one discards its rendered copy, never its saved conversation.
const machine = require("./thread-machine");
const titles = require("./titles");

/** Connect persistent tabs to the window context ctx without changing the one-shot store. */
module.exports = function threads(ctx) {
    const I18n = ctx.GetService("I18n");
    const Sessions = ctx.GetService("Sessions");
    const Layout = ctx.GetService("Layout");
    const System = ctx.GetService("System");
    const changed = ctx.CreateSignal();
    const store = ctx.GetService("Store").SessionValue("threads", { chats: [] });
    const env = {
        I18n, Sessions, Layout, System,
        Server: ctx.GetService("Server"), Servers: ctx.GetService("Servers"),
        Dialog: ctx.GetService("Dialog"), Menu: ctx.GetService("Menu"), Toast: ctx.GetService("Toast"),
        // Saved tabs remain readable when the project opts out or its flags are still loading.
        writable: (session) => Sessions.SideQuestionsEnabled(session) && env.Server.CanWrite(),
        unread: new Set(), refresh: () => changed.Fire(),
        dispatch, attach, forget, submit, editor,
    };
    const catalog = require("./catalog")(env, store);
    env.catalog = catalog;
    const fields = new Map();

    // A press may be delivered after the window changed tabs or reversed
    // history. Only the editor that emitted it may consume that press.
    Sessions.SideAction.Connect((event) => {
        if (event.type === "return") {
            // The original conversation may never have been opened on this device.
            // Use the verified server identity, preserving any local edits and settings.
            if (Sessions.Routed()?.id !== event.session) return;
            const target = catalog.select(event.session);
            if (!catalog.active(target)) return;
            const row = event.row;
            const local = catalog.lookup(target, row.id);
            if (!catalog.permitted(target, row.id) || (local && local.sessionID !== row.sessionID)) {
                env.Toast.Info(I18n.T("missing"));
                return;
            }
            catalog.open(target, { ...local, ...row, version: 1 }, null, "side");
            return;
        }
        const owner = catalog.current();
        const chat = owner?.tabs.get(event.instance);
        if (!chat || !catalog.active(owner) || !env.writable(owner.session)) return;
        if ((chat.record.files || chat.record.id) !== event.draft) return;
        if (event.type === "selection") return dispatch(owner, chat, event);
        if (event.type === "restore") return dispatch(owner, chat, event);
        if (event.type === "stop") return dispatch(owner, chat, { type: "respond", action: "stop" });
        if (event.type === "submit") return submit(owner, chat, event.text, event.command, event.pills);
        if (event.type === "command" && machine.editable(chat)) {
            if (event.action === "new") return catalog.open(owner, null, event.words);
            if (event.action === "rename" || event.action === "compact") {
                return dispatch(owner, chat, { type: event.action, words: event.words });
            }
            if (event.action === "revert") {
                return dispatch(owner, chat, { type: "chooseRevert" });
            }
            if (event.action === "redo") return dispatch(owner, chat, { type: "redo" });
            if (event.action === "undo") {
                const prompts = machine.prompts(chat);
                const before = prompts[prompts.length - 1];
                if (before) dispatch(owner, chat, { type: "revert", before, files: System.RandomId() });
            }
            return;
        }
        const before = machine.prompts(chat).find((prompt) => prompt.id === event.id);
        if (!before) return;
        if (event.type === "fork") dispatch(owner, chat, { type: "branch", before });
        if (event.type === "revert") dispatch(owner, chat, { type: "revert", before, files: System.RandomId() });
    });

    /** Bind a reusable field to the chat displayed in a physical pane. */
    function editor(owner, chat, pane) {
        let field = fields.get(pane);
        if (!field) {
            field = { input: ctx.CreateEditor("") };
            fields.set(pane, field);
            field.input.Changed.Connect((text) => {
                if (field.owner !== catalog.current()) return;
                field.pills = Sessions.SidePills(field.input.id);
                dispatch(field.owner, field.chat, { type: "edit", text, pills: field.pills, time: System.Now() });
            });
        }
        if (field.chat !== chat) {
            field.owner = owner;
            field.chat = chat;
            loadDraft(field, chat.record);
        }
        return field.input;
    }

    /** Restore the native reference ranges with the saved words of record in field. */
    function loadDraft(field, record) {
        field.pills = record.pills;
        Sessions.SetSideDraft(field.input.id, { text: record.draft || "", pills: record.pills || [] });
    }

    /** Recover the editable text, references and attachments of prompt into record
     * for owner. Only a reversal, identified by instance, needs an Undo notification. */
    function restorePrompt(owner, record, prompt, instance) {
        const entry = Sessions.RestoreSidePrompt(owner.server, owner.session, record.files || record.id,
            prompt.id, prompt.body ?? prompt.question, instance);
        record.draft = entry.text;
        record.pills = entry.pills;
    }

    /** Persist local changes to one tab and update only its attached fields. */
    function save(owner, chat) {
        catalog.write(owner, chat.record);
        for (const field of fields.values()) {
            if (field.chat === chat && (field.input.Text() !== (chat.record.draft || "") || field.pills !== chat.record.pills)) {
                loadDraft(field, chat.record);
            }
        }
    }

    /** Acquire the current tab from a saved record and restore its exchange once. */
    function attach(owner, record) {
        const existing = owner.tabs.get(record.id);
        if (existing) return existing;
        const chat = machine.create({ ...record });
        owner.tabs.set(record.id, chat);
        if (chat.phase.kind === "unloaded") task.defer(() => dispatch(owner, chat, { type: "read" }));
        return chat;
    }

    /** Remove local state after a confirmed deletion on the owning server. */
    function forget(owner, chat) {
        const id = chat.record.id;
        for (const draft of [chat.record, ...(chat.record.reversals || [])]) {
            Sessions.ClearSideFiles(owner.server, owner.session, draft.files || id);
        }
        owner.tabs.delete(id);
        owner.index.rows = owner.index.rows.filter((row) => row.id !== id);
        catalog.write(owner, chat.record, true);
        env.unread.delete(id);
        if (catalog.active(owner)) {
            if (Layout.PanelState(id, owner.session) !== "closed") {
                Layout.ClosePanel("main", { instance: id, sessionId: owner.session });
            }
            env.refresh();
        }
    }

    /** Admit text and its selected ranges (pills) or a serverCommand to the chat of owner.
     * A retry uses the original request even if the server catalog has changed. */
    function submit(owner, chat, text, serverCommand, pills = chat.record.pills) {
        if (!machine.editable(chat) || !catalog.active(owner) || !env.writable(owner.session)) return;
        const file = Sessions.SideFiles(owner.server, owner.session, chat.record.files || chat.record.id);
        if (file == null) return;
        dispatch(owner, chat, {
            type: "submit", text, file, pills, command: serverCommand, id: `msg_btw_${System.RandomId()}`,
        });
    }

    /** Apply the event to one chat and run each resulting effect against the captured owner. */
    function dispatch(owner, chat, event) {
        const previous = chat.phase;
        const effects = machine.step(chat, event);
        // A lost receipt may be followed by proof of delivery. An edit
        // action for that prompt is then obsolete, even if its tab is hidden.
        if (chat.failure && chat.failure.id !== chat.record.outgoing?.id) {
            chat.failure.toast.Dismiss();
            delete chat.failure;
        }
        if (previous !== chat.phase || effects.length) env.refresh();
        const attempt = chat.phase;
        for (const effect of effects) {
            if (effect.type === "save") save(owner, chat);
            else if (effect.type === "restore") restorePrompt(owner, chat.record, effect.before, chat.record.id);
            else if (effect.type === "clear") Sessions.ClearSideFiles(owner.server, owner.session, effect.files, effect.keep);
            else if (effect.type === "error") report(owner, chat, effect);
            else if (effect.type === "uncertain") {
                if (catalog.active(owner) && owner.tabs.get(chat.record.id) === chat) {
                    env.Toast.Info(catalog.title(chat.record), I18n.T("commandUncertain"));
                }
            } else if (effect.type === "forget") forget(owner, chat);
            else if (effect.type === "empty") env.Toast.Info(I18n.T("fork.empty"));
            else if (effect.type === "refresh") dispatch(owner, chat, { ...effect, type: "read" });
            else if (effect.type === "later") {
                // Events normally settle the request. A visible tab also recovers after a missed event.
                task.delay(2, () => {
                    if (owner === catalog.current() && owner.tabs.get(chat.record.id) === chat) {
                        dispatch(owner, chat, { type: "read", attempt });
                    }
                });
            } else task.spawn(() => run(owner, chat, attempt, effect));
        }
    }

    /** Report a failed effect for owner's chat without inserting a permanent
     * error above the exchange. Editing a saved message never resends it. */
    function report(owner, chat, effect) {
        if (!catalog.active(owner)) return;
        if (effect.operation !== "removing" && owner.tabs.get(chat.record.id) !== chat) return;
        const id = effect.operation === "sending" && chat.record.outgoing?.id;
        const toast = env.Toast.Show({
            variant: "error", title: I18n.T("requestFailed"), description: effect.message,
            actions: id ? [{
                label: I18n.T("editMessage"),
                run: () => {
                    if (catalog.active(owner) && owner.tabs.get(chat.record.id) === chat && env.writable(owner.session)) {
                        dispatch(owner, chat, { type: "recover", id });
                    }
                },
            }] : [],
        });
        if (id) {
            chat.failure?.toast.Dismiss();
            chat.failure = { id, toast };
        }
    }

    /** Resolve one asynchronous effect; the originating phase rejects obsolete completions. */
    async function run(owner, chat, attempt, effect) {
        const record = chat.record;
        const finish = (event) => dispatch(owner, chat, { ...event, attempt });
        try {
            switch (effect.type) {
                case "read": {
                    const result = await owner.api.read(record);
                    if (catalog.active(owner) && !result.active && result.rows.some((row) => row.type === "assistant") &&
                        Layout.PanelState(record.id, owner.session) === "listed") {
                        env.unread.add(record.id);
                    }
                    finish({ type: "loaded", result, revision: System.RandomId() });
                    return;
                }
                case "send": {
                    const admitted = await owner.api.send(record, effect.outgoing, (patch) => {
                        Object.assign(record, patch);
                        save(owner, chat);
                    });
                    if (owner === catalog.current()) catalog.refresh(owner);
                    finish({ type: admitted === "uncertain" ? "uncertain" : admitted ? "sent" : "settled" });
                    return;
                }
                case "rename":
                    await owner.api.rename(record, effect.words);
                    finish({ type: "settled" });
                    return;
                case "compact":
                    await owner.api.compact(record, `msg_btw_${System.RandomId()}`);
                    finish({ type: "settled" });
                    return;
                case "chooseRevert": {
                    const id = await catalog.prompt(owner, () => env.Dialog.SelectAsync({
                        title: I18n.T("revert.title"), placeholder: I18n.T("search"),
                        options: effect.options.reverse().map((p) => ({
                            value: p.id, label: p.question || p.filename || I18n.T("attachment"),
                            description: I18n.Date(p.created, "time"),
                        })),
                    }));
                    const before = effect.options.find((p) => p.id === id);
                    finish({ type: "revertChosen", before, files: System.RandomId() });
                    return;
                }
                case "branch": {
                    const id = `sq-${System.RandomId()}`;
                    const title = catalog.topic(record) || I18n.T("untitled");
                    const branchTitle = effect.submission ? title : titles.branch(title, (base) => I18n.T("forked", { title: base }));
                    const sessionID = await owner.api.branch(record, effect.before, id, branchTitle);
                    if (!sessionID) return finish({ type: "settled" });
                    const branch = {
                        id, sessionID, title: branchTitle, version: 1, created: System.Now(), choice: record.choice,
                        draft: effect.submission ? "" : effect.before.question,
                        files: effect.submission ? record.files : id, source: record.id,
                    };
                    if (effect.submission) {
                        // The source keeps its full exchange, including the draft
                        // parked before the first reversal. Only the new copy runs.
                        const previous = record.reversals[0];
                        const original = titles.branch(title, (base) => I18n.T("beforeRevert", { title: base }));
                        await owner.api.rename(record, original);
                        for (const saved of record.reversals.slice(1)) {
                            Sessions.ClearSideFiles(owner.server, owner.session, saved.files);
                        }
                        Object.assign(record, {
                            title: original, draft: previous.draft, files: previous.files, pills: previous.pills,
                            choice: previous.choice, outgoing: previous.outgoing,
                        });
                        delete record.reversals;
                        save(owner, chat);
                    } else {
                        restorePrompt(owner, branch, effect.before);
                    }
                    catalog.write(owner, branch);
                    finish({ type: "settled" });
                    if (effect.submission) {
                        const next = machine.create(branch);
                        next.phase = { kind: "ready" };
                        owner.tabs.set(id, next);
                        dispatch(owner, next, effect.submission);
                    }
                    if (catalog.active(owner)) {
                        catalog.refresh(owner);
                        catalog.open(owner, branch);
                        if (effect.submission) Layout.ClosePanel("main", { instance: record.id, sessionId: owner.session });
                    }
                    return;
                }
                case "fork": {
                    const copy = await owner.api.fork(record, effect.destination);
                    if (copy && !await Sessions.OpenForkAsync(owner.server, owner.session, copy)) {
                        throw new Error(I18n.T("openFailed", { title: copy.title }));
                    }
                    finish({ type: "settled" });
                    return;
                }
                case "remove": {
                    const confirmed = await catalog.prompt(owner, () => env.Dialog.ConfirmAsync({
                        title: I18n.T("delete.title"), body: catalog.title(record),
                        confirmLabel: I18n.T("delete"), destructive: true,
                    }));
                    const removed = confirmed && env.writable(owner.session) && catalog.permitted(owner, record.id) &&
                        (!record.sessionID || await owner.api.remove(record));
                    finish({ type: "removed", confirmed: removed });
                    return;
                }
                case "cancel":
                    await owner.api.cancel(record, effect.id);
                    finish({ type: "settled" });
                    return;
                case "respond":
                    await owner.api.respond(record, effect.action, effect.permission);
                    finish({ type: "settled" });
                    return;
            }
        } catch (error) {
            if (effect.type === "read" && error.denied && owner.tabs.get(record.id) === chat) {
                catalog.exclude(owner, record.id);
                return;
            }
            finish({ type: "failed", message: error.message || String(error) });
        }
    }

    /** Open the history of session only if the same conversation is still displayed. */
    async function history(session) {
        if (!Sessions.SideQuestionsEnabled(session)) return;
        const owner = catalog.select(session);
        await catalog.refresh(owner);
        if (!catalog.active(owner)) return;
        const rows = catalog.entries(owner);
        if (!rows.length) {
            if (owner.index.kind === "ready") env.Toast.Info(I18n.T("emptyHistory"));
            else if (owner.index.kind === "denied") env.Toast.Info(I18n.T("missing"));
            return;
        }
        const id = await catalog.prompt(owner, () => env.Dialog.SelectAsync({
            title: I18n.T("sideQuestions"), placeholder: I18n.T("search"),
            options: rows.map((row) => ({
                value: row.id, label: catalog.tabTitle(row),
                description: row.sessionID ? I18n.Date(row.updated || row.created, "monthDay") : I18n.T("draft"),
            })),
        }));
        if (!id || !catalog.active(owner)) return;
        const row = catalog.entries(owner).find((entry) => entry.id === id);
        if (row) catalog.open(owner, row, null, "side");
    }

    return {
        history,
        /** Open a draft in session, submitting question only for an explicit slash command. */
        ask(session, question) {
            if (env.writable(session)) {
                catalog.open(catalog.select(session), null, question, "side");
            }
        },
        list(session, open) {
            const scope = store.Scope(session);
            const rows = store.Get(session, scope).chats;
            const owner = catalog.current();
            return open.map((instance) => ({
                instance,
                title: owner?.scope === scope && !catalog.permitted(owner, instance)
                    ? I18n.T("sideQuestion") : catalog.tabTitle(rows.find((row) => row.id === instance)),
            }));
        },
        render(view, props) {
            const owner = catalog.select(props.sessionId);
            const record = catalog.lookup(owner, props.instance);
            if (env.unread.delete(props.instance)) task.defer(env.refresh);
            return require("./thread-panel").render(env, view, props, owner, record ? attach(owner, record) : null);
        },
        label: (view, props) => require("./thread-panel").label(env, view, props),
        onFocus(props) {
            const owner = catalog.select(props.sessionId);
            const chat = owner.tabs.get(props.instance);
            if (chat) dispatch(owner, chat, { type: "read" });
        },
        onClose(props) {
            const owner = catalog.current();
            if (!owner || owner.scope !== store.Scope(props.sessionId)) return;
            const record = catalog.lookup(owner, props.instance);
            if (record?.version && !record.sessionID && !record.draft && !record.outgoing &&
                Sessions.SideFiles(owner.server, owner.session, record.files || record.id) === "") {
                catalog.write(owner, record, true);
            }
            owner.tabs.delete(props.instance);
            env.unread.delete(props.instance);
            env.refresh();
        },
    };
};
