// The latest turn's numbers, as the TUI's last assistant footer shows them (`bar.tsx`,
// `util/session-turn.ts`, `util/duration.ts`): how long the turn took, and its tokens per second.

const turn = {};
const MAX_DECODE_TOKENS_PER_SECOND = 3000;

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

function isTerminalAssistant(m) {
    if (m.type !== "assistant") {
        return false;
    }
    const finish = m.finish;
    const ended =
        typeof finish === "string" && finish !== "" && finish !== "tool-calls" && finish !== "unknown";
    return truthy(m.retry) || truthy(m.error) || ended;
}

// Milliseconds from the prompt at `input` (or the message itself) until `list[index]` completed,
// or 0 while it runs.
function durationFromInput(list, index, input) {
    const message = list[index];
    const completed = time(message, "completed");
    if (completed == null) {
        return 0;
    }
    const started = input !== null ? time(list[input], "created") : null;
    return Math.max(completed - (started ?? time(message, "created") ?? completed), 0);
}

// Milliseconds from the prompt that started the turn until message `index` completed, or 0 while
// it runs.
function duration(messages, index, legacy) {
    return durationFromInput(messages, index, inputIndex(messages, index, legacy));
}

// Match SessionTurn's UTF-16 count across all reasoning parts, including short summaries.
function hiddenReasoning(step, reasoning) {
    if (reasoning <= 0 || !Array.isArray(step.content)) return false;
    let visible = 0;
    for (const part of step.content) {
        if (part?.type === "reasoning" && typeof part.text === "string") visible += part.text.length;
    }
    return visible < reasoning;
}

// Walks inclusive slice `from..to` in chronological order (`step` is `1` for ascending arrays,
// `-1` for descending arrays) so accumulation matches `tokensPerSecond` exactly.
function tokensPerSecondRange(list, from, to, step) {
    let output = 0;
    let total = 0;
    for (let k = from; step > 0 ? k <= to : k >= to; k += step) {
        const s = list[k];
        if (s.type !== "assistant") continue;
        const streamed = time(s, "streamed");
        if (streamed == null) return null;
        const usage = s.tokens ?? {};
        const reasoning = typeof usage.reasoning === "number" ? usage.reasoning : 0;
        const tokens = (typeof usage.output === "number" ? usage.output : 0) + reasoning;
        const first = time(s, "firstToken");
        const decode = first == null ? null : Math.max(streamed - first, 0);
        if (
            decode == null ||
            tokens > (decode / 1000) * MAX_DECODE_TOKENS_PER_SECOND ||
            hiddenReasoning(s, reasoning)
        ) {
            const created = time(s, "created");
            if (created == null) return null;
            total += Math.max(streamed - created, 0);
        } else {
            total += decode;
        }
        output += tokens;
    }
    if (output <= 0 || total <= 0) {
        return null;
    }
    return output / (total / 1000);
}

// Output and reasoning tokens per second across the turn's steps up to message `index`, or null
// until every step has streamed.
function tokensPerSecond(messages, index, legacy) {
    const i = inputIndex(messages, index + 1, legacy);
    return tokensPerSecondRange(messages, i !== null ? i + 1 : 0, index, 1);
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
        if (isTerminalAssistant(m)) {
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

// Same as `turn.latest` for newest-first arrays (index 0 is most recent), avoiding copying and
// reversing `messages` and stopping once an `idle` marker bounds the latest turn.
turn.latestDesc = function (newest) {
    const len = newest.length;
    let index = null;
    let legacy = true;
    let nearestInput = null;
    let furthestInput = null;
    for (let i = 0; i < len; i++) {
        const m = newest[i];
        if (m.type === "idle") {
            legacy = false;
            if (index !== null) {
                break;
            }
        } else if (index === null) {
            if (isTerminalAssistant(m)) {
                index = i;
            }
        } else if (m.type === "user" || m.type === "synthetic") {
            if (nearestInput === null) {
                nearestInput = i;
            }
            furthestInput = i;
        }
    }
    if (index === null) {
        return null;
    }
    const input = legacy ? nearestInput : furthestInput;
    // The TUI hides a zero duration, which means the step has not completed.
    const elapsed = durationFromInput(newest, index, input);
    return {
        duration: elapsed > 0 ? turn.compact(elapsed) : null,
        tps: tokensPerSecondRange(newest, input !== null ? input - 1 : len - 1, index, -1),
    };
};

module.exports = turn;
