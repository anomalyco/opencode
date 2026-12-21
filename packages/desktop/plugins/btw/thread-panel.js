// The plugin supplies tab labels, history, delivery status and permission requests.
// The window renders the messages and draft with the same controls as the main chat.
const ui = require("@opencode/ui");
const machine = require("./thread-machine");
const panel = {};

const LABEL_ICON = Object.freeze({ size: 16, color: "text-muted" });
// Match the strip's TAB_UI metrics so a full-width label fits its measured tab.
const LABEL_TEXT = Object.freeze({
    size: 13, weight: "regular", lineHeight: 16, tracking: -0.04, tabular: true, color: "text-muted",
    truncate: true, shrink: true, minW: 0,
});
const QUESTION = Object.freeze({
    size: 14, weight: "regular", lineHeight: 21, color: "text-chrome", wrap: true,
    selectable: true, dir: "auto",
});

/** Draw the strip label using the window services in env, memoized view and panel props. */
panel.label = function (env, view, props) {
    const id = props.instance ?? "";
    const owner = env.catalog.select(props.sessionId);
    const title = env.catalog.tabTitle(env.catalog.lookup(owner, id));
    const unread = env.unread.has(id);
    return view.Memo(`btw-label-${id}`, unread ? `${title}\n` : title, () => {
        const children = [ui.icon("comment", LABEL_ICON), ui.text(title, LABEL_TEXT)];
        if (unread) children.push(ui.box({
            role: "img", label: env.I18n.T("tab.unread"), w: 6, h: 6, radius: 3, fill: "status-info",
        }));
        return ui.row({ shrink: true, minW: 0, gap: 6, align: "center", help: title }, children);
    });
};

/** Display the status words, allowing long explanations to wrap. */
function meta(words) {
    return ui.text(words, { size: 12, lineHeight: 18, color: "text-faint", wrap: true, shrink: true, minW: 0 });
}

/** Draw icon with a stable key, a label and an onPress action unless disabled.
 * A menuTrigger lets the host handle mouse, touch and keyboard activation. */
function action(key, icon, label, onPress, disabled, menuTrigger = false) {
    return ui.iconButton({ key, icon, label, help: label, size: "small", variant: "ghost-muted", onPress, disabled, menuTrigger });
}

/** Use the window services in env to show destinations at anchorKey in the
 * header of chat. Ignore a late selection if owner or its visible tab changed. */
async function workspace(env, owner, chat, anchorKey) {
    const destination = await env.Menu.OpenAsync({
        anchorKey, align: "end", label: env.I18n.T("continue"),
        items: [
            { id: "current", title: env.I18n.T("current"), help: env.I18n.T("current.help") },
            { id: "shared", title: env.I18n.T("shared"), help: env.I18n.T("shared.help") },
        ],
    });
    if (!destination || !env.catalog.active(owner) || !env.writable(owner.session)) return;
    const id = chat.record.id;
    if (owner.tabs.get(id) !== chat || env.Layout.PanelState(id, owner.session) !== "visible") return;
    env.dispatch(owner, chat, { type: "continue", destination });
}

/** Label owner's chat using env. A read-only window disables both actions. */
function header(env, owner, chat, writable) {
    const t = (key) => env.I18n.T(key);
    const title = chat?.record.title || chat?.record.question;
    const anchor = `btw-continue-${chat?.record.id || "missing"}`;
    return ui.row({ w: "full", px: 12, pt: 10, pb: 4, gap: 4, align: "center" }, [
        ui.text(title ? env.catalog.title(chat.record) : t("sideQuestion"), {
            size: 13, weight: "medium", shrink: true, minW: 0, truncate: true,
        }),
        ui.spacer(),
        action(anchor, "chat-continue", t("continue"),
            () => workspace(env, owner, chat, anchor), !writable || !chat || !machine.canContinue(chat), true),
        action("delete", "outline-trash", t("delete.title"),
            () => env.dispatch(owner, chat, { type: "remove" }), !writable || !chat || !machine.removable(chat)),
    ]);
}

/** Show request for owner's chat using env. Only a writable window can decide it. */
function permission(env, owner, chat, request, writable) {
    const respond = (action) => env.dispatch(owner, chat, { type: "respond", action });
    return ui.col({ w: "full", gap: 6 }, [
        ui.text(request.message || request.action, { size: 13, wrap: true }),
        ui.text(request.resources.join("\n"), { size: 12, color: "text-muted", wrap: true }),
        ui.row({ gap: 6 }, [
            ui.button({ text: env.I18n.T("reject"), size: "small", disabled: !writable, onPress: () => respond("reject") }),
            ui.button({ text: env.I18n.T("allow"), size: "small", disabled: !writable, onPress: () => respond("once") }),
        ]),
    ]);
}

/** Derive the native editor mode for chat from delivery and the window's writable permission. */
function mode(chat, writable) {
    if (!writable) return "readOnly";
    if (machine.editable(chat)) return "ready";
    if (chat.phase.kind === "running") return "running";
    if (["sending", "branching"].includes(chat.phase.kind)) return "sending";
    return "waiting";
}

/** Bind owner's active chat to the pane in props using env. A writable pane owns
 * a separate editor; the native command list uses the chat's history and session. */
function bind(env, owner, chat, props, writable) {
    const pane = props.pane || props.placement;
    const rows = machine.visible(chat);
    const record = chat.record;
    const state = mode(chat, writable);
    const activity = chat.phase.kind === "loading" ? chat.phase.from : chat.phase.kind;
    const running = !chat.phase.permission && ["running", "sending", "responding"].includes(activity);
    // Give the native status row the new prompt as its anchor even before
    // the server echoes it. Only delivered rows can be selected for a fork.
    const echo = chat.phase.outgoing;
    const displayed = echo ? rows.concat([{
        type: "user", id: echo.id, text: echo.text || echo.file,
    }]) : rows;
    const input = state === "readOnly" ? null : env.editor(owner, chat, pane);
    env.Sessions.BindSide({
        server: owner.server, origin: owner.session, instance: props.instance, pane,
        draft: record.files || record.id, revision: echo?.id || `${chat.revision}:${rows.length}`, mode: state, editor: input?.id,
        choice: record.choice, running, followUp: running || activity === "running" || activity === "queued",
        session: record.sessionID, reversed: !!record.reversals?.length, revert: env.I18n.T("revert.title"),
    }, displayed);
}

/** Render the delivery controls above the native timeline of owner's chat. The host supplies
 * env, the panel view and its placement props even when a tab is temporarily hidden. */
panel.render = function (env, view, props, owner, chat) {
    const phase = chat?.phase || { kind: "missing" };
    const writable = env.writable(owner.session);
    const items = [header(env, owner, chat, writable)];
    const body = [];
    if (props.active) {
        if (chat) bind(env, owner, chat, props, writable);
        else env.Sessions.UnbindSide(props.pane || props.placement);
    }
    // A copied tab has no local row until discovery resolves its server identity.
    if (!chat && owner.index.kind !== "loading") body.push(meta(env.I18n.T("missing")));
    if (chat?.notice && !chat.record.reversals?.length) body.push(meta(chat.notice));
    if (chat?.record.source) {
        const source = env.catalog.lookup(owner, chat.record.source);
        if (source) body.push(ui.button({
            key: "source", text: env.I18n.T("source", { title: env.catalog.title(source) }),
            size: "small", variant: "ghost-muted", onPress: () => env.catalog.open(owner, source),
        }));
    }
    if (phase.kind === "running" && phase.permission) {
        body.push(permission(env, owner, chat, phase.permission, writable));
    }
    for (const item of phase.pending || []) {
        body.push(ui.col({ key: `btw-queued-${item.id}`, w: "full", gap: 4 }, [
            ui.row({ w: "full", gap: 4, align: "center" }, [
                meta(env.I18n.T("queued")), ui.spacer(),
                action(`btw-cancel-${item.id}`, "close", env.I18n.T("cancelQueued"),
                    () => env.dispatch(owner, chat, { type: "cancel", id: item.id }), !writable || phase.kind !== "queued"),
            ]),
            ui.text(item.text, QUESTION),
        ]));
    }
    if (!writable) {
        if (chat?.record.draft) body.push(meta(env.I18n.T("draft")), ui.text(chat.record.draft, QUESTION));
        body.push(meta(env.I18n.T("readOnly")));
    }
    if (body.length) items.push(ui.col({
        key: "delivery", w: "full", px: 16, py: 6, gap: 6, maxH: Math.max(80, props.height * 0.4), scrollY: true,
    }, body));
    // Reversing the first prompt hides its rows, but it is still an existing chat.
    const empty = writable && phase.kind === "ready" && !chat.rows.length && !chat.notice;
    if (empty) {
        // Below the height of the header, composer and illustrated hint,
        // give the text the full available width and omit the decorative icon.
        const short = props.height < 240;
        const hint = ui.text(env.I18n.T("intro"), {
            size: 13, lineHeight: 20, color: "text-muted", maxW: short ? 480 : 268, wrap: true, textAlign: "center",
        });
        // Only the spacers can collapse. Even a wrapped translation must
        // contribute its full height when a tall draft leaves too little room.
        items.push(ui.spacer(), ui.col({
            key: "btw-intro", w: "full", px: 20, py: 4, align: "center", gap: 12,
        }, short ? [hint] : [ui.icon("chat-plus", { size: 24, color: "icon-weak" }), hint]), ui.spacer());
    }
    // Rune gives even grow: 0 a zero starting height. Let the header size
    // itself to the delivery controls so the timeline cannot cover them.
    return ui.col({ key: "session-btw-panel", w: "full", ...(empty ? { grow: 1 } : {}), fill: "bg-base" }, items);
};

module.exports = panel;
