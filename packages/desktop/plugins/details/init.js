// Desktop's built-in Session details plugin (`packages/gui-plugins/src/details`): the floating
// content popover opened from the native session header button (order 20) or `mod+shift+y`, with
// the session's server, its changes and branch, its automations, and the server's Extensions
// (MCP, plugins, skills) as buttons. A button stacks that service's content popover underneath
// the main one, with the MCP error and sign-in dialogs; in a narrow window the same information
// is More > Session details, each section opening as a view of the drawer. Offered for sessions
// of a project only.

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

// Text styles the popover reuses; frozen, so the host decodes each once.
const HEADING = Object.freeze({
    size: 13,
    weight: "medium",
    lineHeight: 16,
    color: "text-chrome",
    truncate: true,
    shrink: true,
    minW: 0,
    dir: "auto",
});
const HEADING_ROW_MOBILE = Object.freeze({ w: "full", minH: 44, pl: 12, pr: 36, py: 4, align: "center" });
const POPOVER = Object.freeze({ key: "session-summary-popover", w: 280, gap: 8 });
const ROWS = Object.freeze({ key: "session-summary-rows", w: "full", gap: 2 });
const CARD = Object.freeze({
    key: "session-summary-card",
    role: "group",
    w: 280,
    pad: 2,
    gap: 2,
    radius: 6,
    fill: "surface-1",
    shadow: "floating",
});
const STACKED = Object.freeze({
    key: "session-stacked-popover",
    role: "group",
    w: 280,
    pad: 2,
    gap: 2,
    radius: 6,
    fill: "surface-1",
    shadow: "floating",
    // The stacked card emerges from just under the primary card and slides down into place:
    // in Rune, `slide-down` enters from above rest and `slide-up` exits upward.
    enter: "fade slide-down:8 scale:0.98 spring:0.26:0.06",
    exit: "fade slide-up:6 scale:0.98 spring:0.18",
});
const SERVER_ROW = Object.freeze({ w: "full", minH: 44, pl: 10, pr: 10, py: 6, gap: 8, align: "center" });
const CAPTION = Object.freeze({
    size: 11,
    weight: "regular",
    lineHeight: 14,
    color: "text-faint",
    truncate: true,
    shrink: true,
    minW: 0,
});
const SERVER_NAME = Object.freeze({
    size: 13,
    weight: "medium",
    lineHeight: 16,
    color: "text-strong",
    truncate: true,
    shrink: true,
    minW: 0,
    dir: "auto",
});
const SERVER_LABEL = Object.freeze({
    size: 10,
    weight: "medium",
    lineHeight: 14,
    color: "text-muted",
    noWrap: true,
});
const SECTION_TEXT = Object.freeze({
    size: 11,
    weight: "medium",
    lineHeight: 14,
    tracking: 0.03,
    color: "text-faint",
    truncate: true,
    shrink: true,
});
const SECTION_ROW = Object.freeze({ w: "full", minH: 20, pl: 12, pr: 12, pt: 8, pb: 2, align: "center", gap: 6 });
const DETAIL_ROW = Object.freeze({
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
const QUIET_ROW = Object.freeze({ w: "full", minH: 28, pl: 12, pr: 12, py: 4, gap: 8, align: "center" });
const LABEL = Object.freeze({
    size: 13,
    weight: "regular",
    lineHeight: 16,
    color: "text-chrome",
    truncate: true,
    shrink: true,
    minW: 0,
    dir: "auto",
});
const DETAIL = Object.freeze({
    size: 12,
    weight: "regular",
    lineHeight: 16,
    color: "text-faint",
    noWrap: true,
    shrink: true,
});
const ADDED = Object.freeze({
    size: 12,
    weight: "regular",
    lineHeight: 16,
    color: "status-success",
    noWrap: true,
    shrink: true,
});
const REMOVED = Object.freeze({
    size: 12,
    weight: "regular",
    lineHeight: 16,
    color: "status-danger",
    noWrap: true,
    shrink: true,
});
const BUTTON_LABEL = Object.freeze({
    size: 13,
    weight: "regular",
    lineHeight: 16,
    color: "text-chrome",
    truncate: true,
    shrink: true,
    minW: 0,
});
const BUTTON_COUNT = Object.freeze({
    size: 11,
    weight: "regular",
    lineHeight: 16,
    color: "text-faint",
    noWrap: true,
});
const ICON = Object.freeze({ size: 16, color: "icon-weak", shrink: false });
const CAPABILITY = Object.freeze({
    role: "button",
    w: "full",
    minH: 32,
    pl: 8,
    pr: 8,
    py: 5,
    gap: 8,
    align: "center",
    radius: 5,
    fill: "surface-2",
    border: "border-weak",
    borderWidth: 1,
    hover: "surface-hover",
    press: "surface-press",
    hoverTransition: "instant",
});
const ALERT_DOT = Object.freeze({ w: 6, h: 6, radius: 3, fill: "status-danger", shrink: false });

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
    const Diff = ctx.GetService("Diff");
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
    const state = { opens: 0, parsed: {}, dirOrder: [], actions: {}, stack: getMachine().stackInitial() };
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
        Diff,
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
            state.stack = getMachine().stackInitial();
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

    // Toggles (or switches) the service content popover stacked under the main card.
    function dispatchStack(event) {
        if (disposed) {
            return;
        }
        const [next] = getMachine().stack(state.stack, event);
        state.stack = next;
        redraw();
    }

    // The server this window works with, named at the top of the card.
    function serverDetails() {
        const all = Servers.List();
        const current = Servers.Current();
        let found = null;
        for (const s of all) {
            if (s.key === current) {
                found = s;
                break;
            }
        }
        if (found == null && all.length > 0) {
            found = all.find((s) => s.current) || all[0];
        }
        return {
            name:
                found != null && typeof found.name === "string" && found.name !== ""
                    ? found.name
                    : current || I18n.T("server.local"),
            label:
                found != null && typeof found.label === "string" && found.label !== ""
                    ? found.label
                    : null,
        };
    }

    // The narrow drawer's heading: the server's name.
    function heading() {
        return serverDetails().name;
    }

    // A narrow window's rows are 44 tall, the heading's too (`max-width: 767px`).
    function headingRow() {
        return ui.row(HEADING_ROW_MOBILE, [ui.text(heading(), HEADING)]);
    }

    function rule(key) {
        return ui.col({ key, w: "full", px: 8, py: 4 }, [ui.box({ w: "full", h: 1, fill: "border-weak" })]);
    }

    function sectionTitle(key, words) {
        return ui.row(SECTION_ROW, { key }, [ui.text(words, SECTION_TEXT)]);
    }

    // The session folder's branch from `/api/vcs`, or null while it has none to show.
    function readBranch(session) {
        const path = "/api/vcs" + getLists().location(env, session.directory);
        const res = Server.Resource(path, state.opens);
        if (res.status !== "ready" || res.json == null || typeof res.json !== "object") {
            return null;
        }
        const root = res.json.data != null && typeof res.json.data === "object" ? res.json.data : res.json;
        const branch = root.branch != null && typeof root.branch === "object" ? root.branch : null;
        if (branch == null) {
            return null;
        }
        const current = typeof branch.current === "string" && branch.current !== "" ? branch.current : null;
        const provider = typeof root.provider === "string" ? root.provider : null;
        if (current == null && provider !== "git") {
            return null;
        }
        return { current };
    }

    // The routed session's changes: its read, file count and +added/-removed lines, opening Review.
    function changesRow(session) {
        const summary = Diff.Summary(session.id);
        const status = summary != null && typeof summary.status === "string" ? summary.status : "loading";
        const detail = [];
        if (status === "loading") {
            detail.push(ui.text(I18n.T("loadingChanges"), DETAIL));
        } else if (status === "no-vcs") {
            detail.push(ui.text(I18n.T("noVcs"), DETAIL));
        } else if (status === "offline") {
            detail.push(ui.text(I18n.T("changesOffline"), DETAIL));
        } else if (status === "error") {
            detail.push(ui.text(I18n.T("changesFailed"), DETAIL));
        } else if (summary != null && summary.dirty) {
            detail.push(ui.text(I18n.T("changes.files", { count: summary.files }), DETAIL));
            if (summary.added > 0) {
                detail.push(ui.text("+" + summary.added, ADDED));
            }
            if (summary.removed > 0) {
                detail.push(ui.text("-" + summary.removed, REMOVED));
            }
        } else {
            detail.push(ui.text(I18n.T("noChanges"), DETAIL));
        }
        return ui.row(
            DETAIL_ROW,
            {
                key: "details-changes",
                label: I18n.T("changes"),
                onPress: () => {
                    clearRouteIfActive();
                    Popover.Close();
                    Layout.OpenPanel("review:changes", { sessionId: session.id });
                },
            },
            [
                ui.icon("review", ICON),
                ui.text(I18n.T("changes"), LABEL, { grow: 1 }),
                ui.row({ gap: 6, align: "center", shrink: true }, detail),
            ]
        );
    }

    function branchRow(session) {
        const branch = readBranch(session);
        if (branch == null) {
            return null;
        }
        const words = branch.current != null ? branch.current : I18n.T("noBranch");
        return ui.row(QUIET_ROW, { key: "details-branch" }, [
            ui.icon("branch", ICON),
            ui.text(I18n.T("branch"), LABEL, { grow: 1 }),
            ui.text(words, DETAIL, { dir: "auto", truncate: true, shrink: true, minW: 0 }),
        ]);
    }

    // A crisp capability button: icon, label and count beside it, an alert dot on failure, and an
    // active fill while its stacked content popover shows.
    function capabilityButton(service, active, load) {
        const [failed, count] = getLists().summary(load);
        const children = [
            ui.icon(getLists().icon(service), ICON, { color: active ? "icon-strong" : "icon-weak" }),
            ui.row({ gap: 5, align: "center", shrink: true, minW: 0 }, [
                ui.text(I18n.T(service), BUTTON_LABEL),
                ui.text(load.kind === "ready" ? String(count) : "…", BUTTON_COUNT),
            ]),
            ui.spacer(),
        ];
        if (failed) {
            children.push(ui.box(ALERT_DOT, { key: "details-alert-" + service, help: I18n.T("failed") }));
        }
        return ui.row(
            CAPABILITY,
            {
                key: "details-" + service,
                label: I18n.T(service),
                selected: active,
                fill: active ? "accent-subtle" : "surface-2",
                onPress: () => dispatchStack({ type: "toggle", service }),
            },
            children
        );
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

    // The floating content popover: server, session details, automations and the Extensions
    // buttons, with the selected service's content popover stacked underneath it.
    ctx.AddPopover({
        id: "main",
        title: I18n.T("title"),
        render: (view, _props) => {
            const session = Sessions.Routed();
            if (session == null) {
                clearRouteIfActive();
                return null;
            }
            const directory = resolveDirectory(session.directory);
            const lists = getLists();
            const server = serverDetails();
            const children = [];
            const serverChildren = [
                ui.box({ w: 28, h: 28, radius: 6, fill: "surface-2", center: true }, [
                    ui.icon("server", { size: 16, color: "icon-base" }),
                ]),
                ui.col({ gap: 1, grow: 1, shrink: true, minW: 0 }, [
                    ui.text(I18n.T("server.label"), CAPTION),
                    ui.text(server.name, SERVER_NAME),
                ]),
            ];
            if (server.label != null) {
                serverChildren.push(
                    ui.box({ px: 6, py: 2, radius: 4, fill: "surface-2" }, [
                        ui.text(server.label, SERVER_LABEL),
                    ])
                );
            }
            children.push(ui.row(SERVER_ROW, { key: "details-server" }, serverChildren));
            children.push(rule("details-rule-session"));
            children.push(sectionTitle("details-section-session", I18n.T("group.session")));
            children.push(changesRow(session));
            const branch = branchRow(session);
            if (branch != null) {
                children.push(branch);
            }
            // The session's automations, directly in the card; hidden while it has none.
            const scheduled = getAutomations().read(env, session.id);
            if (scheduled.length > 0) {
                children.push(rule("details-rule-automations"));
                children.push(sectionTitle("details-section-automations", I18n.T("automations")));
                children.push(
                    ui.col(
                        { key: "details-automations-section", w: "full", gap: 2, maxH: 200, scrollY: true },
                        getAutomations().inline(env, session.id)
                    )
                );
            }
            children.push(rule("details-rule-extensions"));
            children.push(sectionTitle("details-section-extensions", I18n.T("group.extensions")));
            const stack = state.stack;
            const activeService = stack.kind === "open" ? stack.service : null;
            for (const service of lists.all()) {
                const [load] = lists.read(env, service, directory);
                children.push(capabilityButton(service, activeService === service, load));
            }
            const primary = ui.col(CARD, { label: I18n.T("title") }, children);
            let stacked = null;
            if (activeService != null) {
                stacked = ui.col(STACKED, { label: I18n.T(activeService) }, [
                    lists.stacked(env, view, activeService, directory),
                ]);
            }
            return ui.col(POPOVER, stacked != null ? [primary, stacked] : [primary]);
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
                    [headingRow(), ui.col(ROWS, rows)]
                ),
            ]);
        },
    });
});
