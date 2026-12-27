// The draft's model picker, drawn to the main composer's (`opencode-pickers/src/presets/view.rs`):
// a search box, Recent and each provider's models, and the highlighted model's effort levels.

const ui = require("@opencode/ui");

const picker = {};

const WIDTH = 480;
const LIST_H = 358;
const ROW_H = 31;
const HEADING_H = 34;
const RECENT_ROWS = 3;
const EFFORTS = ["off", "none", "thinking", "minimal", "low", "medium", "high", "xhigh", "max"];

// The providers that lead the main picker's list, in its order (`POPULAR` in `host/models.rs`).
const POPULAR = ["opencode-go", "opencode", "google-ai-plan", "openai", "anthropic", "claude-agent", "github-copilot", "google", "openrouter", "vercel"];

const TEXT = Object.freeze({ size: 13, weight: "regular", lineHeight: 20, truncate: true, shrink: true, minW: 0 });
const HEADING = Object.freeze({ size: 11.5, weight: "medium", lineHeight: 14, color: "text-muted", truncate: true });

// Who makes a model, by the start of its id (`maker_of` in `presets/mod.rs`), as `icons/maker-*.svg`.
const MAKERS = [
    [/^claude/, "claude-agent"],
    [/^(gpt|codex|chatgpt|o\d)/, "openai"],
    [/^(gemini|gemma)/, "google"],
    [/^grok/, "xai"],
    [/^deepseek/, "deepseek"],
    [/^(kimi|moonshot)/, "moonshotai"],
    [/^glm/, "zhipuai"],
    [/^(qwen|qwq)/, "alibaba"],
    [/^(mistral|codestral|devstral|magistral|ministral|pixtral)/, "mistral"],
    [/^(llama|muse)/, "meta"],
    [/^minimax/, "minimax"],
    [/^nemotron/, "nvidia"],
];

function icon(m) {
    const id = m.modelId.slice(m.modelId.lastIndexOf("/") + 1).toLowerCase();
    const maker = m.providerId === "claude-agent" ? "claude-agent" : MAKERS.find(([start]) => start.test(id))?.[1];
    // Named with its plugin: a virtual list builds its rows outside the plugin's own icon names.
    return maker ? `btw:maker-${maker}` : "models";
}

function effortLabel(level) {
    if (level === "xhigh") {
        return "XHigh";
    }
    return level.split(/[-_]/).filter(Boolean).map((w) => w[0].toUpperCase() + w.slice(1)).join(" ");
}
picker.effortLabel = effortLabel;

function same(m, ref) {
    return ref != null && m.providerId === ref.providerID && m.modelId === ref.id;
}

// Console providers are named "Workspace / Provider".
function providerName(m) {
    const name = m.providerName || m.providerId;
    return m.integration === "opencode" ? name.slice(name.lastIndexOf(" / ") + 1).replace(/^\/ /, "") : name;
}

// The heading a model is listed under: its provider, or who pays for it (`payer_of`).
function account(env, m) {
    if (m.providerId !== "opencode-go" && m.free) {
        return ["free", env.I18n.T("model.presets.account.free")];
    }
    if (m.providerId !== "opencode-go" && m.integration === "opencode") {
        return ["console", env.I18n.T("model.presets.account.console")];
    }
    return [m.providerId, providerName(m)];
}

function compare(a, b) {
    const rank = (m) => (POPULAR.indexOf(m.providerId) + POPULAR.length + 1) % (POPULAR.length + 1);
    return (
        a.free - b.free ||
        rank(a) - rank(b) ||
        providerName(a).localeCompare(providerName(b)) ||
        a.name.localeCompare(b.name, undefined, { numeric: true })
    );
}

// The list's headings and models in order. `row` counts models alone, for the highlight.
function entries(env, chat, session) {
    const query = env.search.Text().trim().toLowerCase();
    const words = query.split(/\s+/);
    const models = env.Models.List().filter((m) => {
        const text = `${m.providerName || m.providerId} ${m.name} ${m.modelId}`.toLowerCase();
        return words.every((word) => text.includes(word));
    });
    const groups = new Map();
    if (query === "") {
        // The model in use, the composer's, then what this session's side questions used last.
        const used = [chat.info.model, chat.status.initial, ...env.saved(session).map((c) => c.model).reverse()];
        const recent = [...new Set(used.map((ref) => models.find((m) => same(m, ref))))].filter(Boolean);
        if (recent.length) {
            groups.set("recent", { label: env.I18n.T("dialog.model.recent"), provider: true, models: recent.slice(0, RECENT_ROWS) });
        }
    }
    for (const m of models.sort(compare)) {
        const [id, label] = account(env, m);
        const key = `account-${id}`;
        if (!groups.has(key)) {
            groups.set(key, { label, provider: id === "free" || id === "console", models: [] });
        }
        groups.get(key).models.push(m);
    }
    const out = [];
    let row = 0;
    for (const [key, group] of groups) {
        out.push({ key, label: group.label });
        for (const model of group.models) {
            out.push({ key: `${key}/${model.providerId}/${model.modelId}`, model, provider: group.provider, row });
            row += 1;
        }
    }
    return out;
}

function draft(env, data) {
    const chat = data && env.state.sessions[data.session]?.[data.id];
    return chat?.status.kind === "draft" ? chat : null;
}

// Moves the highlight by `delta` rows, stopping at either end.
picker.move = function (env, delta) {
    const chat = draft(env, env.picking);
    if (chat == null) {
        return;
    }
    const count = entries(env, chat, env.picking.session).filter((e) => e.model).length;
    env.highlight = Math.max(0, Math.min(count - 1, env.highlight + delta));
    env.refresh();
};

// The server's catalog entries for the session's directory: `Models.List` has no effort levels.
function catalog(env, chat, session) {
    const directory = env.Sessions.Get(chat.info.target || session)?.directory;
    const query = directory ? `?location%5Bdirectory%5D=${env.Server.EncodeUri(directory)}` : "";
    const res = env.Server.Resource(`/api/model${query}`, env.catalog);
    const byKey = new Map((res.json?.data ?? []).map((x) => [`${x.providerID}/${x.id}`, x]));
    return { generation: res.generation, get: (m) => byKey.get(`${m.providerId}/${m.modelId}`) };
}

function levels(info) {
    const rank = (level) => (EFFORTS.indexOf(level) + EFFORTS.length + 1) % (EFFORTS.length + 1);
    return (info?.variants ?? []).map((v) => v.id).sort((a, b) => rank(a) - rank(b));
}

// The level a model starts at: its own default, else medium where it has one.
function standard(info) {
    return info?.experimental?.defaultVariant ?? info?.variants.find((v) => v.id === "medium")?.id;
}

picker.render = function (env, view, data) {
    const chat = draft(env, data);
    if (chat == null) {
        return null;
    }
    const { session, id } = data;
    const model = chat.info.model;
    const T = env.I18n.T;
    const list = entries(env, chat, session);
    const active = list.find((e) => e.row === env.highlight);
    const infos = catalog(env, chat, session);

    // A level picked here, else the one in use, else the composer's own for its model, else the
    // model's default.
    function effort(m) {
        const picked = env.efforts[`${m.providerId}/${m.modelId}`];
        const variant = picked ?? [model, chat.status.initial].find((ref) => same(m, ref))?.variant ?? standard(infos.get(m));
        return variant === "default" ? undefined : variant;
    }
    function ref(m) {
        const variant = effort(m);
        return { providerID: m.providerId, id: m.modelId, ...(variant ? { variant } : {}) };
    }

    function row(entry) {
        const m = entry.model;
        const variant = effort(m);
        return ui.option({
            key: entry.key,
            direction: "row",
            label: `${providerName(m)} / ${m.name}`,
            selected: same(m, model),
            fill: entry === active ? "surface-press" : undefined,
            hover: entry === active ? undefined : "surface-hover",
            w: "full",
            h: ROW_H,
            px: 8,
            gap: 8,
            radius: 5,
            align: "center",
            onPress: () => env.choose(session, id, ref(m)),
        }, [
            ui.icon(icon(m), { size: 14, color: "icon-weak" }),
            ui.row({ gap: 6, align: "center", grow: 1, shrink: true, minW: 0 }, [
                ui.text(m.name, TEXT, { color: "text-chrome" }),
                ...(variant ? [ui.text(effortLabel(variant), TEXT, { color: "text-muted" })] : []),
                ...(entry.provider ? [ui.text(`·  ${providerName(m)}`, TEXT, { color: "text-faint" })] : []),
            ]),
        ]);
    }

    function heading(entry) {
        return ui.row({ key: entry.key, w: "full", h: HEADING_H, px: 8, pb: 7, align: "end" }, [ui.text(entry.label, HEADING)]);
    }

    const label = T("ui.promptInput.chooseModel");
    const placeholder = T("dialog.model.search.placeholder");
    const height = list.reduce((sum, e) => sum + (e.model ? ROW_H : HEADING_H), 0);
    const offered = active ? levels(infos.get(active.model)) : [];
    return ui.col({ w: WIDTH, radius: 8, fill: "surface-1", shadow: "floating" }, [
        ui.row({ w: "full", pt: 7, px: 7 }, [
            ui.row({ w: "full", h: 32, px: 10, radius: 6, fill: "surface-2", border: "border-weak", align: "center" }, [
                ui.field({
                    key: "btw-search",
                    editor: env.search,
                    variant: "bare",
                    label: placeholder,
                    placeholder,
                    w: "full",
                    keys: ["ArrowUp", "ArrowDown"],
                    onSubmit: () => {
                        if (active) {
                            env.choose(session, id, ref(active.model));
                        }
                    },
                }),
            ]),
        ]),
        list.length
            ? ui.listbox({ key: "btw-options", label, focusGroup: true, w: "full", px: 7, py: 4 }, [
                ui.virtualList({
                    key: "btw-options-list",
                    w: "full",
                    h: Math.min(height, LIST_H - 8),
                    count: list.length,
                    estimatedRowHeight: ROW_H,
                    version: JSON.stringify([id, env.search.Text(), model, env.highlight, env.efforts, list.length, infos.generation]),
                    // The first model brings its heading into view with it.
                    scrollToIndex: env.highlight === 0 ? 0 : list.indexOf(active),
                    rowKey: (index) => list[index].key,
                    renderRow: (index) => (list[index].model ? row(list[index]) : heading(list[index])),
                }),
            ])
            : ui.text(T("dialog.model.empty"), TEXT, { color: "text-faint", px: 17, py: 11 }),
        ...(offered.length
            ? [
                ui.box({ w: "full", h: 1, fill: "border-weak" }),
                ui.row({ key: "btw-efforts", role: "group", label: T("model.presets.effort"), w: "full", pad: 10, gap: 2 },
                    offered.map((level) => {
                        const on = effort(active.model) === level;
                        const name = effortLabel(level);
                        return ui.row({
                            key: `btw-effort-${level}`,
                            role: "button",
                            label: name,
                            // A longer name takes a wider share, as the main picker's levels do.
                            grow: name.length + 3,
                            minW: 0,
                            h: 24,
                            px: 4,
                            radius: 4,
                            center: true,
                            fill: on ? "surface-2" : undefined,
                            hover: on ? undefined : "surface-hover",
                            onPress: () => env.tune(session, id, active.model, level, same(active.model, model)),
                        }, [
                            ui.text(name, { size: 12, lineHeight: 16, weight: on ? "medium" : "regular", color: on ? "text-chrome" : "text-muted", truncate: true }),
                        ]);
                    })
                ),
            ]
            : []),
    ]);
};

// Opens the picker over the element `key`, with the model in use highlighted.
picker.open = function (env, session, id, key) {
    env.picking = { session, id };
    env.highlight = 0;
    env.efforts = {};
    env.search.SetText("");
    env.Popover.Open({ id: "models", anchorKey: key, triggerKey: key, side: "top", align: "start", gap: 6, data: env.picking });
    env.search.Focus();
};

module.exports = picker;
