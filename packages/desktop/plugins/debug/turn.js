// The latest turn's numbers, as the TUI's last assistant footer shows them (`bar.tsx`,
// `util/session-turn.ts`, `util/duration.ts`): how long the turn took, and its tokens per second.

const turn = {};

function truthy(v) {
    return v != null && v !== false && v !== "";
}

function time(m, field) {
    const t = m && typeof m.time === "object" && m.time !== null ? m.time[field] : null;
    return typeof t === "number" ? Math.floor(t) : null;
}

// The turn's prompt before `stop` (exclusive): the nearest input in legacy sessions, otherwise the
// first input after the previous idle marker.
function inputIndex(messages, stop, legacy) {
    let input = null;
    for (let i = stop - 1; i >= 0; i--) {
        const ty = messages[i].type;
        if (ty === "idle") {
            return input;
        } else if (ty === "user" || ty === "synthetic") {
            if (legacy) {
                return i;
            }
            input = i;
        }
    }
    return input;
}

// Milliseconds from the prompt that started the turn until message `index` completed, or 0 while
// it runs.
function duration(messages, index, legacy) {
    const message = messages[index];
    const completed = time(message, "completed");
    if (completed == null) {
        return 0;
    }
    const i = inputIndex(messages, index, legacy);
    const input = i !== null ? time(messages[i], "created") : null;
    return Math.max(completed - (input ?? time(message, "created") ?? completed), 0);
}

// Output and reasoning tokens per second across the turn's steps up to message `index`, or null
// until every step has streamed.
function tokensPerSecond(messages, index, legacy) {
    const i = inputIndex(messages, index + 1, legacy);
    const start = i !== null ? i + 1 : 0;
    let output = 0;
    let total = 0;
    let steps = 0;
    let streamed = 0;
    for (let k = start; k <= index; k++) {
        const s = messages[k];
        if (s.type === "assistant") {
            steps += 1;
            // Count from first streamed token (`packages/util/src/session-turn.ts:48`,
            // `crates/opencode-kit/src/model/turn.rs:23`), falling back to `created`.
            const a = time(s, "streamed");
            const b = time(s, "firstToken") ?? time(s, "created");
            if (a != null && b != null) {
                streamed += 1;
                total += Math.max(a - b, 0);
            }
            const tokens = typeof s.tokens === "object" && s.tokens !== null ? s.tokens : {};
            output +=
                (typeof tokens.output === "number" ? tokens.output : 0) +
                (typeof tokens.reasoning === "number" ? tokens.reasoning : 0);
        }
    }
    if (steps === 0 || streamed !== steps || output <= 0 || total <= 0) {
        return null;
    }
    // Aggregate before dividing so each step is weighted by its provider-active duration.
    return output / (total / 1000);
}

// Compact elapsed time: `850ms`, `12.4s`, `3m 5s`, `2h 10m` or `1d 4h`.
turn.compact = function (ms) {
    if (ms < 1000) {
        return `${ms}ms`;
    } else if (ms < 60000) {
        return `${(ms / 1000).toFixed(1)}s`;
    } else if (ms < 3600000) {
        return `${Math.floor(ms / 60000)}m ${Math.floor((ms % 60000) / 1000)}s`;
    } else if (ms < 86400000) {
        return `${Math.floor(ms / 3600000)}h ${Math.floor((ms % 3600000) / 60000)}m`;
    }
    return `${Math.floor(ms / 86400000)}d ${Math.floor((ms % 86400000) / 3600000)}h`;
};

// The numbers of the latest assistant message that ended its turn, failed or is retrying; null
// when there is none. `messages` are in the session's order.
turn.latest = function (messages) {
    let index = null;
    let legacy = true;
    for (let i = 0; i < messages.length; i++) {
        const m = messages[i];
        if (m.type === "idle") {
            legacy = false;
        }
        const finish = m.finish;
        const ended =
            typeof finish === "string" && finish !== "" && finish !== "tool-calls" && finish !== "unknown";
        if (m.type === "assistant" && (truthy(m.retry) || truthy(m.error) || ended)) {
            index = i;
        }
    }
    if (index === null) {
        return null;
    }
    // The TUI hides a zero duration, which means the step has not completed.
    const elapsed = duration(messages, index, legacy);
    return {
        duration: elapsed > 0 ? turn.compact(elapsed) : null,
        tps: tokensPerSecond(messages, index, legacy),
    };
};

module.exports = turn;
