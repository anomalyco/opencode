// A turn's web searches and page fetches (`session-ui/src/sources/sources.ts`): the steps its
// assistant messages ran, in order, and the distinct pages they met.

const turn = {};

// The assistant messages of the turn user message `from` opened: up to the next user or shell
// message (`turnMessages`).
turn.messages = function (messages, from) {
    const out = [];
    let start = -1;
    for (let i = 0; i < messages.length; i++) {
        const m = messages[i];
        if (m !== null && typeof m === "object" && m.id === from) {
            start = i;
            break;
        }
    }
    if (start === -1) {
        return out;
    }
    for (let i = start + 1; i < messages.length; i++) {
        const m = messages[i];
        if (m === null || typeof m !== "object" || m.type === "user" || m.type === "shell") {
            break;
        }
        if (m.type === "assistant") {
            out.push(m);
        }
    }
    return out;
};

function status(tool) {
    const state = tool.state !== null && typeof tool.state === "object" ? tool.state : {};
    const s = state.status;
    if (s === "streaming" || s == null) {
        return null;
    } else if (s === "running") {
        return "running";
    } else if (s === "completed") {
        return "completed";
    }
    return "error";
}

// `currentToolInput`: a running or finished tool's input object.
function input(tool) {
    const i = tool.state.input;
    if (typeof i === "string") {
        return null;
    }
    return i !== null && typeof i === "object" ? i : {};
}

// `currentToolOutput`: a running tool's streamed output, or a finished one's text content.
function output(tool) {
    const state = tool.state;
    if (state.status === "running") {
        const meta = state.metadata !== null && typeof state.metadata === "object" ? state.metadata : {};
        return typeof meta.output === "string" ? meta.output : "";
    }
    const texts = [];
    if (Array.isArray(state.content)) {
        for (const c of state.content) {
            if (c !== null && typeof c === "object" && c.type === "text" && typeof c.text === "string") {
                texts.push(c.text);
            }
        }
    }
    return texts.join("\n");
}

function errorOf(tool) {
    if (tool.state.status !== "error") {
        return null;
    }
    const e = tool.state.error;
    return e !== null && typeof e === "object" && typeof e.message === "string" ? e.message : "";
}

function sourceHost(url) {
    try {
        const parsed = new URL(url);
        return parsed.username || parsed.password ? null : parsed.hostname;
    } catch {
        return null;
    }
}

// A web page's parts, or null for anything but an `http(s)` URL.
turn.source = function (url) {
    if (typeof url !== "string" || /[\s\x00-\x1f\x7f-\x9f\\]/.test(url)) return null;
    let rest;
    if (url.startsWith("https://")) {
        rest = url.slice(8);
    } else if (url.startsWith("http://")) {
        rest = url.slice(7);
    } else {
        return null;
    }
    const authMatch = rest.match(/^([^/?#]*)/);
    const authority = authMatch ? authMatch[1] : "";
    if (authority.includes("@")) return null;
    const match = authority.match(/^(\[[^\]]+\]|[^:\[\]]+)(?::([0-9]*))?$/);
    if (!match || (match[2] && Number(match[2]) > 65535)) return null;
    const host = sourceHost(url);
    if (!host) return null;
    const site = host.startsWith("www.") ? host.slice(4) : host;
    return { url, title: null, site, host };
};

// The websearch tool writes each result as a `## [title](url)` heading; a result without a title
// repeats its URL.
function results(text) {
    const out = [];
    for (const line of text.split("\n")) {
        if (line.startsWith("## [") && line.endsWith(")")) {
            const split = line.lastIndexOf("](");
            if (split >= 4) {
                const result = turn.source(line.slice(split + 2, -1));
                if (result) {
                    const title = line.slice(4, split).trim();
                    result.title = title !== "" && title !== result.url ? title : null;
                    out.push(result);
                }
            }
        }
    }
    return out;
}

// The path and query after the host: `/a/b?c` (a trailing slash dropped, the fragment too).
function pathAndQuery(url) {
    const schemeIdx = url.indexOf("://");
    const rest = schemeIdx !== -1 ? url.slice(schemeIdx + 3) : url;
    const at = rest.search(/[/?#]/);
    const after = at !== -1 ? rest.slice(at) : "";
    const hashIdx = after.indexOf("#");
    const beforeFragment = hashIdx !== -1 ? after.slice(0, hashIdx) : after;
    const qIdx = beforeFragment.indexOf("?");
    let path;
    let query;
    if (qIdx !== -1) {
        path = beforeFragment.slice(0, qIdx);
        query = beforeFragment.slice(qIdx + 1);
    } else {
        path = beforeFragment;
        query = "";
    }
    return [path.replace(/\/+$/, ""), query !== "" ? `?${query}` : ""];
}

// One source per page: the scheme, `www.`, a trailing slash and the fragment don't make another.
function identity(url) {
    const s = turn.source(url);
    const [path, query] = pathAndQuery(url);
    return `${s ? s.site : ""}${path}${query}`;
}

function step(content) {
    if (
        content === null ||
        typeof content !== "object" ||
        content.type !== "tool" ||
        content.state === null ||
        typeof content.state !== "object"
    ) {
        return null;
    }
    const st = status(content);
    if (st == null) {
        return null;
    }
    const id = typeof content.id === "string" ? content.id : "";
    const args = input(content) || {};
    if (content.name === "websearch") {
        return {
            kind: "search",
            id,
            query: typeof args.query === "string" ? args.query : "",
            status: st,
            results: st === "completed" ? results(output(content)) : [],
            error: errorOf(content),
        };
    } else if (content.name === "webfetch") {
        const s = typeof args.url === "string" ? turn.source(args.url) : null;
        if (s == null) {
            return null;
        }
        const [path, query] = pathAndQuery(s.url);
        return {
            kind: "fetch",
            id,
            source: s,
            path: path + query,
            status: st,
            error: errorOf(content),
        };
    }
    return null;
}

function metadataResults(metadata) {
    const out = [];
    const seen = new Set();
    if (!metadata || !Array.isArray(metadata.results)) {
        return out;
    }
    for (const item of metadata.results) {
        const result = item && typeof item.url === "string" ? turn.source(item.url) : null;
        if (!result || seen.has(result.url)) {
            continue;
        }
        seen.add(result.url);
        const title = typeof item.title === "string" ? item.title.trim() : "";
        result.title = title !== "" && title !== result.url ? title : null;
        out.push(result);
    }
    return out;
}

function executeSteps(content) {
    if (status(content) == null) {
        return [];
    }
    const meta = content.state.metadata;
    if (!meta || !Array.isArray(meta.toolCalls)) {
        return [];
    }
    const parentId = typeof content.id === "string" ? content.id : "";
    const steps = [];
    for (let i = 0; i < meta.toolCalls.length; i++) {
        const call = meta.toolCalls[i];
        if (!call || (call.tool !== "websearch" && call.tool !== "webfetch")) {
            continue;
        }
        const st = call.status === "interrupted" ? "error" : call.status;
        if (st !== "running" && st !== "completed" && st !== "error") {
            continue;
        }
        const id = `${parentId}:call:${i}`;
        const args = call.input || {};
        if (call.tool === "websearch") {
            steps.push({
                kind: "search",
                id,
                query: typeof args.query === "string" ? args.query : "",
                status: st,
                results: st === "completed" ? metadataResults(call.metadata) : [],
                error: null,
            });
        } else if (typeof args.url === "string" && !/[\s\x00-\x1f\x7f-\x9f]|\u2026 \[\d+ more chars\]$/.test(args.url)) {
            const s = turn.source(args.url);
            if (s) {
                const [path, query] = pathAndQuery(s.url);
                steps.push({ kind: "fetch", id, source: s, path: path + query, status: st, error: null });
            }
        }
    }
    return steps;
}

turn.sources = function (messages) {
    const steps = [];
    for (const m of messages) {
        if (Array.isArray(m.content)) {
            for (const c of m.content) {
                if (c && c.type === "tool" && c.name === "execute") {
                    for (const inner of executeSteps(c)) {
                        steps.push(inner);
                    }
                    continue;
                }
                const s = step(c);
                if (s) {
                    steps.push(s);
                }
            }
        }
    }
    const seen = new Set();
    const sources = [];
    function add(s) {
        const key = identity(s.url);
        if (!seen.has(key)) {
            seen.add(key);
            sources.push(s);
        }
    }
    for (const s of steps) {
        if (s.kind === "search") {
            for (const r of s.results) {
                add(r);
            }
        } else if (s.status !== "error") {
            add(s.source);
        }
    }
    return { steps, sources };
};

module.exports = turn;
