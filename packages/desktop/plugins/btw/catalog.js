// Reconcile server-owned conversation identities with window-local drafts.
// The window retains a listing only for the displayed conversation.

const conversation = require("./conversation");
const titles = require("./titles");

/** Build a per-window catalog using the host services in env and the scoped local store. */
module.exports = function catalog(env, store) {
    let current = null;
    // The sidebar may not render at all on the next tab, so its last render cannot
    // tell us whether the user is still in the conversation that opened a dialog.
    let dialog = null;

    /** Check owner against the actual routed conversation and its server before acting. */
    function active(owner) {
        const session = env.Sessions.Routed();
        return owner === current && session?.id === owner.session && session.serverId === owner.server;
    }

    /** Run show for the visible owner only. Discard a choice made after navigation. */
    async function prompt(owner, show) {
        if (dialog || !active(owner)) return null;
        dialog = owner;
        try {
            const choice = await show();
            return active(owner) ? choice : null;
        } finally {
            dialog = null;
        }
    }

    /** Read owner's rows from the same server and folder even after navigation. */
    function saved(owner) {
        return store.Get(owner.session, owner.scope)?.chats || [];
    }

    /** Save one local record, or drop it when explicitly forgotten by its owner. */
    function write(owner, record, forget) {
        const rest = saved(owner).filter((row) => row.id !== record.id);
        // A restored tab or a server rename can still carry the old display
        // label. Only normalize the title, never the original question or draft.
        if (!forget) rest.push(record.title ? { ...record, title: titles.topic(record.title) } : record);
        store.Set(owner.session, { chats: rest }, owner.scope);
    }

    /** Bind a displayed session to its server, releasing the previous tab transcripts. */
    function select(session) {
        const server = env.Servers.Current() || "local";
        const scope = store.Scope(session);
        if (current?.scope === scope) return current;
        if (!current) listen();
        current = {
            session, server, scope, api: conversation(env.Server, env.I18n, env.Sessions, server, session),
            index: { kind: "unloaded", rows: [] }, tabs: new Map(),
            access: { kind: "available", excluded: new Set() },
        };
        return current;
    }

    /** Filter every surface for owner, including restored tab labels, by the
     * last access decision for id. A transport failure cannot undo a refusal. */
    function permitted(owner, id) {
        return owner.access.kind === "available" && !owner.access.excluded.has(id);
    }

    /** Withdraw owner's unreadable exchange id without deleting local work. */
    function exclude(owner, id) {
        owner.access.excluded.add(id);
        owner.tabs.delete(id);
        env.unread.delete(id);
        env.refresh();
    }

    /** A project list can still include a chat that refused a direct read.
     * Recheck only those previously excluded rows for owner. An interruption
     * also keeps the row hidden until a later refresh can confirm access. */
    async function recheck(owner, pending, rows) {
        for (const row of rows) {
            if (!owner.access.excluded.has(row.id)) continue;
            if (owner !== current || owner.index !== pending) return;
            try {
                await owner.api.read(row);
                if (owner !== current || owner.index !== pending) return;
                owner.access.excluded.delete(row.id);
            } catch (error) {
                if (!error.denied) pending.partial = true;
            }
        }
    }

    /** Resolve copied panel keys for owner after a complete server listing.
     * A new browser window inherits the layout, but only sent exchanges have
     * an identity outside the original window. Never copy another editor. */
    function restorePanels(owner) {
        if (!active(owner) || !env.Sessions.Routed()?.directory || store.Scope(owner.session) !== owner.scope) return;
        const local = new Set(saved(owner).map((row) => row.id));
        for (const key of env.Layout.StoredPanels(owner.session)) {
            if (!key.startsWith("btw:sq-")) continue;
            const instance = key.slice(4);
            if (local.has(instance) || owner.tabs.has(instance) || !permitted(owner, instance)) continue;
            const row = owner.index.rows.find((entry) => entry.id === instance);
            if (row) write(owner, { ...row, version: 1 });
            else env.Layout.ClosePanel("main", { instance, sessionId: owner.session });
        }
    }

    /** Refresh owner's listing without clearing usable rows while the request is in flight. */
    async function refresh(owner) {
        // A chat created during this read cannot be judged by the older snapshot.
        const known = saved(owner).concat(owner.index.rows).filter((row) => row.sessionID && !row.setup);
        const pending = { kind: "loading", rows: owner.index.rows };
        owner.index = pending;
        try {
            const rows = await owner.api.list();
            if (owner.index !== pending || owner !== current) return;
            if (owner.access.excluded.size) await recheck(owner, pending, rows);
            if (owner.index !== pending || owner !== current) return;
            const ids = new Set(rows.map((row) => row.sessionID));
            const excluded = new Set(known.filter((row) => !ids.has(row.sessionID)).map((row) => row.id));
            for (const row of rows) {
                if (owner.access.excluded.has(row.id)) excluded.add(row.id);
            }
            owner.access = { kind: "available", excluded };
            for (const id of excluded) owner.tabs.delete(id);
            owner.index = { kind: "ready", rows, partial: pending.partial };
            if (!pending.partial) restorePanels(owner);
        } catch (error) {
            if (owner.index !== pending || owner !== current) return;
            if (error.denied) {
                owner.access = { kind: "denied", excluded: owner.access.excluded };
                owner.tabs.clear();
                owner.index = { kind: "denied", rows: [] };
                env.refresh();
                return;
            }
            // Keep cached chats usable. Reopening history retries discovery, and reconnecting
            // refreshes the list without requiring a permanent error row.
            owner.index = { kind: "failed", rows: pending.rows };
            if (active(owner)) env.Toast.Info(env.I18n.T("loadFailed"));
        }
        env.refresh();
    }

    /** Merge live titles with locally retained drafts for the selected owner, newest first. */
    function entries(owner) {
        if (owner.access.kind === "denied") return [];
        if (owner.index.kind === "unloaded") task.defer(() => refresh(owner));
        const all = new Map();
        for (const row of saved(owner)) {
            all.set(row.id, row);
        }
        // Local settings and edits survive a refresh, but a successful listing
        // is authoritative about which server conversations are still readable.
        for (const row of owner.index.rows) {
            all.set(row.id, { ...all.get(row.id), ...row, version: 1 });
        }
        const time = (row) => Math.max(row.edited || 0, row.updated || row.created || 0);
        return Array.from(all.values())
            .filter((row) => permitted(owner, row.id))
            .sort((a, b) => time(b) - time(a));
    }

    /** Restore a tab by its instance key without waiting for the server list to load. */
    function lookup(owner, id) {
        if (!permitted(owner, id)) return null;
        const row = owner.tabs.get(id)?.record || saved(owner).find((entry) => entry.id === id) ||
            owner.index.rows.find((entry) => entry.id === id);
        // The host evicts older session stores. Their restored tabs still have a server identity.
        if (!row && owner.index.kind === "unloaded") task.defer(() => refresh(owner));
        return row;
    }

    /** Open record for its owner, or create a draft if record is absent.
     * A slash command can supply a question to send. The originating pane
     * determines where a new tab opens; an existing tab keeps its position. */
    function open(owner, record, question, pane) {
        if (record && !permitted(owner, record.id)) return;
        const row = record || {
            // A /btw argument is already a submission. The new field belongs
            // to the next question, including on the first render of the tab.
            id: `sq-${env.System.RandomId()}`, version: 1, created: env.System.Now(), draft: "",
            choice: env.Sessions.SideSelection(),
        };
        if (!record || !saved(owner).some((entry) => entry.id === row.id)) write(owner, row);
        env.Layout.OpenPanel("main", { instance: row.id, sessionId: owner.session, pane });
        if (question) env.submit(owner, env.attach(owner, row), question);
    }

    /** Shorten the display name of row without changing its original question or draft. */
    function topic(row) {
        return titles.topic(row?.title || row?.question || row?.draft?.trim() || "");
    }

    /** Use the same short name for row when measuring and drawing its tab. */
    function tabTitle(row) {
        return topic(row) || env.I18n.T("sideQuestion");
    }

    /** Add context to row in headers, links and dialogs that stand on their own. */
    function title(row) {
        const name = topic(row);
        return name ? env.I18n.T("sideTitle", { title: name }) : env.I18n.T("sideQuestion");
    }

    /** Invalidate a visible listing or tab in response to a change on its server. */
    function update(event) {
        const owner = current;
        if (!owner || event.serverId !== owner.server || !active(owner)) return;
        if (event.type === "server.connected") {
            // A browser can reopen the stream without a change in Server.Connected.
            // Recheck access after missed archive events and refresh open exchanges.
            if (owner.access.excluded.size || owner.index.kind === "failed") refresh(owner);
            for (const chat of owner.tabs.values()) env.dispatch(owner, chat, { type: "read" });
            return;
        }
        const id = event.data.sessionID;
        if (event.type === "session.archived") {
            // Opening history discovers new questions. Only a previously withdrawn
            // tab needs to be checked again when its session returns to the archive.
            if (owner.access.excluded.size && saved(owner).some((row) =>
                row.sessionID === id && owner.access.excluded.has(row.id))) refresh(owner);
            return;
        }
        const found = owner.index.rows.find((row) => row.sessionID === id);
        if (event.type === "session.unarchived") {
            // A session restored to the main list no longer belongs to the side
            // editor. Keep the local draft in case its owner archives it again.
            const record = found || saved(owner).find((row) => row.sessionID === id);
            if (record) exclude(owner, record.id);
            return;
        }
        if (event.type === "session.renamed") {
            // A title can arrive while the next question is being edited or sent.
            // Updating the label must not interrupt either operation.
            if (found) found.title = event.data.title;
            for (const chat of owner.tabs.values()) {
                if (chat.record.sessionID === id) env.dispatch(owner, chat, { type: "named", title: event.data.title });
            }
            if (found) env.refresh();
            return;
        }
        for (const chat of owner.tabs.values()) {
            if (chat.record.sessionID !== id) continue;
            if (event.type === "session.deleted") {
                env.forget(owner, chat);
                continue;
            }
            env.dispatch(owner, chat, { type: "read" });
        }
    }

    /** Subscribe on first use. The host records startup subscriptions and buffers
     * their events even while the plugin sleeps. Restored tabs read fresh history. */
    function listen() {
        env.Sessions.RoutedChanged.Connect(() => {
            if (dialog && !active(dialog)) env.Sessions.DismissSideDialogs();
        });
        for (const prefix of [
            "server.connected", "session.archived", "session.unarchived", "session.renamed", "session.deleted",
            "session.execution.", "session.inbox.", "permission.",
        ]) env.Server.OnEvent(prefix).Connect(update);
    }

    return { select, refresh, entries, lookup, write, open, prompt, topic, title, tabTitle, active, permitted, exclude, current: () => current };
};
