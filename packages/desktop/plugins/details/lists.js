// The Extensions lists (`server-panel.tsx`): the location's MCP servers with their status dots
// and switches, its plugins and its skills, each read from the server when the popover opens,
// and the footer under each: the setup row, the configuration file, Manage MCP servers.

const ui = require("@opencode/ui");
const machine = require("./machine");
const mcp = require("./mcp");

const lists = {};

let Theme = null;

// The theme service, for the status dots.
lists.init = function (theme) {
    Theme = theme;
};

// The three lists, in the card's order.
const ALL = Object.freeze(["mcp", "plugins", "skills"]);

lists.all = function () {
    return ALL;
};

const PATHS = { mcp: "/api/mcp", plugins: "/api/plugin", skills: "/api/skill" };
const ICONS = { mcp: "mcp", plugins: "cube", skills: "graduation-cap" };

// Bounded LRU caches for directory query strings and parsed Extensions lists across workspaces.
const MAX_CACHED_DIRS = 8;
const MAX_LOCATION_CACHE = 32;
const LOCATIONS = {};
const LOCATION_ORDER = [];
const READ_PATHS = { mcp: {}, plugins: {}, skills: {} };

function moveToBack(order, key) {
    const idx = order.indexOf(key);
    if (idx !== -1) {
        order.splice(idx, 1);
    }
    order.push(key);
}

function touchLocation(directory) {
    moveToBack(LOCATION_ORDER, directory);
    while (LOCATION_ORDER.length > MAX_LOCATION_CACHE) {
        const evicted = LOCATION_ORDER.shift();
        if (evicted === directory) {
            LOCATION_ORDER.push(evicted);
            break;
        }
        delete LOCATIONS[evicted];
        for (const s of ALL) {
            delete READ_PATHS[s][evicted];
        }
    }
}

function currentServer(env) {
    return env.Servers && typeof env.Servers.Current === "function" ? env.Servers.Current() || "" : "";
}

function parsedKey(server, path) {
    return `${server}\n${path}`;
}

function dirKey(server, directory) {
    return `${server}\n${directory}`;
}

function touchParsedDir(env, server, directory) {
    const order = env.state.dirOrder || (env.state.dirOrder = []);
    const activeKey = dirKey(server, directory);
    moveToBack(order, activeKey);
    while (order.length > MAX_CACHED_DIRS) {
        const evicted = order.shift();
        if (evicted === activeKey) {
            order.push(evicted);
            break;
        }
        const nl = evicted.indexOf("\n");
        const evServer = nl !== -1 ? evicted.slice(0, nl) : "";
        const evDir = nl !== -1 ? evicted.slice(nl + 1) : evicted;
        const loc = evDir === "" ? "" : (LOCATIONS[evDir] ?? `?location%5Bdirectory%5D=${env.Server.EncodeUri(evDir)}`);
        // Drop only JS parsed state here; `Server.Invalidate` matches by prefix (so `""` would
        // wipe every directory mid-render), and host LRU manages `half.resources`.
        for (const s of ALL) {
            delete env.state.parsed[parsedKey(evServer, PATHS[s] + loc)];
        }
        const stillUsed = order.some((k) => {
            const sep = k.indexOf("\n");
            return (sep !== -1 ? k.slice(sep + 1) : k) === evDir;
        });
        const ms = !stillUsed && env.mcp && env.mcp.states ? env.mcp.states[evDir] : null;
        if (ms && ms.issued === 0 && ms.dialog.status === "closed" && Object.keys(ms.toggles).length === 0) {
            delete env.mcp.states[evDir];
        }
    }
}

// `?location[directory]=…`, or nothing for the server's default location.
lists.location = function (env, directory) {
    if (directory === "") {
        return "";
    }
    let found = LOCATIONS[directory];
    if (found == null) {
        found = `?location%5Bdirectory%5D=${env.Server.EncodeUri(directory)}`;
        LOCATIONS[directory] = found;
    }
    touchLocation(directory);
    return found;
};

function str(v) {
    return typeof v === "string" && v !== "" ? v : null;
}

function entries(json) {
    if (!json || typeof json !== "object") {
        return [];
    }
    if (Array.isArray(json.data)) {
        return json.data;
    }
    if (Array.isArray(json)) {
        return json;
    }
    return [];
}

function parse(service, json) {
    const items = [];
    for (const m of entries(json)) {
        if (!m || typeof m !== "object") {
            continue;
        }
        if (service === "mcp") {
            const name = str(m.name);
            const status = m.status && typeof m.status === "object" ? m.status : {};
            if (name) {
                items.push({
                    name,
                    status: str(status.status),
                    error: str(status.error),
                    integrationID: str(m.integrationID),
                });
            }
        } else if (service === "plugins") {
            const source = m.source && typeof m.source === "object" ? m.source : {};
            if (source.type !== "builtin") {
                const name = str(m.id) || str(source.target) || str(source.path) || str(source.type);
                const state = m.state && typeof m.state === "object" ? m.state : {};
                const status = str(state.status);
                if (name) {
                    items.push({
                        name,
                        status,
                        error: status === "failed" ? str(state.error) : null,
                    });
                }
            }
        } else {
            const name = str(m.name);
            if (name) {
                items.push({ name, path: str(m.path) });
            }
        }
    }
    items.sort((a, b) => {
        const al = a.name.toLowerCase();
        const bl = b.name.toLowerCase();
        return al < bl ? -1 : al > bl ? 1 : 0;
    });
    return items;
}

// The error dialog follows its server's status, which changes here and anywhere else: a new
// answer of the list reaches the machine (`server.synced`) once the render is done.
function synced(env, directory, items) {
    const dialog = mcp.state(env.mcp, directory).dialog;
    if (dialog.status !== "open") {
        return;
    }
    const attempt = dialog.attempt;
    let status = null;
    for (const item of items) {
        if (item.name === dialog.name) {
            status = { status: item.status || "pending", error: item.error };
        }
    }
    task.defer(() => {
        mcp.dispatch(env.mcp, directory, { type: "server.synced", attempt, loaded: true, status });
    });
}

// Drops cached reads for `service` at `directory` (or every directory when `directory` is null/empty)
// so open popovers, drawers, and dialogs refresh on live SSE updates
// (`packages/gui-plugins/src/details/server-panel.tsx:787-795`, `packages/client/src/solid/data.ts:1539, 1602-1606`).
// Their parsed items stay on show until the new answer lands.
function isOpen(env) {
    return (
        env.Popover.IsOpen("main") ||
        env.mcp.Dialog.IsOpen("mcp-error") ||
        env.Layout.PanelState("main") === "visible" ||
        env.Layout.Narrow()
    );
}

lists.invalidate = function (env, service, directory) {
    const prefix = PATHS[service];
    if (prefix == null) {
        return;
    }
    const target = directory != null && directory !== "" ? prefix + lists.location(env, directory) : prefix;
    env.Server.Invalidate(target);
    let touched = false;
    for (const key of Object.keys(env.state.parsed)) {
        const nl = key.indexOf("\n");
        const path = nl !== -1 ? key.slice(nl + 1) : key;
        if (target === prefix ? path.startsWith(prefix) : path === target) {
            touched = true;
            break;
        }
    }
    if (touched && isOpen(env)) {
        env.redraw();
    }
};

// `service`'s list for directory `directory`, as read for this open.
lists.read = function (env, service, directory) {
    const paths = READ_PATHS[service];
    let path = paths[directory];
    if (path == null) {
        path = PATHS[service] + lists.location(env, directory);
        paths[directory] = path;
    } else if (directory !== "") {
        touchLocation(directory);
    }
    const server = currentServer(env);
    const key = parsedKey(server, path);
    const res = env.Server.Resource(path, env.state.opens);
    const cached = env.state.parsed[key];
    if (res.status === "error") {
        delete env.state.parsed[key];
        return [{ kind: "failed" }, res.generation];
    }
    if (res.status === "loading" && res.generation === 0) {
        // `Server.Invalidate` or host LRU eviction dropped the read: keep showing cached rows
        // for this server until the fresh answer lands rather than blinking to "Loading".
        if (cached) {
            touchParsedDir(env, server, directory);
            return [{ kind: "ready", items: cached.items }, cached.generation];
        }
        return [{ kind: "loading" }, 0];
    }
    if (cached && cached.generation === res.generation) {
        touchParsedDir(env, server, directory);
        return [{ kind: "ready", items: cached.items }, res.generation];
    }
    const items = parse(service, res.json);
    env.state.parsed[key] = { generation: res.generation, items };
    touchParsedDir(env, server, directory);
    if (service === "mcp") {
        synced(env, directory, items);
    }
    return [{ kind: "ready", items }, res.generation];
};

// `/api/mcp`'s servers, for the MCP controller.
lists.servers = function (json) {
    return parse("mcp", json);
};

lists.icon = function (service) {
    return ICONS[service];
};

// Whether any item of a ready list failed, and how many items it has.
lists.summary = function (load) {
    if (load.kind !== "ready") {
        return [false, 0];
    }
    for (const item of load.items) {
        if (item.status === "failed") {
            return [true, load.items.length];
        }
    }
    return [false, load.items.length];
};

const FONT = { size: 13, weight: "regular", lineHeight: 16 };

// A row's words; `name` (a server's, a plugin's, a skill's) reads in its own direction, as
// `TruncatedText` does.
// Props every use shares, frozen: the host decodes a frozen object once and copies the node.
const LABELS = {};
const ICON = Object.freeze({ size: 16, color: "icon-weak" });
const ITEM_NAME = Object.freeze({ gap: 8, align: "center", grow: 1, shrink: true, minW: 0 });
const ITEM_END = Object.freeze({ ml: 8, gap: 8, align: "center" });
const DOT_BOX = Object.freeze({ w: 16, h: 16, center: true });
const RULE = Object.freeze({ w: "full", mx: -2, my: 2 });
const RULE_LINE = Object.freeze({ w: "full", h: 1, fill: "border-weak" });
// A list's rows, by kind: frozen, each row's key, top margin and handler laid over.
const MCP_ROW = Object.freeze({
    w: "full",
    minH: 28,
    pl: 12,
    pr: 6,
    py: 4,
    gap: 8,
    align: "center",
    radius: 4,
    hoverTransition: "instant",
});
const MCP_ROW_COMPACT = Object.freeze({
    w: "full",
    minH: 44,
    pl: 12,
    pr: 6,
    py: 8,
    gap: 8,
    align: "center",
    radius: 4,
    hoverTransition: "instant",
});
const PLUGIN_ROW = Object.freeze({
    w: "full",
    minH: 28,
    pl: 12,
    pr: 12,
    py: 4,
    gap: 8,
    align: "center",
    radius: 4,
});
const SKILL_ROW = Object.freeze({
    role: "button",
    w: "full",
    minH: 28,
    pl: 12,
    pr: 12,
    py: 4,
    gap: 8,
    align: "center",
    radius: 4,
    hover: "surface-hover",
    hoverTransition: "instant",
});
const LIST = Object.freeze({ w: "full", px: 2, shrink: true, minH: 0, scrollY: true });
const PANE = Object.freeze({ role: "group", w: "full", maxH: 360 });
const FOOTER_STACKED = Object.freeze({ w: "full", pt: 6, px: 2 });
const FOOTER_DRAWER = Object.freeze({ w: "full", pt: 6 });
const STACK_HEADER = Object.freeze({ w: "full", minH: 32, pl: 12, pr: 12, py: 4, gap: 8, align: "center" });
const STACK_TITLE = Object.freeze({
    size: 13,
    weight: "medium",
    lineHeight: 16,
    color: "text-chrome",
    grow: 1,
    shrink: true,
    minW: 0,
});
const STACK_COUNT = Object.freeze({
    size: 11,
    weight: "regular",
    lineHeight: 16,
    color: "text-faint",
    noWrap: true,
});

function label(words, color, name) {
    const ink = color || "text-chrome";
    const namedKey = name === true ? "1" : "0";
    let byInk = LABELS[ink];
    if (byInk == null) {
        byInk = {};
        LABELS[ink] = byInk;
    }
    let props = byInk[namedKey];
    if (props == null) {
        props = Object.freeze({
            size: FONT.size,
            weight: FONT.weight,
            lineHeight: FONT.lineHeight,
            color: ink,
            truncate: true,
            shrink: true,
            minW: 0,
            dir: name ? "auto" : null,
        });
        byInk[namedKey] = props;
    }
    return ui.text(words, props);
}

// `.session-service-dot`'s colour: Desktop's v1 `--icon-success-base`, `--icon-critical-base` and
// `--icon-warning-base` on the default theme (the app's `widgets::status_dot`), a chosen theme's
// state colours, else `icon-faint`.
// The theme as a list's rows draw with it, read once per list (`body`).
let look = { v1: false, dark: false, key: "" };

function readLook() {
    const id = Theme.Current().id;
    const dark = Theme.IsDark();
    look = { v1: id === "oc-2", dark, key: `${id}:${dark}` };
}

function inkOf(status) {
    const v1 = look.v1;
    const dark = look.dark;
    if (status === "connected" || status === "active") {
        return v1 ? ui.hex(dark ? "#089b00" : "#0abe00") : "status-success";
    } else if (status === "failed") {
        return v1 ? ui.hex(dark ? "#cb321c" : "#fa3012") : "status-danger";
    } else if (status === "needs_auth") {
        return v1 ? ui.hex(dark ? "#fbb73c" : "#ebb76e") : "status-warning";
    }
    return "icon-weaker";
}

const DOT = Object.freeze({ w: 6, h: 6, radius: 3 });
const RING = Object.freeze({ w: 6, h: 6, radius: 3, borderWidth: 1 });

// A 6 dot: filled, or a hollow ring for a disabled server, its error on hover.
function dot(status, err) {
    const ink = inkOf(status);
    if (status === "disabled") {
        return ui.box(RING, { border: ink, help: err });
    }
    return ui.box(DOT, { fill: ink, help: err });
}

// A menu row's style, by height: frozen, made once.
const CONFIG_ROWS = {};

// `session-service-config`: an icon and a label, as a menu row.
function configRow(key, glyph, words, minH, onPress, disabled) {
    const children = [];
    if (glyph) {
        children.push(ui.icon(glyph, ICON));
    }
    children.push(label(words));
    let style = CONFIG_ROWS[minH];
    if (style == null) {
        style = Object.freeze({
            role: "button",
            w: "full",
            minH,
            px: 12,
            py: 4,
            gap: 8,
            align: "center",
            radius: 4,
            hoverTransition: "instant",
        });
        CONFIG_ROWS[minH] = style;
    }
    return ui.row(
        style,
        {
            key,
            label: words,
            hover: disabled ? null : "surface-hover",
            onPress: disabled ? null : onPress,
        },
        children
    );
}

function message(words) {
    return ui.text(words, {
        size: FONT.size,
        weight: FONT.weight,
        lineHeight: FONT.lineHeight,
        color: "text-faint",
        wrap: true,
        px: 12,
        py: 6,
    });
}

// Steps footer action `key` with `event` and runs what it asks for.
function stepAction(env, key, event, run) {
    const [state, effects] = machine.config(env.state.actions[key] || machine.configIdle, event);
    env.state.actions[key] = state;
    for (const effect of effects) {
        if (effect.type === "run" && run) {
            run(effect.attempt);
        } else if (effect.type === "schedule-reset") {
            const attempt = effect.attempt;
            task.delay(machine.COPIED_FOR, () => {
                stepAction(env, key, { type: "copied.expired", attempt });
            });
        } else if (effect.type === "close-owner") {
            env.Popover.Close();
        } else if (effect.type === "toast-failed") {
            env.Toast.Error(env.I18n.T("requestFailed"), effect.error);
        } else if (effect.type === "toast-timed-out") {
            env.Toast.Error(env.I18n.T("requestFailed"), env.I18n.T("timedOut"));
        }
    }
    env.redraw();
}

// `serviceConfigFile`: the last document listing any of the service's entries, else the last
// setting it, else the first.
function configFile(list, service) {
    const docs = [];
    for (const e of list) {
        const path = e && typeof e === "object" ? e.path : null;
        if (
            e &&
            e.type === "document" &&
            typeof path === "string" &&
            (path.endsWith(".json") || path.endsWith(".jsonc"))
        ) {
            docs.push(e);
        }
    }
    function names(d) {
        const info = d.info && typeof d.info === "object" ? d.info : {};
        if (service === "mcp") {
            const servers = info.mcp && typeof info.mcp === "object" ? info.mcp.servers : null;
            return servers != null && typeof servers === "object" && Object.keys(servers).length > 0;
        }
        const v = info[service];
        return Array.isArray(v) && v.length > 0;
    }
    function sets(d) {
        return d.info && typeof d.info === "object" && d.info[service] != null;
    }
    for (let i = docs.length - 1; i >= 0; i--) {
        if (names(docs[i])) {
            return docs[i].path;
        }
    }
    for (let i = docs.length - 1; i >= 0; i--) {
        if (sets(docs[i])) {
            return docs[i].path;
        }
    }
    return docs[0] ? docs[0].path : null;
}

// `globalConfigDirectory`: the first config root unless it's a project's `.opencode`, else the
// location itself.
function globalDirectory(list, directory) {
    for (const e of list) {
        if (e && typeof e === "object" && e.type === "directory" && typeof e.path === "string") {
            const root = e.path.replace(/[/\\]+$/, "");
            if (root.endsWith(".opencode")) {
                return directory;
            }
            return root;
        }
    }
    return directory;
}

// Reads the location's configuration, then opens (or copies) the file holding `service`, or with
// `setup` starts a draft in the global configuration's folder that sets it up.
function configAction(env, service, directory, setup) {
    const key = `${service}:${setup ? "setup" : "config"}`;
    stepAction(env, key, { type: "activate" }, (attempt) => {
        let settled = false;
        task.delay(machine.CONFIG_TIMEOUT, () => {
            if (!settled) {
                stepAction(env, key, { type: "timed-out", attempt });
            }
        });
        task.spawn(async () => {
            const res = await env.Server.RequestAsync("GET", "/api/config" + lists.location(env, directory));
            settled = true;
            if (!res.ok) {
                stepAction(env, key, { type: "failed", attempt, error: res.error || "" });
                return;
            }
            const list = entries(res.json);
            if (setup) {
                env.Layout.NewDraft(globalDirectory(list, directory), env.I18n.T(`setup.${service}.prompt`));
                stepAction(env, key, { type: "opened", attempt, close: true });
                return;
            }
            const path = configFile(list, service);
            if (!path) {
                stepAction(env, key, {
                    type: "failed",
                    attempt,
                    error: env.I18n.T("configFileMissing"),
                });
                return;
            }
            // A file on this machine opens in a side tab beside the session; a remote one's path is copied.
            if (env.Server.IsLocal()) {
                env.Links.Open({ href: path });
                stepAction(env, key, { type: "opened", attempt, close: true });
                return;
            }
            env.System.CopyText(path);
            stepAction(env, key, { type: "copied", attempt });
        });
    });
}

// `StatusDot` of an MCP row (`.session-mcp-name .session-service-dot`): the 6 dot alone. A failed
// one shows its error on hover, and a press on it, 16 around, opens the full error.
function mcpDot(env, view, item, directory) {
    const failure = item.status === "failed" ? item.error : null;
    if (failure == null) {
        return dot(item.status, null);
    }
    const stale = env.isRouteSettled != null && !env.isRouteSettled();
    return ui.box(
        {
            key: `details-dot-${item.name}`,
            role: "button",
            label: env.I18n.T("mcp.error.actionLabel", { name: item.name }),
            help: failure,
            helpSide: "top",
            w: 16,
            h: 16,
            m: -5,
            center: true,
            onPress: stale
                ? null
                : () => {
                      mcp.dispatch(env.mcp, directory, { type: "error.opened", name: item.name, error: failure });
                  },
        },
        [dot(item.status, null)]
    );
}

// `.session-mcp-sign-in`: a quiet small ghost-muted button in the switch's place, 20 tall, 5 in
// and 5 out at the end, 11 on 16 at 440, tracking 0.05; Signing in while its toggle runs.
function signInButton(env, item, busy, pending, onPress) {
    const words = env.I18n.T(busy ? "mcp.signingIn" : "mcp.signIn");
    return ui.row(
        {
            key: `details-sign-in-${item.name}`,
            role: "button",
            label: env.I18n.T("mcp.signIn.open", { name: item.name }),
            h: 20,
            px: 5,
            mr: -5,
            center: true,
            radius: 4,
            opacity: pending ? 0.5 : null,
            hover: pending ? null : "surface-hover",
            press: pending ? null : "surface-press",
            hoverTransition: "instant",
            onPress: pending ? null : onPress,
        },
        [
            ui.text(words, {
                size: 11,
                weight: "regular",
                lineHeight: 16,
                tracking: 0.05,
                color: "text-muted",
                noWrap: true,
            }),
        ]
    );
}

// `session-mcp-row`: its status dot and name, then its switch, or Sign in for a server that needs
// one. A press follows the row: a failed server opens its error, any other turns over.
function mcpRow(env, view, item, directory, key, mt, compact) {
    const state = mcp.state(env.mcp, directory);
    const [busy, pending] = machine.mcpRow(state, item.name, item.status);
    const stale = env.isRouteSettled != null && !env.isRouteSettled();
    const blocked = pending || stale;
    const disabled = item.status === "disabled";
    const failure = item.status === "failed" ? item.error : null;
    function change(enabled) {
        if (env.isRouteSettled != null && !env.isRouteSettled()) {
            return;
        }
        mcp.dispatch(env.mcp, directory, {
            type: "toggle.requested",
            name: item.name,
            enabled,
            status: item.status,
        });
    }
    const follow = () => {
        if (env.isRouteSettled != null && !env.isRouteSettled()) {
            return;
        }
        if (failure) {
            mcp.dispatch(env.mcp, directory, { type: "error.opened", name: item.name, error: failure });
            return;
        }
        change(item.status === "needs_auth" || disabled);
    };
    // Below 640 points every MCP row stands 44 tall, 8 in above and below.
    const props = { key, mt, hover: blocked ? null : "surface-hover", onPress: blocked ? null : follow };
    const trailing =
        item.status === "needs_auth" && item.integrationID
            ? signInButton(env, item, busy, blocked, follow)
            : // `ui.switch` keeps a settings row's 4 around it; here the 16 switch sits 6 from the
              // row's top, bottom and end (`.session-mcp-row`).
              ui.box({ m: -4, opacity: blocked ? 0.5 : null }, [
                  ui.switch({
                      key: `details-switch-${item.name}`,
                      checked: !disabled,
                      disabled: blocked,
                      onChange: (event) => {
                          change(event.checked === true);
                      },
                  }),
              ]);
    return ui.row(compact ? MCP_ROW_COMPACT : MCP_ROW, props, [
        ui.row(ITEM_NAME, [
            mcpDot(env, view, item, directory),
            label(item.name, disabled ? "text-muted" : null, true),
        ]),
        ui.row(ITEM_END, [trailing]),
    ]);
}

function itemRow(env, view, service, item, directory, placement, first) {
    const key = `details-item-${item.name}`;
    const mt = first ? null : 2;
    if (service === "mcp") {
        return mcpRow(env, view, item, directory, key, mt, placement.kind === "drawer" && placement.compact);
    }
    const name = label(item.name, item.status === "disabled" ? "text-muted" : null, true);
    if (service === "plugins") {
        const children = [];
        if (item.status) {
            children.push(ui.box(DOT_BOX, [dot(item.status, item.error)]));
        }
        children.push(name);
        return ui.row(PLUGIN_ROW, { key, mt }, children);
    }
    return ui.row(
        SKILL_ROW,
        {
            key,
            mt,
            // A skill opens its SKILL.md in a side tab; the popover closes as it does.
            onPress: () => {
                if (env.isRouteSettled != null && !env.isRouteSettled()) {
                    return;
                }
                if (item.path) {
                    env.Links.Open({ href: item.path });
                }
                if (placement.kind !== "drawer") {
                    env.Popover.Close();
                }
            },
        },
        [ui.icon("file-document", ICON), name]
    );
}

// Under the list (`session-service-footer`): a rule, then (when empty, or for skills) the setup
// row, the configuration file, and MCP's Manage MCP servers; 6 under the list, and 2 in from
// the flyout's edges as the list is (the drawer's card already insets it).
function footer(env, view, service, empty, directory, placement) {
    const minH = 28;
    const stale = env.isRouteSettled != null && !env.isRouteSettled();
    const rows = [ui.col(RULE, [ui.box(RULE_LINE)])];
    if (empty || service === "skills") {
        const key = `${service}:setup`;
        const state = env.state.actions[key];
        rows.push(
            configRow(
                `details-setup-${service}`,
                "plus",
                env.I18n.T(`setup.${service}`),
                minH,
                () => {
                    configAction(env, service, directory, true);
                },
                stale || (state != null && state.status === "opening")
            )
        );
    }
    const isLocal = env.Server.IsLocal();
    const config = env.state.actions[`${service}:config`];
    const copied = config != null && config.status === "copied";
    const glyph = isLocal ? "settings-gear" : copied ? "check" : "outline-copy";
    const words = env.I18n.T(isLocal ? "configure" : "copyConfigPath");
    const row = configRow(
        `details-config-${service}`,
        glyph,
        words,
        minH,
        () => {
            configAction(env, service, directory, false);
        },
        stale || (config != null && config.status === "opening")
    );
    rows.push(
        isLocal
            ? row
            : ui.box(
                  { w: "full", help: env.I18n.T(copied ? "copied" : "copy"), helpSide: "top" },
                  [row]
              )
    );
    if (service === "mcp" && !empty) {
        rows.push(
            configRow(
                "details-manage-mcp",
                "mcp",
                env.I18n.T("mcp.manage"),
                minH,
                () => {
                    env.Popover.Close();
                    env.Commands.Run("mcp.toggle");
                }
            )
        );
    }
    return ui.col(
        placement.kind === "drawer" ? FOOTER_DRAWER : FOOTER_STACKED,
        { key: `details-footer-${service}` },
        rows
    );
}

// A list's body (`ServiceBody`): Loading, Request failed with Retry, the empty state, or its rows.
function body(env, view, service, load, directory, placement) {
    if (load.kind === "loading") {
        return [message(env.I18n.T("loading"))];
    } else if (load.kind === "failed") {
        // `session-service-message` holds the words and the Retry row (`session-summary-row`, 36
        // clear at its end on the drawer's card).
        return [
            ui.col({ key: "details-failed", role: "alert", w: "full", px: 12, py: 6 }, [
                ui.text(env.I18n.T("requestFailed"), {
                    size: FONT.size,
                    weight: FONT.weight,
                    lineHeight: FONT.lineHeight,
                    color: "text-faint",
                    wrap: true,
                }),
                ui.row(
                    {
                        key: "details-retry",
                        role: "button",
                        label: env.I18n.T("retry"),
                        w: "full",
                        minH: 28,
                        pl: 12,
                        pr: placement.kind === "drawer" ? 36 : 12,
                        py: 4,
                        align: "center",
                        radius: 4,
                        hover: "surface-hover",
                        hoverTransition: "instant",
                        onPress: () => {
                            env.Server.Invalidate("/api/");
                            env.redraw();
                        },
                    },
                    [label(env.I18n.T("retry"))]
                ),
            ]),
        ];
    } else if (load.items.length === 0) {
        return [
            ui.col({ w: "full" }, [
                ui.text(env.I18n.T(`${service}.empty`), {
                    size: FONT.size,
                    weight: FONT.weight,
                    lineHeight: FONT.lineHeight,
                    color: "text-faint",
                    wrap: true,
                    px: 12,
                    py: 8,
                }),
            ]),
        ];
    }
    // Each row is built again only when what it shows changes.
    readLook();
    const state = service === "mcp" ? mcp.state(env.mcp, directory) : null;
    const compact = placement.kind === "drawer" && placement.compact;
    const locale = env.I18n.Locale().id;
    return ui.each(
        load.items,
        (item) => `details-item-${item.name}`,
        (item, i) => {
            let busy = false;
            let pending = false;
            if (state) {
                [busy, pending] = machine.mcpRow(state, item.name, item.status);
            }
            return `${service}:${placement.kind}:${compact}:${directory}:${item.status}:${item.error}:${item.path}:${item.integrationID}:${busy}:${pending}:${i === 0}:${look.key}:${locale}`;
        },
        (item, i) => itemRow(env, view, service, item, directory, placement, i === 0)
    );
}

// The stacked content popover's body: its heading with the item count, the rows and the footer.
lists.stacked = function (env, view, service, directory) {
    const placement = { kind: "stacked" };
    const [load] = lists.read(env, service, directory);
    const header = [ui.icon(lists.icon(service), ICON), ui.text(env.I18n.T(service), STACK_TITLE)];
    if (load.kind === "ready") {
        header.push(ui.text(String(load.items.length), STACK_COUNT));
    }
    const children = [
        ui.row(STACK_HEADER, { key: `details-stacked-header-${service}` }, header),
        ui.col(PANE, { key: `details-stacked-pane-${service}`, label: env.I18n.T(service) }, [
            ui.col(LIST, body(env, view, service, load, directory, placement)),
        ]),
    ];
    if (load.kind === "ready") {
        children.push(footer(env, view, service, load.items.length === 0, directory, placement));
    }
    return ui.col({ key: `details-stacked-${service}`, w: "full", gap: 2 }, children);
};

// A list as the narrow window's More drawer shows it in its own view (`session-summary-card
// session-service-drawer`): one card, its rows and footer straight on it, 2 between rows and 2
// more above each row after the first.
lists.drawer = function (env, view, service, directory, compact, dark) {
    const placement = { kind: "drawer", compact };
    const [load] = lists.read(env, service, directory);
    const children = [...body(env, view, service, load, directory, placement)];
    if (load.kind === "ready") {
        children.push(footer(env, view, service, load.items.length === 0, directory, placement));
    }
    return ui.col(
        {
            key: `details-drawer-${service}`,
            role: "group",
            label: env.I18n.T(service),
            w: "full",
            pad: 2,
            gap: 2,
            radius: 6,
            fill: dark ? "surface-1" : "bg-base",
            shadow: "raised",
        },
        children
    );
};

module.exports = lists;
