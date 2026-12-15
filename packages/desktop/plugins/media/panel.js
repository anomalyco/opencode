const ui = require("@opencode/ui");

const icons = { image: "photo", video: "outline-video", audio: "waveform", document: "file-document" };

function action(key, text, onPress, selected) {
    return ui.button({ key, text, size: "small", variant: selected ? "neutral" : "ghost-muted", onPress });
}

function caption(value, color) {
    return ui.text(value, { size: 12, lineHeight: 18, color, noWrap: true, fadeOut: true, shrink: true, minW: 0 });
}

function infoText(env, item) {
    const source = env.I18n.T(item.source);
    if (!item.bytes) return source;
    const size = item.bytes < 1024 ? `${item.bytes} B`
        : item.bytes < 1048576 ? `${env.I18n.Number(Math.ceil(item.bytes / 1024))} KB`
        : `${env.I18n.Number(Math.round(item.bytes / 104857.6) / 10)} MB`;
    return `${source}  ·  ${size}`;
}

function card(env, props, item, width) {
    const name = item.name || item.path || item.mime;
    const path = item.environmentID === "local" && item.path
        ? env.Workspace.Relative(item.path, props.directory) : null;
    const fallback = ui.icon(icons[item.type], { size: 24, color: "text-muted" });
    const sid = props.sessionId;
    const jump = () => env.Timeline.ScrollToMessage(sid, item.messageID, { highlight: true });
    let image = null;
    if (item.type === "image") {
        if (item.blobID) {
            image = env.Images.Load(`/api/experimental/blob/${env.Server.EncodeUri(item.blobID)}/content`, { maxSize: 384 });
        } else if (path && env.Server.IsLocal()) {
            image = env.Images.LoadWorkspace(path, { maxSize: 384 });
        }
    }
    const height = Math.floor(width * 0.68);
    const face = image ? ui.image({ image, w: "full", h: height, fit: "cover", radius: 6 }, fallback) : fallback;
    const preview = ui.row({
        key: `media-preview-${item.id}`, role: "button", label: name,
        help: path ? env.I18n.T("openFile") : env.I18n.T("jump"),
        w: "full", h: height, center: true, fill: "surface-2", hover: "surface-hover", radius: 6, clip: true,
        onPress: path ? () => env.Workspace.OpenFile(sid, path) : jump,
    }, [face]);
    const info = ui.col({ grow: 1, minW: 0, shrink: true }, [
        caption(name, "text-chrome"), caption(infoText(env, item), "text-muted"),
    ]);
    return ui.col({ key: `media-card-${item.id}`, w: width, gap: 4 }, [
        preview,
        ui.row({
            key: `media-jump-${item.id}`, role: "button", label: `${env.I18n.T("jump")}: ${name}`,
            help: env.I18n.T("jump"), w: "full", align: "center", px: 4, py: 2,
            gap: 4, radius: 4, hover: "surface-hover", onPress: jump,
        }, [info, ui.icon("arrow-up-right", { size: 14, color: "text-muted" })]),
    ]);
}

function grid(env, props, items) {
    const available = Math.max(96, props.width - 28);
    const columns = Math.max(1, Math.min(4, Math.floor((available + 10) / 206)));
    const width = Math.floor((available - (columns - 1) * 10) / columns);
    const rows = [];
    for (let i = 0; i < items.length; i += columns) {
        rows.push(ui.row({ gap: 10, w: "full" },
            items.slice(i, i + columns).map((item) => card(env, props, item, width))));
    }
    return ui.col({ gap: 12, w: "full" }, rows);
}

// Timeline summaries only cover loaded history. Preserve older rows and their exact jump IDs.
function grouped(env, props, items) {
    const prompts = env.Timeline.Turns(props.sessionId).filter((turn) => turn.role === "user");
    const groups = [];
    for (const item of items) {
        let index = prompts.length - 1;
        while (index >= 0 && prompts[index].messageId !== item.messageID &&
            (!prompts[index].timestamp || prompts[index].timestamp > item.time.created)) index--;
        let group = groups[groups.length - 1];
        if (!group || group.index !== index) {
            group = { index, items: [] };
            groups.push(group);
        }
        group.items.push(item);
    }
    return ui.col({ gap: 16, w: "full" }, groups.map((group) => {
        const prompt = prompts[group.index];
        const title = prompt ? env.I18n.T("turn", { number: group.index + 1 }) : env.I18n.T("earlier");
        const label = prompt && prompt.text ? `${title}  ·  ${prompt.text.split("\n")[0]}` : title;
        return ui.col({ gap: 6, w: "full" }, [caption(label, "text-muted"), grid(env, props, group.items)]);
    }));
}

function render(env, props) {
    const { I18n, state, kinds } = env;
    const cursor = state.cursors[state.cursors.length - 1];
    const res = env.page(props.sessionId, state.filter, cursor);
    const page = res.json;
    const ok = page && Array.isArray(page.data) && page.counts && res.status !== "error";
    const counts = ok ? page.counts : {};
    const count = state.filter === "all" ? env.total(counts) : counts[state.filter];
    const filters = ["all", ...kinds].map((kind) => ({
        id: kind, key: `media-filter-${kind}`, icon: icons[kind] || "dot-grid",
        label: I18n.T(kind) + (ok && kind !== "all" ? ` (${counts[kind]})` : ""),
    }));
    const toolbar = ui.row({ w: "full", align: "center", gap: 6, px: 12, py: 8 }, [
        ui.segmented({
            key: "media-filter", items: filters, value: state.filter,
            onChange(event) {
                state.filter = event.value || "all";
                env.reset();
            },
        }),
        ui.row({ grow: 1 }, []),
        action("media-group", I18n.T(state.group ? "grid" : "byTurn"), () => {
            state.group = !state.group;
            env.changed.Fire();
        }, false),
    ]);
    const body = [];
    if (ok) {
        body.push(ui.row({ w: "full", align: "center", gap: 6 }, [
            caption(`${I18n.T(state.filter)}  ·  ${I18n.Number(count)}`, "text-muted"),
            ui.row({ grow: 1 }, []),
            ui.iconButton({ key: "media-refresh", icon: "refresh", size: "small", variant: "ghost-muted", label: I18n.T("refresh"), onPress: env.reset }),
        ]));
        if (page.data.length) body.push(state.group ? grouped(env, props, page.data) : grid(env, props, page.data));
        else body.push(caption(I18n.T("empty"), "text-muted"));
        const nav = [];
        if (cursor) nav.push(action("media-newer", I18n.T("newer"), () => {
            state.cursors.pop();
            env.changed.Fire();
        }, true));
        if (page.cursor && page.cursor.next) nav.push(action("media-older", I18n.T("older"), () => {
            // Bound back history even when a session has thousands of items.
            if (state.cursors.length === 64) state.cursors.shift();
            state.cursors.push(page.cursor.next);
            env.changed.Fire();
        }, true));
        if (nav.length) body.push(ui.row({ gap: 8, center: true, w: "full" }, nav));
    } else if (res.status === "loading") {
        body.push(caption(I18n.T("loading"), "text-muted"));
    } else {
        body.push(ui.text(I18n.T("failed"), { size: 13, lineHeight: 20, color: "text-muted", wrap: true }));
        body.push(action("media-retry", I18n.T("retry"), env.reset, true));
    }
    return ui.col({ key: "media-panel", w: "full", h: "full", fill: "bg-base" }, [
        toolbar,
        ui.col({ key: `media-list-${state.filter}-${cursor || "first"}`, w: "full", grow: 1, minH: 0, scrollY: true }, [
            ui.col({ w: "full", gap: 12, px: 12, pb: 16 }, body),
        ]),
    ]);
}

module.exports = { render };
