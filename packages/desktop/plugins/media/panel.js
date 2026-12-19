const ui = require("@opencode/ui");

const icons = { image: "photo", video: "outline-video", audio: "waveform", document: "file-document" };
const thumbnailSize = 384;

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

function load(env, file, maxSize) {
    return file.src ? env.Images.Load(file.src, { maxSize })
        : env.Images.LoadWorkspace(file.path, { maxSize });
}

function preview(env, { images, index }) {
    const file = images[index];
    const full = load(env, file, 2048);
    // Keep the thumbnail visible while the larger copy decodes.
    const image = full && env.Images.State(full).status === "loading" ? load(env, file, thumbnailSize) : full;
    const rtl = env.I18n.Direction() === "rtl";
    const forward = rtl ? "ArrowLeft" : "ArrowRight";
    function step(delta) {
        const next = index + delta;
        if (images[next]) env.Dialog.Open("image", { images, index: next });
    }
    const unavailable = caption(env.I18n.T("unavailable"), "text-muted");
    const body = [
        ui.dialogHeader({ title: file.name, wrapTitle: false }),
        ui.row({ w: "full", grow: 1, minH: 0, center: true, px: 12, pb: 12 }, [
            image ? ui.image({ image, label: file.name, w: "full", h: "full", fit: "contain" }, unavailable) : unavailable,
        ]),
    ];
    if (images.length > 1) {
        // Focus inside the frame so it receives arrows as soon as the dialog opens.
        const last = index === images.length - 1;
        body.push(ui.row({ w: "full", center: true, gap: 12, pb: 12 }, [
            ui.iconButton({
                key: "media-previous", icon: rtl ? "outline-arrow-right" : "outline-arrow-left",
                label: env.I18n.T("previousImage"), autofocus: last,
                disabled: index === 0, onPress: () => step(-1),
            }),
            caption(`${env.I18n.Number(index + 1)} / ${env.I18n.Number(images.length)}`, "text-muted"),
            ui.iconButton({
                key: "media-next", icon: rtl ? "outline-arrow-left" : "outline-arrow-right",
                label: env.I18n.T("nextImage"), autofocus: !last,
                disabled: last, onPress: () => step(1),
            }),
        ]));
    }
    return ui.frame({
        direction: "col", w: "full", h: "full", keys: ["ArrowLeft", "ArrowRight"],
        onKey: (event) => step(event.keyName === forward ? 1 : -1),
    }, body);
}

function tile(env, props, item) {
    const name = item.name || item.path || item.mime;
    const path = item.environmentID === "local" && item.path
        ? env.Workspace.Relative(item.path, props.directory) : null;
    const src = item.type === "image" && item.blobID
        ? `/api/experimental/blob/${env.Server.EncodeUri(item.blobID)}/content` : null;
    const file = { name, path, src };
    const image = item.type === "image" && (src || (path && env.Server.IsLocal())) ? load(env, file, thumbnailSize) : null;
    return { ...item, file, image };
}

function card(env, props, item, width) {
    const { file, image } = item;
    const { name, path } = file;
    const fallback = ui.icon(icons[item.type], { size: 24, color: "text-muted" });
    const open = image ? () => env.Dialog.Open("image", { images: props.images, index: props.images.indexOf(file) })
        : path ? () => env.Workspace.OpenFile(props.sessionId, path) : undefined;
    const height = Math.floor(width * 0.68);
    const face = image ? ui.image({ image, w: "full", h: height, fit: "cover", radius: 6 }, fallback) : fallback;
    return ui.col({
        key: `media-card-${item.id}`, w: width, gap: 4, radius: 6, label: name,
        help: env.I18n.T(image ? "preview" : path ? "openFile" : "unavailable"),
        role: open ? "button" : undefined, hover: open ? "surface-hover" : undefined, onPress: open,
    }, [
        ui.row({ w: "full", h: height, center: true, fill: "surface-2", radius: 6, clip: true }, [face]),
        ui.col({ w: "full", px: 4, py: 2 }, [
            caption(name, "text-chrome"), caption(infoText(env, item), "text-muted"),
        ]),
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

// Earlier messages have no loaded turn to jump to.
function grouped(env, props, items) {
    const prompts = env.Timeline.Turns(props.sessionId).filter((turn) => turn.role === "user");
    const turn = env.state.turn;
    const selected = turn ? prompts.findIndex((prompt) => prompt.messageId === turn.id) : -1;
    const groups = [];
    for (const item of items) {
        let index = selected >= 0 ? selected : prompts.length - 1;
        while (selected < 0 && index >= 0 && prompts[index].messageId !== item.messageID &&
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
        const text = caption(label, "text-muted");
        const header = prompt ? ui.row({
            key: `media-turn-${prompt.messageId}`, role: "button", label, help: env.I18n.T("jump"),
            w: "full", align: "center", px: 4, py: 4, gap: 4, radius: 4, hover: "surface-hover",
            onPress: () => env.Timeline.ScrollToMessage(props.sessionId, prompt.messageId, { highlight: true }),
        }, [text, ui.icon("arrow-up-right", { size: 14, color: "text-muted" })]) : text;
        return ui.col({ gap: 6, w: "full" }, [header, grid(env, props, group.items)]);
    }));
}

function render(env, props) {
    const { I18n, state, kinds } = env;
    const cursor = state.cursors[state.cursors.length - 1];
    const res = env.page(props.sessionId, state.filter, cursor, state.turn);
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
                const next = event.value || "all";
                if (state.filter === next) return;
                state.filter = next;
                env.reset();
            },
        }),
        ui.row({ grow: 1 }, []),
        state.turn ? action("media-session", I18n.T("session"), () => {
            state.turn = null;
            env.reset();
        }, false) : action("media-group", I18n.T(state.group ? "grid" : "byTurn"), () => {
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
        if (page.data.length) {
            const items = page.data.map((item) => tile(env, props, item));
            // Keep the page's image order across turn headings, even if the index refreshes while open.
            const images = items.filter((item) => item.image).map((item) => item.file);
            const layout = state.turn || state.group ? grouped : grid;
            body.push(layout(env, { ...props, images }, items));
        } else body.push(caption(I18n.T("empty"), "text-muted"));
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
        ui.col({ key: `media-list-${state.turn ? state.turn.id : "session"}-${state.filter}-${cursor || "first"}`, w: "full", grow: 1, minH: 0, scrollY: true }, [
            ui.col({ w: "full", gap: 12, px: 12, pb: 16 }, body),
        ]),
    ]);
}

module.exports = { render, preview };
