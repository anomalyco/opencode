// An MCP sign-in that also accepts the redirect URL pasted from the browser, for when the browser
// cannot reach the machine running the server (`@opencode/ui/overlays/mcp-sign-in/machine.ts`).
// Requests take attempt numbers from `issued`, so a result whose attempt the state no longer
// holds is stale.

const signin = {};

// Delay between status polls while the attempt is pending or the server is unreachable.
signin.POLL = 1;
// How long the MCP list reload after a sign-in may run before it shows a retryable error.
signin.SYNC_TIMEOUT = 30;

signin.start = function (url, lifetime) {
    return [
        {
            status: "waiting",
            url,
            issued: 1,
            pollAttempt: 1,
            value: "",
            pasteAccepted: false,
            entryError: null,
            unreachableError: null,
        },
        [
            { type: "deadline.start", delay: Math.max(0, lifetime) },
            { type: "poll", pollAttempt: 1, delay: 0 },
        ],
    ];
};

// `selectMcpSignInView`.
signin.view = function (state) {
    const failure = state.status === "failed" ? state.failure : null;
    const canRetry = failure != null && (failure.type === "sync-failed" || failure.type === "sync-timed-out");
    const showForm = state.status === "waiting" || state.status === "submitting";
    return {
        status: state.status,
        failure,
        canRetry,
        // Once the server reports the sign-in done, the browser has nothing left to do.
        showOpenBrowser:
            showForm || (failure != null && (failure.type === "auth-expired" || failure.type === "auth-failed")),
        showForm,
        value: state.status === "waiting" || state.status === "submitting" ? state.value : "",
        entryError: state.status === "waiting" ? state.entryError : null,
        locked: state.status === "submitting" || (state.status === "waiting" && state.pasteAccepted),
        submitting: state.status === "submitting",
    };
};

// Stops the requests and timers of a sign-in still waiting for the server.
function stop(state) {
    const effects = [{ type: "deadline.clear" }, { type: "poll.abort" }];
    if (state.status === "submitting") {
        effects.push({ type: "submit.abort" });
    }
    return effects;
}

function sync(state) {
    const syncAttempt = state.issued + 1;
    return [
        { status: "completing", url: state.url, issued: syncAttempt, syncAttempt },
        [{ type: "sync", syncAttempt, timeout: signin.SYNC_TIMEOUT }],
    ];
}

function polled(state, event) {
    if (event.pollAttempt !== state.pollAttempt) {
        return [state, []];
    }
    const outcome = event.outcome;
    // A failed request says nothing about the attempt, which may still be pending, so polling
    // goes on until it expires.
    if (outcome.status === "pending" || outcome.status === "unreachable") {
        const pollAttempt = state.issued + 1;
        const next = {
            ...state,
            issued: pollAttempt,
            pollAttempt,
            unreachableError: outcome.status === "unreachable" ? outcome.message : null,
        };
        return [next, [{ type: "poll", pollAttempt, delay: signin.POLL }]];
    }
    if (outcome.status === "complete") {
        const [next, effects] = sync(state);
        return [next, [...stop(state), ...effects]];
    }
    const failure =
        outcome.status === "expired"
            ? { type: "auth-expired" }
            : { type: "auth-failed", message: outcome.message };
    return [{ status: "failed", url: state.url, issued: state.issued, failure }, stop(state)];
}

// `transitionMcpSignIn`.
signin.step = function (state, event) {
    if (state.status === "disposed") {
        return [state, []];
    }
    if (event.type === "disposed") {
        // Dismissing the dialog ends an attempt still waiting, so a late browser callback cannot
        // connect the server; an accepted paste or a finished sign-in still reaches the list.
        if (state.status === "waiting" || state.status === "submitting") {
            const effects = stop(state);
            effects.push(
                state.status === "waiting" && state.pasteAccepted ? { type: "refresh" } : { type: "cancel" }
            );
            return [{ status: "disposed" }, effects];
        }
        return [{ status: "disposed" }, state.status === "completing" ? [{ type: "sync.clear" }] : []];
    }
    if (state.status === "done") {
        return [state, []];
    }
    if (event.type === "browser.open") {
        if (!signin.view(state).showOpenBrowser) {
            return [state, []];
        }
        return [state, [{ type: "open-external", url: state.url }]];
    }
    if (state.status === "completing") {
        if (
            event.type !== "sync.succeeded" &&
            event.type !== "sync.failed" &&
            event.type !== "sync.timed-out"
        ) {
            return [state, []];
        }
        if (event.syncAttempt !== state.syncAttempt) {
            return [state, []];
        }
        if (event.type === "sync.succeeded") {
            return [{ status: "done" }, [{ type: "sync.clear" }, { type: "close" }]];
        }
        const failure =
            event.type === "sync.failed"
                ? { type: "sync-failed", message: event.message }
                : { type: "sync-timed-out" };
        return [{ status: "failed", url: state.url, issued: state.issued, failure }, [{ type: "sync.clear" }]];
    }
    if (state.status === "failed") {
        if (event.type !== "retry.requested") {
            return [state, []];
        }
        if (state.failure.type !== "sync-failed" && state.failure.type !== "sync-timed-out") {
            return [state, []];
        }
        return sync(state);
    }
    if (event.type === "polled") {
        return polled(state, event);
    }
    if (event.type === "waiting.timed-out") {
        const failure = state.unreachableError
            ? { type: "auth-failed", message: state.unreachableError }
            : { type: "auth-expired" };
        const effects = stop(state);
        // An accepted paste is the server's to finish; cancelling it could drop a sign-in that is
        // about to succeed.
        if (!(state.status === "waiting" && state.pasteAccepted)) {
            effects.push({ type: "cancel" });
        }
        return [{ status: "failed", url: state.url, issued: state.issued, failure }, effects];
    }
    if (state.status === "submitting") {
        if (event.type === "submit.succeeded" && event.submitAttempt === state.submitAttempt) {
            const pollAttempt = state.issued + 1;
            // Polls at once, so the dialog moves on as soon as the server finishes.
            return [
                {
                    status: "waiting",
                    url: state.url,
                    issued: pollAttempt,
                    pollAttempt,
                    value: state.value,
                    pasteAccepted: true,
                    entryError: null,
                    unreachableError: state.unreachableError,
                },
                [{ type: "poll", pollAttempt, delay: 0 }],
            ];
        }
        if (event.type === "submit.failed" && event.submitAttempt === state.submitAttempt) {
            return [
                {
                    status: "waiting",
                    url: state.url,
                    issued: state.issued,
                    pollAttempt: state.pollAttempt,
                    value: state.value,
                    pasteAccepted: false,
                    entryError: { type: "rejected", message: event.message },
                    unreachableError: state.unreachableError,
                },
                [],
            ];
        }
        return [state, []];
    }
    if (state.pasteAccepted) {
        return [state, []];
    }
    if (event.type === "paste.changed") {
        if (event.value === state.value && state.entryError == null) {
            return [state, []];
        }
        return [{ ...state, value: event.value, entryError: null }, []];
    }
    if (event.type !== "paste.submitted") {
        return [state, []];
    }
    const code = (state.value || "").trim();
    if (code === "") {
        return [{ ...state, entryError: { type: "required" } }, []];
    }
    const submitAttempt = state.issued + 1;
    return [
        {
            status: "submitting",
            url: state.url,
            issued: submitAttempt,
            pollAttempt: state.pollAttempt,
            submitAttempt,
            value: state.value,
            unreachableError: state.unreachableError,
        },
        [{ type: "submit", submitAttempt, code }],
    ];
};

module.exports = signin;
