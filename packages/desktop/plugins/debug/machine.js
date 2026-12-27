// Capture heap snapshots (`heap-machine.ts`): one capture at a time, each with its attempt; the
// command is off while one runs. And the bar's FOCUS toggle (`focus-machine.ts`). Each step
// returns the effects to run.

const machine = {};

machine.idle = { status: "idle", attempt: 0 };

machine.heap = function (state, event) {
    if (event.type === "requested") {
        if (state.status === "capturing") {
            return [state, []];
        }
        const attempt = state.attempt + 1;
        return [
            { status: "capturing", attempt },
            [
                { type: "toast-loading" },
                { type: "capture", attempt },
            ],
        ];
    }
    if (state.status !== "capturing" || state.attempt !== event.attempt) {
        return [state, []];
    }
    const idle = { status: "idle", attempt: state.attempt };
    if (event.path == null) {
        return [idle, [{ type: "toast-failed" }]];
    }
    if (event.error) {
        return [idle, [{ type: "toast-partial", path: event.path }]];
    }
    return [idle, [{ type: "toast-saved", path: event.path }]];
};

// The bar's FOCUS toggle (`focus-machine.ts`). `changing` waits for the host to apply `target`;
// `desired` is the user's latest click, so a click while the call runs flips it, and the
// follow-up call starts once this one settles. `attempt` fences call results.
machine.focusIdle = { status: "idle", attempt: 0, enabled: false };

function start(attempt, enabled) {
    return [
        { status: "changing", attempt, target: enabled, desired: enabled },
        [{ type: "set", attempt, enabled }],
    ];
}

machine.focus = function (state, event) {
    if (state.status === "disposed") {
        return [state, []];
    }
    if (event.type === "toggle") {
        if (state.status === "idle") {
            return start(state.attempt + 1, !state.enabled);
        }
        return [
            { status: "changing", attempt: state.attempt, target: state.target, desired: !state.desired },
            [],
        ];
    }
    if (event.type === "disposed") {
        // The host may still turn it on for a call in flight, so going away always asks to turn it off.
        const on = state.status === "idle" ? state.enabled : state.target;
        return [{ status: "disposed" }, on ? [{ type: "reset" }] : []];
    }
    if (state.status !== "changing" || state.attempt !== event.attempt) {
        return [state, []];
    }
    if (event.type === "set.succeeded") {
        if (state.desired !== state.target) {
            return start(state.attempt + 1, state.desired);
        }
        return [{ status: "idle", attempt: state.attempt, enabled: state.target }, []];
    }
    // A user who already clicked back has what they asked for.
    return [
        { status: "idle", attempt: state.attempt, enabled: !state.target },
        state.desired === state.target ? [{ type: "notify-failed" }] : [],
    ];
};

// `isFocusToggleActive`: the user's latest choice, ahead of the host confirming it.
machine.focusActive = function (state) {
    if (state.status === "changing") {
        return state.desired;
    }
    return state.status === "idle" && state.enabled;
};

module.exports = machine;
