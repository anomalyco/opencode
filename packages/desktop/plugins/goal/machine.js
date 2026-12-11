// What the window knows of each session's goal (`machine.ts`): only the routed session is
// fetched; another keeps the goal it last showed (`stale`), hidden, so switching back shows it
// while the refetch runs. `step` takes an event and returns the effects to run.

const machine = {};

// How long `get` may take before the snapshot counts as failed.
machine.SNAPSHOT_TIMEOUT = 15;
// How long a pause, resume or clear may take before its button frees up again.
machine.COMMAND_TIMEOUT = 15;
// Leading-edge cooldown and trailing debounce (seconds) when cycling sessions rapidly.
machine.ATTACH_DEBOUNCE_S = 0.15;
// Waits before the 1st, 2nd and 3rd refetch of a snapshot that failed; then the session shows no
// goal.
const RETRY_DELAYS = [1, 2, 4];

machine.new = function () {
    return { issued: 0, target: null, pace: { kind: "idle" }, sessions: {}, commands: {} };
};

// `Goal.State` as the server sends it; null for `null` or anything unreadable.
machine.parse = function (v) {
    if (v === null || typeof v !== "object") {
        return null;
    }
    const status = v.status;
    if (status !== "active" && status !== "paused" && status !== "complete") {
        return null;
    }
    return {
        objective: typeof v.objective === "string" ? v.objective : "",
        status,
        reason: typeof v.reason === "string" && v.reason !== "" ? v.reason : null,
    };
};

// The goal the pill shows: a live answer, or the cached one while it revalidates.
machine.goal = function (state, key) {
    const e = state.sessions[key];
    if (e == null) {
        return null;
    } else if (e.kind === "live") {
        return e.goal;
    } else if (e.kind === "loading" || e.kind === "debouncing") {
        return e.cached;
    }
    return null;
};

machine.busy = function (state, key) {
    return state.commands[key] != null;
};

function next(state) {
    state.issued += 1;
    return state.issued;
}

// Leaving the routed session keeps only a goal it showed, as `stale`.
function detach(state) {
    const target = state.target;
    if (target == null) {
        return;
    }
    state.target = null;
    const shown = machine.goal(state, target.key);
    if (shown) {
        state.sessions[target.key] = { kind: "stale", goal: shown };
    } else {
        delete state.sessions[target.key];
    }
}

// The routed session's entry while its snapshot `attempt` is in flight.
function loading(state, attempt) {
    const target = state.target;
    if (target == null) {
        return null;
    }
    const e = state.sessions[target.key];
    if (e && e.kind === "loading" && e.attempt === attempt) {
        return { key: target.key, retries: e.retries };
    }
    return null;
}

function snapshotAttempt(state) {
    const entry = state.target && state.sessions[state.target.key];
    return entry && (entry.kind === "loading" || entry.kind === "retrying") ? entry.attempt : null;
}

machine.step = function (state, event) {
    const previous = snapshotAttempt(state);
    const effects = transition(state, event);
    if (previous != null && previous !== snapshotAttempt(state)) {
        effects.unshift({ type: "cancel-timer", attempt: previous });
    }
    return effects;
};

function transition(state, event) {
    if (event.type === "attach") {
        const t = state.target;
        if (t && t.key === event.key && t.directory === event.directory) {
            return [];
        }
        detach(state);
        const old = state.sessions[event.key];
        const cached = old && old.kind === "stale" ? old.goal : null;
        state.target = { key: event.key, directory: event.directory };
        if (state.pace.kind === "idle") {
            const attempt = next(state);
            const token = next(state);
            state.sessions[event.key] = { kind: "loading", attempt, retries: 0, cached };
            state.pace = { kind: "cooldown", token };
            return [
                { type: "fetch", attempt, session: event.key, directory: event.directory },
                { type: "schedule-attach", token, delay: machine.ATTACH_DEBOUNCE_S },
            ];
        }
        const token = next(state);
        state.sessions[event.key] = { kind: "debouncing", token, cached };
        state.pace = { kind: "debouncing", token, key: event.key, directory: event.directory };
        return [{ type: "schedule-attach", token, delay: machine.ATTACH_DEBOUNCE_S }];
    } else if (event.type === "attach.due") {
        if (state.pace.kind === "cooldown" && state.pace.token === event.token) {
            state.pace = { kind: "idle" };
            return [];
        }
        if (state.pace.kind === "debouncing" && state.pace.token === event.token) {
            const { key, directory } = state.pace;
            state.pace = { kind: "idle" };
            const target = state.target;
            const cur = state.sessions[key];
            if (target == null || target.key !== key || target.directory !== directory) {
                return [];
            }
            if (cur == null || cur.kind !== "debouncing" || cur.token !== event.token) {
                return [];
            }
            const attempt = next(state);
            const token = next(state);
            state.sessions[key] = { kind: "loading", attempt, retries: 0, cached: cur.cached };
            state.pace = { kind: "cooldown", token };
            return [
                { type: "fetch", attempt, session: key, directory },
                { type: "schedule-attach", token, delay: machine.ATTACH_DEBOUNCE_S },
            ];
        }
        return [];
    } else if (event.type === "detach") {
        detach(state);
        if (state.pace.kind !== "idle") {
            state.pace = { kind: "idle" };
            return [{ type: "cancel-attach" }];
        }
        return [];
    } else if (event.type === "changed") {
        // A change is newer than any snapshot in flight. Another session's change updates only a
        // goal this window showed.
        const target = state.target;
        if (target == null) {
            return [];
        }
        if (event.key === target.key) {
            state.sessions[event.key] = { kind: "live", goal: event.goal };
        } else if (state.sessions[event.key] != null) {
            if (event.goal) {
                state.sessions[event.key] = { kind: "stale", goal: event.goal };
            } else {
                delete state.sessions[event.key];
            }
        }
        return [];
    } else if (event.type === "snapshot.loaded") {
        const cur = loading(state, event.attempt);
        if (cur) {
            state.sessions[cur.key] = { kind: "live", goal: event.goal };
        }
        return [];
    } else if (event.type === "snapshot.failed") {
        // A failed refetch drops the cached goal at once: it can no longer be trusted as current.
        const cur = loading(state, event.attempt);
        if (cur == null) {
            return [];
        }
        const delay = RETRY_DELAYS[cur.retries];
        if (delay === undefined) {
            state.sessions[cur.key] = { kind: "failed" };
            return [];
        }
        const attempt = next(state);
        state.sessions[cur.key] = { kind: "retrying", attempt, retries: cur.retries + 1 };
        return [{ type: "schedule-retry", attempt, delay }];
    } else if (event.type === "retry.due") {
        const target = state.target;
        const e = target ? state.sessions[target.key] : null;
        if (target == null || e == null || e.kind !== "retrying" || e.attempt !== event.attempt) {
            return [];
        }
        state.sessions[target.key] = { kind: "loading", attempt: e.attempt, retries: e.retries, cached: null };
        return [{ type: "fetch", attempt: e.attempt, session: target.key, directory: target.directory }];
    } else if (event.type === "command") {
        // A second click while the first is in flight would fail on the server.
        if (state.commands[event.key] != null) {
            return [];
        }
        const attempt = next(state);
        state.commands[event.key] = { attempt, action: event.action };
        return [{ type: "command", attempt, session: event.key, action: event.action }];
    }
    // A command settled, with the server's message when it failed, or timed out.
    const c = state.commands[event.key];
    if (c == null || c.attempt !== event.attempt) {
        return [];
    }
    delete state.commands[event.key];
    if (event.type === "command.timed-out") {
        return [{ type: "toast-error", message: null }];
    }
    if (event.error != null) {
        const effects = [{ type: "toast-error", message: event.error }];
        // Resync the routed session's goal if a command failed (for example after a missed event
        // left a stale pill on screen while the server already cleared or changed the goal).
        if (state.target != null && state.target.key === event.key) {
            const cached = machine.goal(state, event.key);
            const attempt = next(state);
            state.sessions[event.key] = { kind: "loading", attempt, retries: 0, cached };
            effects.push({ type: "fetch", attempt, session: event.key, directory: state.target.directory });
        }
        return effects;
    }
    if (c.action === "clear") {
        // The server confirmed `/goal clear` deleted the session's goal; clear local state right
        // away so the pill never stays stuck if `rpc.opencode.goal.changed` is missed or delayed.
        if (state.target != null && state.target.key === event.key) {
            state.sessions[event.key] = { kind: "live", goal: null };
        } else {
            delete state.sessions[event.key];
        }
    }
    return [];
}

module.exports = machine;
