// The details popover's explicit machines: a footer action that reads the server's configuration
// (`config-action-machine.ts`) and a location's MCP servers, their toggles and sign-ins in flight
// and their error dialog (`mcp-machine.ts`). Each takes a state and an event and returns the
// next state and the effects to run; the plugin runs the effects.

const machine = {};

// How long reading the configuration and opening or copying its file may take.
machine.CONFIG_TIMEOUT = 15;
// How long a copied path keeps its mark.
machine.COPIED_FOR = 2;
// How long a switch may take before it frees up again.
machine.TOGGLE_TIMEOUT = 15;

machine.configIdle = { status: "idle", issued: 0 };

machine.config = function (state, event) {
    if (event.type === "hidden") {
        if (state.status !== "copied") {
            return [state, []];
        }
        return [{ status: "idle", issued: state.attempt }, []];
    }
    if (event.type === "activate") {
        if (state.status === "opening") {
            return [state, []];
        }
        const attempt = (state.status === "idle" ? state.issued : state.attempt) + 1;
        return [{ status: "opening", attempt }, [{ type: "run", attempt }]];
    }
    if (event.type === "copied.expired") {
        if (state.status !== "copied" || state.attempt !== event.attempt) {
            return [state, []];
        }
        return [{ status: "idle", issued: state.attempt }, []];
    }
    if (state.status !== "opening" || state.attempt !== event.attempt) {
        return [state, []];
    }
    const idle = { status: "idle", issued: state.attempt };
    if (event.type === "opened") {
        return [idle, event.close ? [{ type: "close-owner" }] : []];
    } else if (event.type === "copied") {
        return [{ status: "copied", attempt: state.attempt }, [{ type: "schedule-reset", attempt: state.attempt }]];
    } else if (event.type === "failed") {
        return [idle, [{ type: "toast-failed", error: event.error }]];
    }
    return [idle, [{ type: "toast-timed-out" }]];
};

// Leading-edge cooldown and trailing debounce (seconds) when cycling sessions rapidly.
machine.ROUTE_DEBOUNCE_S = 0.15;

// Explicit route-directory pacing machine for open popovers and drawers: leading-edge instant
// (0 ms) on single clicks, fresh opens, and server switches; 150 ms trailing debounce on rapid
// same-server held-key switches.
machine.routeInitial = function () {
    return { issued: 0, server: null, target: null, shown: null, pace: { kind: "idle" } };
};

machine.route = function (state, event) {
    if (event.type === "route.seen") {
        const srv = event.server != null ? event.server : "";
        const dir = event.directory;
        if (state.server === srv && state.target === dir) {
            return [state, []];
        }
        const issued = state.issued + 1;
        if (state.server !== srv || state.pace.kind === "idle" || state.shown == null || state.shown === dir) {
            return [
                { issued, server: srv, target: dir, shown: dir, pace: { kind: "cooldown", token: issued } },
                [{ type: "schedule-route", token: issued, delay: machine.ROUTE_DEBOUNCE_S }],
            ];
        }
        return [
            {
                issued,
                server: srv,
                target: dir,
                shown: state.shown,
                pace: { kind: "debouncing", token: issued, directory: dir },
            },
            [{ type: "schedule-route", token: issued, delay: machine.ROUTE_DEBOUNCE_S }],
        ];
    }
    if (event.type === "route.due") {
        if (state.pace.kind === "cooldown" && state.pace.token === event.token) {
            return [
                { issued: state.issued, server: state.server, target: state.target, shown: state.shown, pace: { kind: "idle" } },
                [],
            ];
        }
        if (state.pace.kind === "debouncing" && state.pace.token === event.token) {
            const dir = state.pace.directory;
            const issued = state.issued + 1;
            return [
                { issued, server: state.server, target: state.target, shown: dir, pace: { kind: "cooldown", token: issued } },
                [
                    { type: "schedule-route", token: issued, delay: machine.ROUTE_DEBOUNCE_S },
                    { type: "redraw" },
                ],
            ];
        }
        return [state, []];
    }
    if (event.type === "route.reset" || event.type === "route.clear") {
        if (state.pace.kind === "idle" && state.server === null && state.target === null && state.shown === null) {
            return [state, []];
        }
        const effects = state.pace.kind !== "idle" ? [{ type: "cancel-route" }] : [];
        return [{ issued: state.issued, server: null, target: null, shown: null, pace: { kind: "idle" } }, effects];
    }
    return [state, []];
};

// How long one connect, disconnect or sign-in may run before it gives up with an error.
machine.MCP_TOGGLE_TIMEOUT = 60;

machine.mcpInitial = function () {
    return { issued: 0, toggles: {}, dialog: { status: "closed" } };
};

function closeDialog(dialog) {
    if (dialog.status === "open") {
        return [{ type: "close-dialog", attempt: dialog.attempt }];
    }
    return [];
}

// `mcpRowView`: `busy` while the row's own toggle runs, `pending` while it takes no new toggle.
machine.mcpRow = function (state, name, status) {
    const busy = state.toggles[name] != null;
    return [busy, busy || status === "pending"];
};

// `mcpDialogView`: what an open error dialog shows, or null once it closed.
machine.mcpDialog = function (state, attempt, status) {
    const dialog = state.dialog;
    if (dialog.status !== "open" || dialog.attempt !== attempt) {
        return null;
    }
    return {
        name: dialog.name,
        error: dialog.error,
        copied: dialog.copied === dialog.error,
        busy: state.toggles[dialog.name] != null || status === "pending",
    };
};

// `transitionMcp` (`mcp-machine.ts`).
machine.mcp = function (state, event) {
    if (event.type === "toggle.requested") {
        // One toggle per server at a time, from its row and its dialog alike.
        if (state.toggles[event.name] != null || event.status === "pending") {
            return [state, []];
        }
        const attempt = state.issued + 1;
        const toggles = { ...state.toggles, [event.name]: attempt };
        return [
            { issued: attempt, toggles, dialog: state.dialog },
            [
                {
                    type: "run-toggle",
                    name: event.name,
                    attempt,
                    enabled: event.enabled,
                    timeout: machine.MCP_TOGGLE_TIMEOUT,
                },
            ],
        ];
    }
    if (
        event.type === "toggle.authorizing" ||
        event.type === "toggle.succeeded" ||
        event.type === "toggle.failed" ||
        event.type === "toggle.timed-out"
    ) {
        if (state.toggles[event.name] !== event.attempt) {
            return [state, []];
        }
        const dialog = state.dialog;
        const shown = dialog.status === "open" && dialog.name === event.name;
        // The browser takes over from the dialog; the toggle still refreshes the server's list.
        if (event.type === "toggle.authorizing") {
            const effects = shown ? closeDialog(dialog) : [];
            effects.push({ type: "open-external", url: event.url });
            if (event.signIn) {
                effects.push({ type: "open-sign-in", name: event.name, signIn: event.signIn });
            }
            return [
                { issued: state.issued, toggles: state.toggles, dialog: shown ? { status: "closed" } : dialog },
                effects,
            ];
        }
        const toggles = { ...state.toggles };
        delete toggles[event.name];
        if (event.type === "toggle.succeeded") {
            if (shown) {
                return [{ issued: state.issued, toggles, dialog: { status: "closed" } }, closeDialog(dialog)];
            }
            return [{ issued: state.issued, toggles, dialog }, []];
        }
        if (event.type === "toggle.timed-out") {
            return [{ issued: state.issued, toggles, dialog }, [{ type: "toast-timed-out", name: event.name }]];
        }
        // The open dialog shows the server's new failure itself.
        if (shown && event.server && dialog.status === "open") {
            const open = { ...dialog, error: event.error };
            return [{ issued: state.issued, toggles, dialog: open }, []];
        }
        const message = event.server ? `${event.name}: ${event.error}` : event.error;
        return [{ issued: state.issued, toggles, dialog }, [{ type: "toast-failed", message }]];
    }
    if (event.type === "error.opened") {
        const attempt = state.issued + 1;
        const effects = closeDialog(state.dialog);
        effects.push({ type: "open-dialog", attempt, name: event.name });
        return [
            {
                issued: attempt,
                toggles: state.toggles,
                dialog: { status: "open", attempt, name: event.name, error: event.error, copied: null },
            },
            effects,
        ];
    }
    const dialog = state.dialog;
    if (dialog.status !== "open" || dialog.attempt !== event.attempt) {
        return [state, []];
    }
    const closed = { issued: state.issued, toggles: state.toggles, dialog: { status: "closed" } };
    if (event.type === "error.dismissed") {
        return [closed, []];
    }
    if (event.type === "error.copied") {
        const open = { ...dialog, copied: event.error };
        return [{ issued: state.issued, toggles: state.toggles, dialog: open }, []];
    }
    if (!event.loaded) {
        return [state, []];
    }
    const status = event.status;
    // A reconnect, a disable or a removal, here or elsewhere, leaves nothing to show.
    if (status == null || status.status === "connected" || status.status === "disabled") {
        return [closed, closeDialog(dialog)];
    }
    // A retry stays open while it connects, and a new failure replaces the error in place.
    if (status.status !== "failed" || status.error === dialog.error) {
        return [state, []];
    }
    const open = { ...dialog, error: status.error || "" };
    return [{ issued: state.issued, toggles: state.toggles, dialog: open }, []];
};

// Which section's content popover is stacked under Session details: closed, or one service open.
machine.stackInitial = function () {
    return { kind: "closed" };
};

machine.stack = function (state, event) {
    if (event.type === "close") {
        return [{ kind: "closed" }, []];
    }
    if (event.type !== "toggle" || typeof event.service !== "string") {
        return [state, []];
    }
    if (event.service !== "mcp" && event.service !== "plugins" && event.service !== "skills") {
        return [state, []];
    }
    if (state.kind === "open" && state.service === event.service) {
        return [{ kind: "closed" }, []];
    }
    return [{ kind: "open", service: event.service }, []];
};

module.exports = machine;
