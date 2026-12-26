// Usage dialog state machine (`usage/machine.ts`): `loading`, `refreshing` (shows cached limits
// while the fresh read runs), `ready`, `signed-out`, and `failed`. Every in-flight read and its
// 15 s timeout carry an attempt number so stale answers are dropped.

const machine = {};

// `USAGE_LOAD_TIMEOUT_MS`: seconds before a pending limits read times out.
machine.TIMEOUT_S = 15;

function beginLoad(open, cached) {
    const attempt = open.issued + 1;
    open.issued = attempt;
    if (cached != null) {
        open.load = { status: "refreshing", attempt, info: cached };
    } else {
        open.load = { status: "loading", attempt };
    }
    return { type: "sync", attempt };
}

machine.open = function (directory, model, credits, cached) {
    const state = {
        directory,
        model,
        credits,
        load: { status: "failed" },
        issued: 0,
    };
    const effect = beginLoad(state, cached);
    return [state, effect];
};

// `transitionUsageDialog`.
machine.step = function (open, event) {
    const waiting =
        open.load.status === "loading" || open.load.status === "refreshing" ? open.load.attempt : null;

    if (event.type === "retry") {
        if (open.load.status === "failed") {
            return beginLoad(open, null);
        }
        return null;
    }

    if (waiting !== event.attempt) {
        return null;
    }

    if (event.type === "loaded") {
        if (event.info != null) {
            open.load = { status: "ready", info: event.info };
        } else {
            open.load = { status: "signed-out" };
        }
        return null;
    }

    if (event.type === "failed" || event.type === "timed-out") {
        open.load = { status: "failed" };
        return null;
    }

    return null;
};

module.exports = machine;
