const ui = require("@opencode/ui");
const pickers = require("./model");

const PANEL = Object.freeze({ w: "full", h: "full", fill: "bg-base" });
const SCROLL = Object.freeze({ w: "full", grow: 1, minH: 0, scrollY: true });
const NOTE = Object.freeze({ size: 12, lineHeight: 18, color: "text-muted", wrap: true });
const working = (env) => ui.shimmer(env.I18n.T("working"), { size: 13, lineHeight: 20 });

function failure(env, result, update) {
    return ui.col({ gap: 8, pad: 12 }, [
        ui.text(result.error || env.I18n.T("requestFailed"), NOTE),
        ui.button({ text: env.I18n.T("retry"), size: "small", onPress: () => update({ type: "changed" }) }),
    ]);
}

function history(env, result, open, remove, update) {
    if (result.status === "error") return failure(env, result, update);
    const threads = result.json?.data;
    const rows = [];
    if (!threads) rows.push(working(env));
    else if (!threads.length) rows.push(ui.text(env.I18n.T("thread.empty"), NOTE));
    else for (const thread of threads) {
        const time = thread.time;
        const label = env.I18n.T("thread.delete");
        rows.push(ui.row({ key: thread.id, align: "center", gap: 4, radius: 6, hover: "surface-hover" }, [
            ui.col({ role: "button", grow: 1, minW: 0, pad: 8, onPress: () => open(thread) }, [
                ui.text(thread.title || env.I18n.T("thread.label"), {
                    size: 13, lineHeight: 20, weight: "medium", color: "text-strong", truncate: true, dir: "auto",
                }),
                ui.text(time.busy > (time.idle || 0) ? env.I18n.T("working") :
                    env.I18n.Date(time.created, "monthDayYearTime"), NOTE),
            ]),
            ui.iconButton({ icon: "trash", label, help: label, variant: "ghost-muted", onPress: () => remove(thread.id) }),
        ]));
    }
    return ui.col(PANEL, [ui.col(SCROLL, { pad: 12 }, rows)]);
}

function question(id, text) {
    return ui.col({ key: id, w: "full", align: "end" }, [
        ui.col({ maxW: 565, px: 12, py: 8, radius: 10, fill: "surface-2" }, [
            ui.text(text, { size: 14, lineHeight: 21, wrap: true, selectable: true, dir: "auto", color: "text-chrome" }),
        ]),
    ]);
}

function message(env, item) {
    if (item.type === "user") return question(item.id, item.text);
    if (item.type === "idle") {
        if (item.error) return ui.text(item.error.message, NOTE);
        if (item.outcome === "interrupted") return ui.text(env.I18n.T("thread.interrupted"), NOTE);
    }
    if (item.type !== "assistant") return null;
    const parts = [];
    for (const part of item.content) {
        if (part.type === "text" && part.text) {
            parts.push(ui.markdown({ source: part.text, lineHeight: 25.2, w: "full" }));
        }
        if (part.type === "tool") {
            const state = part.state;
            const input = state.input;
            const detail = input?.path || input?.query || input?.command || "";
            const label = part.name === "handoff" && state.status === "completed" ?
                env.I18n.T("thread.sent") : [part.name, detail, state.error?.message].filter(Boolean).join(" · ");
            parts.push(ui.text(label, NOTE));
        }
    }
    return parts.length ? ui.col({ key: item.id, w: "full", gap: 8 }, parts) : null;
}

function permission(env, request, tab, update) {
    const handoff = request.action === "handoff";
    const title = handoff ? env.I18n.T("thread.handoff") :
        env.I18n.T("thread.permission", { action: request.action });
    const detail = handoff ? request.metadata?.message : request.message || request.resources.join("\n");
    const reply = (decision) => update({
        type: "submit", route: `permission/${request.id}/reply`, body: { decision },
    });
    const disabled = tab.phase !== "ready";
    return ui.col({ key: "btw-permission", radius: 12, pad: 16, gap: 12, fill: "surface-1", shadow: "raised" }, [
        ui.text(title, { size: 14, lineHeight: 20, weight: "medium", wrap: true, color: "text-strong" }),
        ui.col({ maxH: 128, scrollY: true }, [ui.text(detail || "", NOTE)]),
        ui.row({ justify: "end", gap: 8 }, [
            ui.button({ text: env.I18n.T("thread.reject"), variant: "ghost", size: "small", disabled,
                onPress: () => reply("reject") }),
            ui.button({ text: env.I18n.T(handoff ? "thread.send" : "thread.allow"), variant: "contrast",
                size: "small", disabled, onPress: () => reply("once") }),
        ]),
    ]);
}

function composer(env, view, tab, running, update, model, compact) {
    const editor = tab.editor;
    const send = () => {
        const text = editor.Text().trim();
        if (text) update({ type: "submit", route: "prompt", body: { text } });
    };
    const label = env.I18n.T(running ? "thread.stop" : "thread.send");
    const busy = tab.phase !== "ready";
    const disabled = busy || (!running && !editor.Text().trim());
    return ui.col({ key: "btw-composer", radius: 12, fill: view.dark ? "surface-1" : "bg-base", shadow: "raised" }, [
        ui.col({ pl: 16, pr: 12, pt: 16, pb: 8, maxH: 180, scrollY: true }, [
            ui.field({ key: "btw-follow-up", editor, variant: "bare", w: "full", dir: "auto",
                label: env.I18n.T("thread.followUp"), size: "large", multiline: true,
                placeholder: env.I18n.T("thread.followUp"), readOnly: busy, onSubmit: send }),
        ]),
        ui.row({ h: 44, pl: 16, pr: 8, gap: 4, align: "center" }, [
            ui.text(env.I18n.T(compact ? "tab.title" : "thread.label"), {
                size: 13, lineHeight: 20, color: "text-faint", noWrap: true,
            }),
            ...pickers(env, tab, model, compact, update),
            ui.box({ grow: 1 }),
            ui.row({
                key: "btw-submit", role: "button", label, help: label, disabled,
                w: 28, h: 28, radius: 6, center: true, fill: "surface-inverse",
                opacity: disabled ? 0.4 : 1, focusable: !disabled,
                onPress: running ? () => update({ type: "submit", route: "interrupt" }) : send,
            }, [ui.icon(running ? "stop" : "arrow-up", { size: 16, color: "bg-base" })]),
        ]),
    ]);
}

function thread(env, view, tab, tip, read, update, encode, width) {
    const base = `/api/session/${tab.id}`;
    const info = read(base);
    const pending = read(`${base}/inbox`);
    const permissions = read(`${base}/permission`);
    const request = permissions.json?.data?.[0];
    const time = info.json?.data?.time;
    const rows = [];
    const messages = [];
    const generations = [];
    // Read newest first and stop at core's notice. Earlier rows belong to the main session.
    let url = `${base}/message?order=desc&limit=50`;
    for (let page = 0; page < tab.pages && url; page++) {
        const result = read(url);
        if (result.status === "error") return failure(env, result, update);
        if (!result.json) {
            rows.push(working(env));
            url = "";
            break;
        }
        generations.push(result.generation);
        const next = result.json.cursor?.next;
        url = next ? `${base}/message?limit=50&cursor=${encode(next)}` : "";
        for (const item of result.json.data) {
            if (item.time.created < time?.created ||
                (item.type === "synthetic" && item.metadata?.notice === "side-thread")) {
                url = "";
                break;
            }
            messages.push(item);
        }
    }
    for (const result of [info, pending, permissions]) {
        if (result.status === "error") return failure(env, result, update);
    }
    if (url) rows.push(ui.button({ text: env.I18n.T("thread.older"), size: "small",
        variant: "ghost-muted", onPress: () => update({ type: "older" }) }));
    // Typing only updates the dock. Reuse the rendered Markdown until a page changes.
    const version = [env.I18n.Locale().id, view.dark, ...generations].join(":");
    rows.push(view.Memo(`btw-messages-${tab.id}`, version, () =>
        ui.col({ w: "full", gap: 16 }, messages.slice().reverse().map((item) => message(env, item)).filter(Boolean))
    ));
    const queued = (pending.json?.data || []).filter((item) => item.type === "user" &&
        !messages.some((message) => message.id === item.id));
    for (const item of queued) rows.push(question(item.id, item.payload.text));
    const running = time && time.busy > (time.idle || 0);
    if ((running || queued.length) && !request) rows.push(working(env));

    const dock = [];
    if (request) {
        dock.push(permission(env, request, tab, update));
    } else {
        if (tip.Get() && messages.some((item) => item.type === "assistant" &&
            item.content.some((part) => part.type === "tool" && part.name === "handoff"))) {
            task.defer(() => tip.Set(false));
        } else if (tip.Get()) {
            const dismiss = env.I18n.T("thread.dismiss");
            dock.push(ui.row({ key: "btw-tip", px: 8, py: 4, gap: 8, align: "center" }, [
                ui.text(env.I18n.T("thread.tip"), { ...NOTE, grow: 1, minW: 0 }),
                ui.iconButton({ icon: "close", label: dismiss, help: dismiss, size: "small", variant: "ghost-muted",
                    onPress: () => { tip.Set(false); env.refresh(); } }),
            ]));
        }
        const model = info.json?.data?.model ?? messages.find((item) => item.type === "assistant")?.model;
        dock.push(composer(env, view, tab, running, update, model, width < 520));
    }
    return ui.col(PANEL, { key: tab.id }, [
        ui.col(SCROLL, { stickBottom: true, align: "center" }, [
            ui.col({ w: "full", maxW: 744, px: 24, pt: 24, pb: 32, gap: 16 }, rows),
        ]),
        ui.col({ px: 12, pb: 12, gap: 8 }, dock),
    ]);
}

module.exports = { thread, history };