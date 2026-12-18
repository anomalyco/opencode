// Desktop's built-in Session details plugin (`packages/gui-plugins/src/details`): the popover
// opened from the native session header button (order 20) or `mod+shift+y`, with the server's
// Extensions: its MCP servers (each with its status, its switch
// or Sign in, and its error), its plugins and its skills, each list beside its row; the MCP
// error and sign-in dialogs; and in a narrow window the same card as More > Session details,
// each row opening its list as a view of the drawer. Offered for sessions of a project only.

const plugin = require("@opencode/plugin");
const ui = require("@opencode/ui");
const SERVICE_PATHS = Object.freeze({ mcp: "/api/mcp", plugins: "/api/plugin", skills: "/api/skill" });
let _lists = null;
let _mcp = null;
let _machine = null;
let _automations = null;
function getMcp() {
    return _mcp || (_mcp = require("./mcp.js"));
}
function getMachine() {
    return _machine || (_machine = require("./machine.js"));
}
function getAutomations() {
    return _automations || (_automations = require("./automations.js"));
}

// What the app's session header keeps at its end for its popovers to hang from (Desktop's
// `Popover.Anchor`, 12 from the end, 10 down, 28 tall).
const ANCHOR = "session-header-anchor";

// The card's heading text; frozen, so the host decodes it once.
const HEADING = Object.freeze({
    size: 13,
    weight: "regular",
    lineHeight: 16,
    color: "text-faint",
    truncate: true,
    shrink: true,
    dir: "auto",
});
const HEADING_ROW = Object.freeze({ w: "full", minH: 28, pl: 12, pr: 36, py: 4, align: "center" });
const HEADING_ROW_MOBILE = Object.freeze({ w: "full", minH: 44, pl: 12, pr: 36, py: 4, align: "center" });
const POPOVER = Object.freeze({ key: "session-summary-popover" });
const ROWS = Object.freeze({ key: "session-summary-rows", w: "full", gap: 2 });
const FLYOUT = Object.freeze({
    key: "details-flyout",
    w: 280,
    py: 2,
    radius: 6,
    fill: "surface-1",
    shadow: "floating",
});

module.exports = plugin.defineWindow((ctx) => {
    const I18n = ctx.GetService("I18n");
    const Sessions = ctx.GetService("Sessions");
    const Servers = ctx.GetService("Servers");
    const Server = ctx.GetService("Server");
    const Popover = ctx.GetService("Popover");
    const Commands = ctx.GetService("Commands");
    const Theme = ctx.GetService("Theme");
    const Layout = ctx.GetService("Layout");
    const Dialog = ctx.GetService("Dialog");
    const System = ctx.GetService("System");
    const Toast = ctx.GetService("Toast");
    function getLists() {
        if (_lists === null) {
            _lists = require("./lists.js");
            _lists.init(Theme);
            // `lists.js` eagerly requires `./mcp`, so populating `_mcp` here costs nothing and
            // keeps `editor.*` and `onDismiss` handlers in sync with sign-ins started from lists.
            _mcp = _mcp || require("./mcp.js");
        }
        return _lists;
    }
    const changed = ctx.CreateSignal();
    const editor = ctx.CreateEditor();
    const state = { opens: 0, parsed: {}, dirOrder: [], actions: {} };
    let routeState = null;
    let routeTimer = null;
    let disposed = false;

    function redraw() {
        if (!disposed) {
            changed.Fire();
        }
    }

    function cancelRouteTimer() {
        if (routeTimer != null) {
            task.cancel(routeTimer);
            routeTimer = null;
        }
    }

    ctx.Disposing.Connect(() => {
        disposed = true;
        cancelRouteTimer();
    });

    function isSurfaceOpen() {
        return (
            Popover.IsOpen("main") ||
            Popover.IsOpen("list") ||
            Layout.PanelState("main") === "visible" ||
            Layout.Narrow()
        );
    }

    function isRouteSettled() {
        return routeState === null || routeState.pace.kind !== "debouncing";
    }

    function clearRouteIfActive() {
        if (
            routeState !== null &&
            (routeState.pace.kind !== "idle" ||
                routeState.server !== null ||
                routeState.target !== null ||
                routeState.shown !== null)
        ) {
            dispatchRoute({ type: "route.clear" });
        }
    }

    function dispatchRoute(event) {
        if (disposed) {
            return;
        }
        const m = getMachine();
        if (routeState === null) {
            routeState = m.routeInitial();
        }
        const [nextState, effects] = m.route(routeState, event);
        routeState = nextState;
        for (const effect of effects) {
            if (effect.type === "schedule-route") {
                cancelRouteTimer();
                const token = effect.token;
                routeTimer = task.delay(effect.delay, () => {
                    routeTimer = null;
                    if (!isSurfaceOpen()) {
                        clearRouteIfActive();
                        return;
                    }
                    dispatchRoute({ type: "route.due", token });
                });
            } else if (effect.type === "cancel-route") {
                cancelRouteTimer();
            } else if (effect.type === "redraw") {
                redraw();
            }
        }
    }

    function resolveDirectory(directory) {
        dispatchRoute({ type: "route.seen", server: Servers.Current() || "", directory });
        return routeState != null && routeState.shown != null ? routeState.shown : directory;
    }
    let env = null;
    const mcpEnv = {
        Server,
        System,
        Dialog,
        I18n,
        Toast,
        editor,
        states: {},
        signIn: { current: null },
        location: (directory) => getLists().location(env, directory),
        servers: (json) => getLists().servers(json),
        // Every location's `/api/mcp`, keeping what the lists show until it reads again.
        invalidate: () => getLists().invalidate(env, "mcp", null),
        isRouteSettled,
        redraw,
    };
    env = {
        Server,
        Servers,
        I18n,
        Popover,
        Layout,
        Links: ctx.GetService("Links"),
        Commands,
        System,
        Toast,
        state,
        mcp: mcpEnv,
        isRouteSettled,
        redraw,
    };

    editor.Changed.Connect((text) => {
        if (_mcp !== null || _lists !== null) {
            getMcp().signInStep(mcpEnv, { type: "paste.changed", value: text });
        }
    });
    editor.Submitted.Connect(() => {
        if (_mcp !== null || _lists !== null) {
            getMcp().signInStep(mcpEnv, { type: "paste.submitted" });
        }
    });

    function eventDirectory(event) {
        if (event && typeof event.directory === "string" && event.directory !== "") {
            return event.directory;
        }
        const data = event ? event.data : null;
        if (data && typeof data === "object") {
            const loc = data.eventLocation;
            if (loc && typeof loc === "object" && typeof loc.directory === "string" && loc.directory !== "") {
                return loc.directory;
            }
        }
        return null;
    }

    // Keep open Extensions lists in sync with live server events
    // (`packages/gui-plugins/src/details/server-panel.tsx:787-795`,
    // `packages/client/src/solid/data.ts:1539, 1602-1606`).
    function invalidateService(service, directory) {
        if (_lists !== null) {
            _lists.invalidate(env, service, directory);
            return;
        }
        const prefix = SERVICE_PATHS[service];
        if (prefix != null) {
            const target =
                directory != null && directory !== ""
                    ? `${prefix}?location%5Bdirectory%5D=${Server.EncodeUri(directory)}`
                    : prefix;
            Server.Invalidate(target);
        }
    }
    Server.OnEvent("plugin.updated").Connect((event) => {
        invalidateService("plugins", eventDirectory(event));
    });
    Server.OnEvent("skill.updated").Connect((event) => {
        invalidateService("skills", eventDirectory(event));
    });
    Server.OnEvent("mcp.status.changed").Connect((event) => {
        invalidateService("mcp", eventDirectory(event));
    });

    // Desktop's `DetailsHeader`: only a session of a project has the details.
    function ofProject(session) {
        return session != null && session.projectId != null;
    }

    // Each open reads the lists afresh, and a copied path's mark goes with the popover.
    function toggle() {
        if (!Popover.IsOpen("main")) {
            clearRouteIfActive();
            state.opens += 1;
            for (const [key, action] of Object.entries(state.actions)) {
                if (action.status === "copied") {
                    state.actions[key] = { status: "idle", issued: action.attempt };
                }
            }
            redraw();
        } else {
            clearRouteIfActive();
        }
        Popover.Toggle({
            id: "main",
            anchorKey: ANCHOR,
            triggerKey: "details-trigger",
            side: "bottom",
            align: "end",
            gap: 8,
        });
    }

    // The card's heading: Extensions, or the server's name when the app lists more than one.
    function heading() {
        const all = Servers.List();
        if (all.length < 2) {
            return I18n.T("server");
        }
        const current = Servers.Current();
        for (const s of all) {
            if (s.key === current) {
                return s.name;
            }
        }
        return I18n.T("server");
    }

    // A narrow window's rows are 44 tall, the heading's too (`max-width: 767px`).
    function headingRow(mobile) {
        return ui.row(mobile ? HEADING_ROW_MOBILE : HEADING_ROW, [ui.text(heading(), HEADING)]);
    }

    // Present while the routed session belongs to a project, as Desktop's popover owns it.
    ctx.AddCommand({
        id: "toggle",
        title: I18n.T("command.toggle"),
        group: I18n.T("category.view"),
        section: "session",
        bind: "mod+shift+y",
        keywords: "view details extensions mcp plugins skills",
        requiresSession: true,
        enabled: () => ofProject(Sessions.Routed()),
        run: () => {
            toggle();
            return null;
        },
    });

    // The popover: the Extensions card. Each row shows its list beside the card (`list`).
    ctx.AddPopover({
        id: "main",
        title: I18n.T("title"),
        render: (_view, _props) => {
            const session = Sessions.Routed();
            if (session == null) {
                clearRouteIfActive();
                return null;
            }
            const directory = resolveDirectory(session.directory);
            const lists = getLists();
            const rows = [];
            for (const service of lists.all()) {
                const [load] = lists.read(env, service, directory);
                const [failed, count] = lists.summary(load);
                rows.push(
                    ui.flyoutRow({
                        key: `details-${service}`,
                        text: I18n.T(service),
                        icon: lists.icon(service),
                        detail: count > 0 ? String(count) : null,
                        alert: failed,
                        popover: "list",
                        props: { service },
                        side: "left",
                    })
                );
            }
            // The session's automations, after the server's lists; hidden while it has none.
            const scheduled = getAutomations().read(env, session.id);
            if (scheduled.length > 0) {
                rows.push(
                    ui.flyoutRow({
                        key: "details-automations",
                        text: I18n.T("automations"),
                        icon: "clock",
                        detail: String(scheduled.length),
                        popover: "list",
                        props: { service: "automations" },
                        side: "left",
                    })
                );
            }
            return ui.col(POPOVER, [
                ui.col(
                    {
                        key: "session-summary-card",
                        role: "group",
                        label: I18n.T("title"),
                        w: 280,
                        pad: 2,
                        gap: 2,
                        radius: 6,
                        fill: "surface-1",
                        shadow: "floating",
                    },
                    [headingRow(false), ui.col(ROWS, rows)]
                ),
            ]);
        },
    });

    // A row's list, beside the card (`session-service-flyout`).
    ctx.AddPopover({
        id: "list",
        render: (view, props) => {
            const session = Sessions.Routed();
            const data = props.data;
            if (session == null || data == null) {
                if (session == null) {
                    clearRouteIfActive();
                }
                return null;
            }
            const service = data.service;
            if (service === "automations") {
                return ui.col(FLYOUT, [getAutomations().pane(env, session.id)]);
            }
            const directory = resolveDirectory(session.directory);
            return ui.col(FLYOUT, [getLists().pane(env, view, service, directory)]);
        },
    });

    // `McpErrorDialog`: a failed server's error, following its status in the server's list.
    ctx.AddDialog({
        id: "mcp-error",
        title: I18n.T("mcp.error.status"),
        render: (view, props) => {
            const data = props.data;
            if (!data || typeof data !== "object") {
                return null;
            }
            const [load] = getLists().read(env, "mcp", data.directory);
            let status = null;
            if (load.kind === "ready") {
                for (const item of load.items) {
                    if (item.name === data.name) {
                        status = { status: item.status, error: item.error };
                    }
                }
            }
            return getMcp().renderError(mcpEnv, view, data, status);
        },
        onDismiss: () => {
            if (_mcp === null && _lists === null) {
                return;
            }
            const mcp = getMcp();
            for (const [directory, s] of Object.entries(mcpEnv.states)) {
                if (s.dialog.status === "open") {
                    mcp.dispatch(mcpEnv, directory, { type: "error.dismissed", attempt: s.dialog.attempt });
                }
            }
        },
    });

    // `McpSignInDialog`: waits for the browser's sign-in, or takes its redirect URL.
    ctx.AddDialog({
        id: "mcp-sign-in",
        render: (view, _props) => getMcp().renderSignIn(mcpEnv, view),
        onDismiss: () => {
            if (_mcp !== null || _lists !== null) {
                getMcp().signInDismissed(mcpEnv);
            }
        },
    });

    // The narrow window's details drawer: the card full width, each row opening its list as a view
    // of the drawer (`useDrawer().open`), for sessions of a project (subagents included).
    ctx.AddPanel({
        id: "main",
        title: I18n.T("title"),
        icon: "info",
        launcher: false,
        mobile: { title: I18n.T("title"), order: 50, kind: "drawer", icon: "info" },
        enabled: (sessionId) => ofProject(Sessions.Get(sessionId)),
        list: () => [],
        render: (view, props) => {
            const session = Sessions.Get(props.sessionId);
            if (session == null || !ofProject(session)) {
                clearRouteIfActive();
                return null;
            }
            const lists = getLists();
            const dark = Theme.IsDark();
            const nested = props.drawer;
            if (nested && nested.service === "automations") {
                return getAutomations().drawer(env, session.id, dark);
            }
            if (nested && typeof nested.service === "string") {
                const directory = resolveDirectory(session.directory);
                // `max-width: 639px`: an MCP row stands 44 tall (the window is 2 wider than the pane).
                return lists.drawer(env, view, nested.service, directory, props.width + 2 < 640, dark);
            }
            const rows = [];
            const services = [...lists.all()];
            if (getAutomations().read(env, session.id).length > 0) {
                services.push("automations");
            }
            for (const service of services) {
                rows.push(
                    ui.row(
                        {
                            key: `details-drawer-${service}`,
                            role: "button",
                            label: I18n.T(service),
                            w: "full",
                            minH: 44,
                            pl: 12,
                            pr: 8,
                            py: 4,
                            gap: 8,
                            align: "center",
                            radius: 4,
                            hover: "surface-hover",
                            hoverTransition: "instant",
                            onPress: () => {
                                clearRouteIfActive();
                                state.opens += 1;
                                redraw();
                                Layout.OpenDrawerView(I18n.T(service), { service });
                            },
                        },
                        [
                            ui.icon(service === "automations" ? "clock" : lists.icon(service), { size: 16, color: "icon-weak" }),
                            ui.text(I18n.T(service), {
                                size: 13,
                                weight: "regular",
                                lineHeight: 16,
                                color: "text-chrome",
                                truncate: true,
                                grow: 1,
                                shrink: true,
                                minW: 0,
                            }),
                            ui.icon("chevron-right", { size: 16, color: "icon-weak", ml: 4 }),
                        ]
                    )
                );
            }
            return ui.col({ key: "session-summary-panel", w: "full", gap: 8 }, [
                ui.col(
                    {
                        key: "session-summary-card",
                        w: "full",
                        pad: 2,
                        gap: 2,
                        radius: 6,
                        fill: dark ? "surface-1" : "bg-base",
                        shadow: "raised",
                    },
                    [headingRow(true), ui.col(ROWS, rows)]
                ),
            ]);
        },
    });
});
