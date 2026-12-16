// Site information under the address field's site button matching upstream
// `packages/gui-plugins/src/browser/panel.tsx` `SiteInformation` (`live-browser-site-info-dark.png`)
// and `site-machine.ts`: two views in one popover — status-first connection info + "Site settings"
// entry, then detailed cookies/cache/permissions/agent/network controls with Back navigation.

const ui = require("@opencode/ui");
const address = require("./address");
const hostDisplay = require("./host_display");

const site = {};

// A read that hasn't answered by then fails, so the popover offers a retry.
site.LOAD_TIMEOUT = 5;
// A clear and the page's reload after it; past this the clear counts as failed.
site.CLEAR_TIMEOUT = 35;

const INITIAL = { status: "closed", attempt: 0, detailed: false };
site.initial = INITIAL;

function load(attempt, detailed) {
    return [{ status: "loading", attempt, detailed }, [{ type: "load", attempt }]];
}

function withDetails(state, detailed) {
    if (state.status === "ready") {
        return { status: "ready", attempt: state.attempt, cookies: state.cookies, detailed };
    }
    return { status: state.status, attempt: state.attempt, detailed };
}

// A clear that settled reads the count again; a failure also tells the user.
function cleared(state, attempt, effects) {
    if (state.status !== "clearing" || attempt !== state.attempt) {
        return [state, []];
    }
    const [nextState, more] = load(state.attempt + 1, state.detailed);
    return [nextState, [...effects, ...more]];
}

site.step = function (state, event) {
    if (event.type === "opened") {
        if (state.status === "loading" || state.status === "clearing") {
            return [withDetails(state, false), []];
        }
        return load(state.attempt + 1, false);
    } else if (event.type === "closed") {
        return [withDetails(state, false), []];
    } else if (event.type === "details") {
        return [withDetails(state, event.shown), []];
    } else if (event.type === "retry") {
        if (state.status === "failed") {
            return load(state.attempt + 1, state.detailed);
        }
        return [state, []];
    } else if (event.type === "load.succeeded") {
        if (state.status !== "loading" || event.attempt !== state.attempt) {
            return [state, []];
        }
        return [{ status: "ready", attempt: state.attempt, cookies: event.cookies, detailed: state.detailed }, []];
    } else if (event.type === "load.failed") {
        if (state.status !== "loading" || event.attempt !== state.attempt) {
            return [state, []];
        }
        return [{ status: "failed", attempt: state.attempt, detailed: state.detailed }, []];
    } else if (event.type === "clear.clicked") {
        if (state.status !== "ready") {
            return [state, []];
        }
        return [{ status: "clearing", attempt: state.attempt + 1, detailed: state.detailed }, [{ type: "clear", attempt: state.attempt + 1 }]];
    } else if (event.type === "clear-cache.clicked") {
        if (state.status !== "ready") {
            return [state, []];
        }
        return [{ status: "clearing", attempt: state.attempt + 1, detailed: state.detailed }, [{ type: "clear-cache", attempt: state.attempt + 1 }]];
    } else if (event.type === "clear.succeeded") {
        return cleared(state, event.attempt, []);
    } else if (event.type === "clear.failed") {
        return cleared(state, event.attempt, [{ type: "notify-clear-failed" }]);
    } else {
        if (event.phase === "clearing") {
            return cleared(state, event.attempt, [{ type: "notify-clear-failed" }]);
        }
        if (state.status !== "loading" || event.attempt !== state.attempt) {
            return [state, []];
        }
        return [{ status: "failed", attempt: state.attempt, detailed: state.detailed }, []];
    }
};

// How a page reached its content: HTTPS, HTTP on loopback, HTTP elsewhere, workspace file, or preview.
function connection(url) {
    const [scheme, host] = address.parts(url);
    const s = scheme.toLowerCase();
    if (s === "https://") {
        return "secure";
    } else if (s === "file://") {
        return "file";
    } else if (s === "workspace://" || s === "oc-preview://") {
        return "workspace";
    } else if (s === "artifact://") {
        return "artifact";
    } else if (s === "http://") {
        const bracketed = /^\[[^\]]*\]/.exec(host);
        const bare = /^[^:]*/.exec(host);
        const name = (bracketed ? bracketed[0] : null) ?? (bare ? bare[0] : host);
        return address.loopback(name) ? "local" : "insecure";
    }
    return null;
}

site.isWeb = function (url) {
    const kind = connection(url);
    return kind != null && kind !== "file" && kind !== "workspace" && kind !== "artifact";
};

const CONNECTIONS = {
    secure: { icon: "lock", title: "site.secure", description: "site.secure.description" },
    insecure: { icon: "outline-hexagonal-warning", title: "site.insecure", description: "site.insecure.description" },
    local: { icon: "monitor", title: "site.local", description: "site.local.description" },
    file: { icon: "folder", title: "site.file", description: "site.file.description" },
    workspace: { icon: "folder", title: "preview.workspace", description: "site.file.description" },
    artifact: { icon: "folder", title: "preview.artifact", description: "preview.artifact.description" },
};

const BODY = Object.freeze({ size: 13, weight: "regular", lineHeight: 20, tracking: -0.04, color: "text-chrome", wrap: true });
const DETAIL = Object.freeze({ size: 11, weight: "regular", lineHeight: 16, tracking: 0.05, color: "text-muted", wrap: true });

function row(icon, title, detail, action) {
    const lines = [ui.text(title, BODY)];
    if (detail) {
        lines.push(ui.text(detail, DETAIL));
    }
    const items = [
        ui.row({ w: 16, h: 20, center: true }, [ui.icon(icon, { size: 16, color: "icon-weak" })]),
        ui.col({ grow: 1, shrink: true, minW: 0, gap: 2 }, lines),
    ];
    if (action) {
        items.push(ui.col({ h: "full", justify: "center" }, [action]));
    }
    return ui.row({ w: "full", px: 12, py: 4, gap: 8, align: "start" }, items);
}

// Clickable navigation row inset 4 pt (`4 + 8 = 12 pt` left edge, `4 + 4 = 8 pt` concentric corners).
function actionRow(key, icon, title, detail, onPress) {
    const lines = [ui.text(title, BODY)];
    if (detail) {
        lines.push(ui.text(detail, DETAIL));
    }
    return ui.row({ w: "full", px: 4 }, [
        ui.row({
            key,
            role: "button",
            label: title,
            w: "full",
            px: 8,
            py: 4,
            gap: 8,
            radius: 4,
            align: "center",
            hover: "surface-hover",
            press: "surface-press",
            hoverTransition: "instant",
            onPress,
        }, [
            ui.row({ grow: 1, shrink: true, minW: 0, gap: 8, align: "start" }, [
                ui.row({ w: 16, h: 20, center: true }, [ui.icon(icon, { size: 16, color: "icon-weak" })]),
                ui.col({ grow: 1, shrink: true, minW: 0, gap: 2 }, lines),
            ]),
            ui.row({ w: 16, h: 20, center: true }, [ui.icon("outline-chevron-right", { size: 16, color: "icon-weak" })]),
        ]),
    ]);
}

function separator() {
    return ui.col({ w: "full", h: 0.5, my: 2, fill: "border-base" });
}

// Renders the two-view Site information popover (`live-browser-site-info-dark.png`).
site.render = function (env, view, url) {
    const state = env.state();
    let shownHost = hostDisplay.displayHost(url);
    if (shownHost === "") {
        const [, rawHost] = address.parts(url);
        shownHost = rawHost !== "" ? rawHost : url;
    }
    const kind = connection(url);
    const isWeb = site.isWeb(url);

    // View 1: status-first connection overview + "Site settings >" drill-in on all pages (including
    // workspace/preview tabs so Agent and Remote server info stay reachable, matching `panel.tsx:1926-1953`).
    if (!state.detailed) {
        const items = [
            ui.row({ key: "browser-site-host", w: "full", px: 12, py: 4, gap: 8, align: "start" }, [
                ui.row({ w: 16, h: 20, center: true }, [ui.icon("outline-globe", { size: 16, color: "icon-weak" })]),
                ui.text(shownHost, { dir: "ltr", size: 13, weight: "regular", lineHeight: 20, tracking: -0.04, color: "text-chrome", truncate: true, noWrap: true, grow: 1, shrink: true, minW: 0 }),
            ]),
            separator(),
        ];
        const c = kind ? CONNECTIONS[kind] : null;
        if (c) {
            items.push(row(c.icon, env.I18n.T(c.title), env.I18n.T(c.description), null));
        }
        items.push(actionRow("browser-site-settings", "outline-sliders", env.I18n.T("site.settings"), null, () => {
            env.dispatch({ type: "details", shown: true });
        }));
        // Leaving this view from a control in it puts focus on Back (`panel.tsx:1814-1816`).
        // Disable presence crossfade (`enter`/`exit: "none"`) so swapping views never ghosts text.
        return ui.col({
            key: "browser-site-card",
            w: 261,
            py: 4,
            radius: 8,
            fill: "surface-1",
            shadow: "floating",
        }, [ui.frame({ key: "browser-site-overview", enter: "none", exit: "none", w: "full", gap: 2, focusReturn: "browser-site-back" }, items)]);
    }

    // View 2: "Site settings" — Cookies, Saved files (when engine supports cache clear), Permissions, Agent, Network.
    const items = [
        ui.row({ key: "browser-site-details-header", w: "full", px: 12, py: 4, gap: 8, align: "center" }, [
            ui.row({ w: 16, h: 20, center: true }, [
                ui.iconButton({
                    key: "browser-site-back",
                    icon: "outline-arrow-left",
                    variant: "ghost-muted",
                    size: "small",
                    label: env.I18n.T("site.back"),
                    onPress: () => {
                        env.dispatch({ type: "details", shown: false });
                    },
                }),
            ]),
            ui.text(env.I18n.T("site.settings"), BODY, { noWrap: true }),
            ui.text(shownHost, { dir: "ltr", size: 11, weight: "regular", lineHeight: 16, color: "text-muted", truncate: true, noWrap: true, grow: 1, shrink: true, minW: 0, textAlign: "end" }),
        ]),
        separator(),
    ];
    if (isWeb) {
        let detail = null;
        if (state.status === "failed") {
            detail = env.I18n.T("site.cookies.failed");
        } else if (state.status === "ready") {
            detail = env.I18n.T(state.cookies === 1 ? "site.cookies.count.one" : "site.cookies.count.other", { count: state.cookies });
        }
        const failed = state.status === "failed";
        const enabled = state.status === "ready" || failed;
        const clearCookiesBtn = ui.button({
            key: "browser-site-clear",
            text: env.I18n.T(failed ? "common.retry" : "site.cookies.clear"),
            size: "small",
            variant: "neutral",
            disabled: !enabled,
            onPress: enabled ? () => {
                env.dispatch({ type: failed ? "retry" : "clear.clicked" });
            } : undefined,
        });
        items.push(row("outline-cookie", env.I18n.T("site.cookies"), detail, clearCookiesBtn));

        if (env.canClearCache()) {
            const cacheEnabled = state.status === "ready";
            const clearCacheBtn = ui.button({
                key: "browser-site-clear-cache",
                text: env.I18n.T("site.cookies.clear"),
                label: env.I18n.T("site.clearCache"),
                size: "small",
                variant: "neutral",
                disabled: !cacheEnabled,
                onPress: cacheEnabled ? () => {
                    env.dispatch({ type: "clear-cache.clicked" });
                } : undefined,
            });
            items.push(row("file-document", env.I18n.T("site.cache"), env.I18n.T("site.clearCache.description"), clearCacheBtn));
        }

        items.push(actionRow("browser-site-permissions", "outline-eye-slash", env.I18n.T("site.permissions"), env.I18n.T("rune.browser.site.permissions.description"), env.openSettings));
    }
    items.push(row("select-element", env.I18n.T("rune.browser.site.agent"), env.I18n.T("rune.browser.site.agent.description"), null));
    const remote = env.server();
    if (remote && remote !== "") {
        items.push(row("server", env.I18n.T("site.network", { server: remote }), null, null));
    }
    // Leaving this view from a control in it puts focus on the "Site settings" row (`panel.tsx:1814-1816`).
    return ui.col({
        key: "browser-site-card",
        w: 261,
        py: 4,
        radius: 8,
        fill: "surface-1",
        shadow: "floating",
    }, [ui.frame({ key: "browser-site-details", enter: "none", exit: "none", w: "full", gap: 2, focusReturn: "browser-site-settings" }, items)]);
};

module.exports = site;
