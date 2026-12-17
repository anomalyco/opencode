const ui = require("@opencode/ui");

const PANEL = Object.freeze({ w: "full", h: "full", fill: "bg-base" });
const SCROLL = Object.freeze({ w: "full", grow: 1, minH: 0, scrollY: true });
const NOTE = Object.freeze({ size: 12, lineHeight: 18, color: "text-muted", wrap: true });
const working = (env) => ui.shimmer(env.I18n.T("working"), { size: 13, lineHeight: 20 });

function failure(env, result, update) {
    return ui.col({ gap: 8, pad: 12 }, [
        ui.text(result.error || env.I18n.T("requestFailed"), NOTE),
        ui.button({ text: env.I18n.T("retry"), size: "small", onPress: update }),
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

function tip(env, store) {
    if (!store.Get()) return null;
    const dismiss = env.I18n.T("thread.dismiss");
    return ui.row({ key: "btw-tip", w: "full", px: 8, py: 4, mb: 8, gap: 8, align: "center" }, [
        ui.text(env.I18n.T("thread.tip"), { ...NOTE, grow: 1, minW: 0 }),
        ui.iconButton({ icon: "close", label: dismiss, help: dismiss, size: "small", variant: "ghost-muted",
            onPress: () => { store.Set(false); env.refresh(); } }),
    ]);
}

module.exports = { tip, history };
