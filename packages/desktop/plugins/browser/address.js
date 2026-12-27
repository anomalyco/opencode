// Browser address bar omnibox state machine matching upstream `UP-106` (`#65073`,
// `packages/gui-plugins/src/browser/address-machine.ts` and `address.ts`).
//
// Explicit state machine:
// - `Edit`: `"rest"` | `"editing"` (with explicit `List`: `"following"` | `"held"` | `"closed"`).
// - Chrome omnibox row order: first row is what Enter opens (`page` when prefix-completed,
//   `search` for search queries, or `address` for URLs), followed by search (if not first) and
//   ranked history pages from `history.sqlite` merged with the window's recent visits.
// - Arrow/Tab cycling holds rows and writes each row's text into the editor (`set-text` effect).
// - Escape unwinds one layer at a time: held row -> following -> closed list -> restore URL -> blur.
// - Shift+Delete (or clicking a row's forget button) removes a history page from SQLite + recent.

const history = require("./history");

const address = {};

address.SUGGESTIONS = 5;
address.HISTORY_ANSWER = 8;
address.HINT_MAX_LENGTH = 48;
address.NEW_TAB_ID = "__new_tab__";
address.BLANK_EPOCH = Object.freeze({ url: "", loading: false, settled: 0, followed: 0, rejected: 0, moved: 0 });

address.initial = function () {
    return { asked: 0, edit: { status: "rest" }, holds: {} };
};

const SELECT = { type: "select" };
const BLUR = { type: "blur" };
const PREPARE = { type: "prepare" };
const FOLLOWING = { type: "following" };
const CLOSED = { type: "closed" };

address.parts = function (url) {
    const schemeMatch = /^[A-Za-z][A-Za-z0-9+.-]*:\/\//.exec(url);
    const scheme = schemeMatch ? schemeMatch[0] : "";
    const rest = url.slice(scheme.length);
    const hostMatch = /^[^/?#]*/.exec(rest);
    const host = hostMatch ? hostMatch[0] : rest;
    return [scheme, host, rest.slice(host.length)];
};

address.loopback = function (host) {
    const h = host.toLowerCase();
    return (
        h === "localhost" ||
        h === "[::1]" ||
        h === "::1" ||
        h === "[::]" ||
        h === "::" ||
        h === "0.0.0.0" ||
        /^127\.\d+\.\d+\.\d+$/.test(h) ||
        h.endsWith(".localhost")
    );
};

address.searches = function (input) {
    const value = input.trim();
    const lower = value.toLowerCase();
    if (
        value === "" ||
        /^about:\S*$/.test(lower) ||
        /^data:\S*$/.test(lower) ||
        /^javascript:\S*$/.test(lower) ||
        /^blob:\S*$/.test(lower) ||
        /^file:\S*$/.test(lower)
    ) {
        return false;
    }
    if (lower.startsWith("file://")) {
        return !/^[A-Za-z][A-Za-z0-9+.-]*:\/\/\S+/.test(value);
    }
    if (/^[A-Za-z][A-Za-z0-9+.-]*:\/\//.test(value)) {
        return !/^[A-Za-z][A-Za-z0-9+.-]*:\/\/[^/?#\s]+/.test(value);
    }
    if (/\s/.test(value)) {
        return true;
    }
    const hostMatch = /^[^/?#]*/.exec(value);
    const host = hostMatch ? hostMatch[0] : "";
    if (host.includes("@")) {
        return true;
    }
    const named =
        /^localhost:?\d*$/.test(host.toLowerCase()) ||
        /^\[[0-9A-Fa-f:.]+\]:?\d*$/.test(host) ||
        /:\d+$/.test(host) ||
        /^[^.]+\.[^.]/.test(host);
    return !named;
};

function encodeQuery(text) {
    return encodeURIComponent(text).replace(/[!'()*]/g, (c) => `%${c.charCodeAt(0).toString(16).toUpperCase()}`);
}

address.searchUrl = function (text) {
    return `https://www.google.com/search?q=${encodeQuery(text)}`;
};

address.resolveUrl = function (input) {
    const trimmed = input.trim();
    if (trimmed === "") {
        return "about:blank";
    }
    if (/^:\d+([/?#].*)?$/.test(trimmed)) {
        return `http://localhost${trimmed}`;
    }
    if (address.searches(trimmed)) {
        return address.searchUrl(trimmed);
    }
    if (
        /^[A-Za-z][A-Za-z0-9+.-]*:\/\//.test(trimmed) ||
        /^(?:about|data|javascript|blob|file):\S*$/i.test(trimmed)
    ) {
        return trimmed;
    }
    const hostMatch = /^[^/?#]*/.exec(trimmed);
    const host = hostMatch ? hostMatch[0] : "";
    const bracketed = /^\[[^\]]*\]/.exec(host);
    const bare = /^[^:]*/.exec(host);
    const name = (bracketed ? bracketed[0] : null) ?? (bare ? bare[0] : host);
    const scheme = address.loopback(name) ? "http://" : "https://";
    return `${scheme}${trimmed}`;
};

address.rowText = function (row) {
    if (row.type === "page") {
        return history.filled(row.url);
    }
    return row.text;
};

address.fold = function (previous, url, loading, rejected) {
    if (previous == null) {
        return { url, loading, settled: 0, followed: 0, rejected, moved: 0 };
    }
    const settled = previous.loading && !loading ? previous.settled + 1 : previous.settled;
    const followed = url !== previous.url || settled !== previous.settled ? previous.followed + 1 : previous.followed;
    const moved =
        url !== previous.url || loading !== previous.loading || rejected !== previous.rejected
            ? previous.moved + 1
            : previous.moved;
    return { url, loading, settled, followed, rejected, moved };
};

function activeHold(state, tab, epoch) {
    const hold = Object.prototype.hasOwnProperty.call(state.holds, tab) ? state.holds[tab] : null;
    if (hold && hold.followed === epoch.followed && hold.rejected === epoch.rejected) {
        return hold;
    }
    return null;
}

// Chrome omnibox row ordering (`address-machine.ts::listRows`).
function listRows(text, pages, completing) {
    const typed = text.trim();
    if (typed === "") {
        return [];
    }
    const searchRow = { type: "search", text: typed, url: address.searchUrl(typed) };
    const pageRows = [];
    for (const p of pages) {
        pageRows.push({ type: "page", page: p, url: p.url });
    }
    const lead = pages[0];
    if (lead != null && (lead.completion === "" || (completing && lead.completion != null))) {
        const out = [pageRows[0], searchRow];
        for (let i = 1; i < pageRows.length; i++) {
            out.push(pageRows[i]);
        }
        return out;
    }
    if (address.searches(typed)) {
        return [searchRow, ...pageRows];
    }
    return [{ type: "address", text: typed, url: address.resolveUrl(typed) }, searchRow, ...pageRows];
}

function computeRows(edit, visits) {
    if (edit.status !== "editing" || !edit.typed) {
        return [];
    }
    if (edit.list.type === "held") {
        return edit.list.rows;
    }
    return listRows(edit.text, history.suggestMerged(edit.text, visits, edit.answer, address.SUGGESTIONS), edit.completing);
}

function isListed(edit, rows) {
    return edit.status === "editing" && edit.typed && edit.list.type !== "closed" && rows.length > 0;
}

function chosenRow(edit, rows) {
    if (edit.status !== "editing" || !isListed(edit, rows)) {
        return [null, -1];
    }
    const line = edit.list.type === "held" ? edit.list.line : 0;
    return [rows[line] ?? null, line];
}

function completionSuffix(edit, rows) {
    if (edit.status !== "editing" || !edit.typed || edit.list.type !== "following" || !edit.completing) {
        return "";
    }
    const first = rows[0];
    if (first != null && first.type === "page" && first.page.completion != null) {
        return first.page.completion;
    }
    return "";
}

function selecting(edit, visits) {
    if (edit.status === "editing" && completionSuffix(edit, computeRows(edit, visits)) !== "") {
        return [{ type: "select-completion", start: edit.text.length }];
    }
    return [];
}

function typedText(state, tab, epoch) {
    const edit = state.edit;
    if (edit.status === "editing" && edit.tab === tab) {
        return edit.text;
    }
    const hold = activeHold(state, tab, epoch);
    return hold ? hold.text : epoch.url;
}

function navigate(state, tab, url, epoch, typed) {
    const holds = { ...state.holds };
    holds[tab] = {
        text: url === "about:blank" ? "" : url,
        followed: epoch.followed,
        rejected: epoch.rejected,
        moved: epoch.moved,
    };
    return [
        { asked: state.asked, edit: { status: "rest" }, holds },
        [{ type: "navigate", tab, url, typed }, BLUR],
    ];
}

address.step = function (state, event) {
    const edit = state.edit;
    if (event.type === "focused") {
        if (edit.status === "editing" && edit.tab === event.tab) {
            return [state, []];
        }
        const hold = activeHold(state, event.tab, event.epoch);
        const text = hold ? hold.text : event.epoch.url;
        const asked = state.asked + 1;
        return [
            {
                asked,
                edit: {
                    status: "editing",
                    tab: event.tab,
                    text,
                    typed: false,
                    list: FOLLOWING,
                    answer: [],
                    completing: false,
                },
                holds: state.holds,
            },
            [SELECT, PREPARE],
        ];
    } else if (event.type === "blurred") {
        if (edit.status !== "editing") {
            return [state, []];
        }
        return [{ asked: state.asked, edit: { status: "rest" }, holds: state.holds }, []];
    } else if (event.type === "input") {
        if (edit.status !== "editing") {
            return [state, []];
        }
        const asked = state.asked + 1;
        const trimmed = event.value.trim();
        const searching = trimmed !== "";
        const nextEdit = {
            status: "editing",
            tab: edit.tab,
            text: event.value,
            typed: true,
            list: FOLLOWING,
            answer: searching ? edit.answer : [],
            completing: !event.deleting,
        };
        const effects = [];
        if (searching) {
            effects.push({ type: "ask", attempt: asked, query: event.value });
        }
        for (const eff of selecting(nextEdit, event.visits)) {
            effects.push(eff);
        }
        return [{ asked, edit: nextEdit, holds: state.holds }, effects];
    } else if (event.type === "answered") {
        if (edit.status !== "editing" || event.attempt !== state.asked || edit.list.type === "held") {
            return [state, []];
        }
        const nextEdit = {
            status: "editing",
            tab: edit.tab,
            text: edit.text,
            typed: edit.typed,
            list: edit.list,
            answer: event.pages,
            completing: edit.completing,
        };
        return [{ asked: state.asked, edit: nextEdit, holds: state.holds }, selecting(nextEdit, event.visits)];
    } else if (event.type === "forget") {
        if (edit.status !== "editing") {
            if (event.url != null && event.url !== "") {
                return [state, [{ type: "forget", url: event.url }]];
            }
            return [state, []];
        }
        const rows = computeRows(edit, event.visits);
        let targetUrl = event.url;
        const line = edit.list.type === "held" ? edit.list.line : 0;
        if (targetUrl == null) {
            const picked = isListed(edit, rows) ? rows[line] : null;
            if (picked == null || picked.type !== "page") {
                return [state, []];
            }
            targetUrl = picked.url;
        }
        const forgetUrl = targetUrl;
        const forgetKey = history.pageKey(forgetUrl);
        const forgetHostMatch = /^([^/?#]+)/.exec(history.bare(forgetUrl));
        const forgetHost = forgetHostMatch ? forgetHostMatch[1] : null;
        let remainingPages = [];
        let otherOnHost = false;
        for (const r of rows) {
            if (r.type === "page") {
                const rk = history.pageKey(r.url);
                if (r.url !== forgetUrl && (forgetKey == null || rk !== forgetKey)) {
                    const rhMatch = /^([^/?#]+)/.exec(history.bare(r.url));
                    const rh = rhMatch ? rhMatch[1] : null;
                    if (forgetHost != null && rh === forgetHost && rk !== forgetHost.toLowerCase()) {
                        otherOnHost = true;
                    }
                    remainingPages.push(r.page);
                }
            }
        }
        if (forgetHost != null && !otherOnHost) {
            const hostKey = forgetHost.toLowerCase();
            const pruned = [];
            for (const p of remainingPages) {
                if (history.pageKey(p.url) !== hostKey || p.title !== "") {
                    pruned.push(p);
                }
            }
            remainingPages = pruned;
        }
        const nextAnswer = [];
        for (const p of edit.answer) {
            const pk = history.pageKey(p.url);
            if (p.url !== forgetUrl && (forgetKey == null || pk !== forgetKey)) {
                nextAnswer.push(p);
            }
        }
        const left = listRows(edit.text, remainingPages, edit.completing);
        const nextLine = Math.max(0, Math.min(line, left.length - 1));
        const nextList = left.length > 0 ? { type: "held", rows: left, line: nextLine } : CLOSED;
        const nextEdit = {
            status: "editing",
            tab: edit.tab,
            text: edit.text,
            typed: edit.typed,
            list: nextList,
            answer: nextAnswer,
            completing: edit.completing,
        };
        return [{ asked: state.asked, edit: nextEdit, holds: state.holds }, [{ type: "forget", url: forgetUrl }]];
    } else if (event.type === "key") {
        if (edit.status !== "editing") {
            return [state, []];
        }
        const rows = computeRows(edit, event.visits);
        const open = isListed(edit, rows);
        if (event.key === "Escape") {
            if (edit.list.type === "held") {
                const nextEdit = {
                    status: "editing",
                    tab: edit.tab,
                    text: edit.text,
                    typed: edit.typed,
                    list: FOLLOWING,
                    answer: edit.answer,
                    completing: edit.completing,
                };
                return [{ asked: state.asked, edit: nextEdit, holds: state.holds }, selecting(nextEdit, event.visits)];
            }
            if (open) {
                const nextEdit = {
                    status: "editing",
                    tab: edit.tab,
                    text: edit.text,
                    typed: edit.typed,
                    list: CLOSED,
                    answer: edit.answer,
                    completing: edit.completing,
                };
                return [{ asked: state.asked, edit: nextEdit, holds: state.holds }, []];
            }
            if (!edit.typed) {
                return [{ asked: state.asked, edit: { status: "rest" }, holds: state.holds }, [BLUR]];
            }
            const hold = activeHold(state, edit.tab, event.epoch);
            const restored = hold ? hold.text : event.epoch.url;
            const asked = state.asked + 1;
            const nextEdit = {
                status: "editing",
                tab: edit.tab,
                text: restored,
                typed: false,
                list: FOLLOWING,
                answer: [],
                completing: false,
            };
            return [{ asked, edit: nextEdit, holds: state.holds }, [{ type: "set-text", text: restored }, SELECT]];
        }
        if (event.key === "Shift+Delete" || event.key === "Shift+Backspace") {
            return address.step(state, { type: "forget", url: null, visits: event.visits });
        }
        if (!open) {
            if (event.key === "Tab" || event.key === "Shift+Tab" || edit.text.trim() === "") {
                return [state, []];
            }
            const asked = state.asked + 1;
            const nextEdit = {
                status: "editing",
                tab: edit.tab,
                text: edit.text,
                typed: true,
                list: FOLLOWING,
                answer: edit.answer,
                completing: edit.typed && edit.completing,
            };
            const effects = [{ type: "ask", attempt: asked, query: edit.text }];
            for (const eff of selecting(nextEdit, event.visits)) {
                effects.push(eff);
            }
            return [{ asked, edit: nextEdit, holds: state.holds }, effects];
        }
        const line = edit.list.type === "held" ? edit.list.line : 0;
        const by = event.key === "ArrowDown" || event.key === "Tab" ? 1 : -1;
        const nextLine = (line + by + rows.length) % rows.length;
        const picked = rows[nextLine];
        const nextEdit = {
            status: "editing",
            tab: edit.tab,
            text: edit.text,
            typed: edit.typed,
            list: { type: "held", rows, line: nextLine },
            answer: edit.answer,
            completing: edit.completing,
        };
        return [
            { asked: state.asked, edit: nextEdit, holds: state.holds },
            [{ type: "set-text", text: address.rowText(picked) }],
        ];
    } else if (event.type === "submitted") {
        const rows = computeRows(edit, event.visits);
        const [picked] = chosenRow(edit, rows);
        if (picked != null) {
            return navigate(state, event.tab, picked.url, event.epoch, true);
        }
        const text = typedText(state, event.tab, event.epoch).trim();
        if (text !== "") {
            return navigate(state, event.tab, text, event.epoch, true);
        }
        return [{ asked: state.asked, edit: { status: "rest" }, holds: state.holds }, [BLUR]];
    } else if (event.type === "navigated") {
        return navigate(state, event.tab, event.url, event.epoch, false);
    } else if (event.type === "page.followed") {
        if (edit.status !== "editing" || edit.tab !== event.tab || edit.typed || edit.list.type !== "following") {
            return [state, []];
        }
        if (activeHold(state, event.tab, event.epoch) != null || edit.text === event.epoch.url) {
            return [state, []];
        }
        const nextEdit = {
            status: "editing",
            tab: edit.tab,
            text: event.epoch.url,
            typed: false,
            list: edit.list,
            answer: edit.answer,
            completing: false,
        };
        return [{ asked: state.asked, edit: nextEdit, holds: state.holds }, [SELECT]];
    } else {
        return [state, []];
    }
};

address.view = function (state, tab, epoch, visits) {
    const edit = state.edit;
    const editing = edit.status === "editing" && edit.tab === tab;
    const rows = editing ? computeRows(edit, visits) : [];
    const shown = editing && isListed(edit, rows);
    let picked = null;
    let active = -1;
    if (shown) {
        [picked, active] = chosenRow(edit, rows);
    }
    const completed = editing ? completionSuffix(edit, rows) : "";
    let fieldText;
    if (editing && edit.status === "editing" && edit.list.type === "held" && picked != null) {
        fieldText = address.rowText(picked);
    } else {
        fieldText = typedText(state, tab, epoch) + completed;
    }
    const hold = Object.prototype.hasOwnProperty.call(state.holds, tab) ? state.holds[tab] : null;
    return {
        editing,
        field: fieldText,
        query: editing && edit.status === "editing" ? edit.text : "",
        typed: editing && edit.status === "editing" && edit.typed,
        listed: shown,
        rows,
        active,
        chosen: picked,
        completion: completed,
        completing: editing && edit.status === "editing" && edit.typed && edit.list.type === "following" && edit.completing,
        navigating: hold != null && hold.moved === epoch.moved,
    };
};

module.exports = address;
