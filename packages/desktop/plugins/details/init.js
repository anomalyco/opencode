// Desktop's built-in Session details plugin (`packages/gui-plugins/src/details`): the floating
// content popover opened from the native session header button (order 20) or `mod+shift+y`, with
// the session's server, its changes and branch, and its automations. In a narrow window the same
// information is More > Session details. Offered for sessions of a project only.

const plugin = require("@opencode/plugin");
const ui = require("@opencode/ui");
let _machine = null;
let _automations = null;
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
const ICON = Object.freeze({ size: 16, color: "icon-weak", shrink: false });

module.exports = plugin.defineWindow((ctx) => {
    const I18n = ctx.GetService("I18n");
    const Sessions = ctx.GetService("Sessions");
    const Servers = ctx.GetService("Servers");
    const Server = ctx.GetService("Server");
    const Popover = ctx.GetService("Popover");
    const Commands = ctx.GetService("Commands");
    const Theme = ctx.GetService("Theme");
    const Layout = ctx.GetService("Layout");
    const Diff = ctx.GetService("Diff");
    const changed = ctx.CreateSignal();
    const state = { opens: 0 };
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
    const env = {
        Server,
        I18n,
        Popover,
        Commands,
        state,
        isRouteSettled,
        redraw,
    };

    // Desktop's `DetailsHeader`: only a session of a project has the details.
    function ofProject(session) {
        return session != null && session.projectId != null;
    }

    // Each open reads the branch and automations afresh.
    function toggle() {
        if (!Popover.IsOpen("main")) {
            clearRouteIfActive();
            state.opens += 1;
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
        const path =
            session.directory === ""
                ? "/api/vcs"
                : "/api/vcs?location%5Bdirectory%5D=" + Server.EncodeUri(session.directory);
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

    // The floating content popover: server, session changes and branch, and automations.
    ctx.AddPopover({
        id: "main",
        title: I18n.T("title"),
        render: (view, _props) => {
            const session = Sessions.Routed();
            if (session == null) {
                clearRouteIfActive();
                return null;
            }
            resolveDirectory(session.directory);
            const server = serverDetails();
            const children = [];
            const serverChildren = [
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
            const primary = ui.col(CARD, { label: I18n.T("title") }, children);
            return ui.col(POPOVER, [primary]);
        },
    });

    // The narrow window's details drawer: the card full width, with automations opening as a view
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
            const dark = Theme.IsDark();
            const nested = props.drawer;
            if (nested && nested.service === "automations") {
                return getAutomations().drawer(env, session.id, dark);
            }
            const rows = [];
            if (getAutomations().read(env, session.id).length > 0) {
                rows.push(
                    ui.row(
                        {
                            key: "details-drawer-automations",
                            role: "button",
                            label: I18n.T("automations"),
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
                                Layout.OpenDrawerView(I18n.T("automations"), { service: "automations" });
                            },
                        },
                        [
                            ui.icon("clock", { size: 16, color: "icon-weak" }),
                            ui.text(I18n.T("automations"), {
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
