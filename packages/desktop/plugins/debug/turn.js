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

// Match SessionTurn's UTF-16 count across all reasoning parts, including short summaries.
function hiddenReasoning(step, reasoning) {
    if (reasoning <= 0 || !Array.isArray(step.content)) return false;
    let visible = 0;
    for (const part of step.content) {
        if (part?.type === "reasoning" && typeof part.text === "string") visible += part.text.length;
    }
    return visible < reasoning;
}

// Output and reasoning tokens per second across the turn's steps up to message `index`, or null
// until every step has streamed.
function tokensPerSecond(messages, index, legacy) {
    const i = inputIndex(messages, index + 1, legacy);
    const start = i !== null ? i + 1 : 0;
    let output = 0;
    let total = 0;
    for (let k = start; k <= index; k++) {
        const s = messages[k];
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
