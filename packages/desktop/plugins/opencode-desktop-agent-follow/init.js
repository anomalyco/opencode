// Desktop's built-in Follow plugin: when the agent edits a file in the routed session, show
// that file live in the session's side panel at the edited lines, like Zed's Follow the Agent.

const plugin = require("@opencode/plugin");
const ui = require("@opencode/ui");

const MAX_FILE_BYTES = 4 * 1024 * 1024;

// The new-side line range the patch's added lines occupy. A hunk with no added lines (a pure
// deletion) points at the first line of its new side.
function changedLines(patch) {
    if (typeof patch !== "string" || patch === "") {
        return null;
    }
    let inHunk = false;
    let newLine = 0;
    let hunkStart = 0;
    let start = 0;
    let end = 0;
    for (const raw of patch.split("\n")) {
        const header = /^@@ -\d+(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(raw);
        if (header) {
            inHunk = true;
            newLine = Number.parseInt(header[1], 10) || 1;
            if (hunkStart === 0) {
                hunkStart = newLine;
            }
            continue;
        }
        if (!inHunk || raw.startsWith("\\")) {
            continue;
        }
        if (raw.startsWith("+")) {
            if (start === 0) {
                start = newLine;
            }
            end = newLine;
            newLine++;
        } else if (raw.startsWith("-")) {
            // The old side only: the new-side line counter stays put.
        } else {
            newLine++;
        }
    }
    if (start === 0 && hunkStart !== 0) {
        return { start: hunkStart, end: hunkStart };
    }
    if (start === 0) {
        return null;
    }
    // Whole-file writes add every line; point at the start of the file, not a huge selection.
    return { start, end: Math.min(end, start + 49) };
}

function resolvePath(path, directory) {
    if (typeof path !== "string" || path === "") {
        return null;
    }
    let p = path.trim();
    if ((p.startsWith('"') && p.endsWith('"')) || (p.startsWith("'") && p.endsWith("'"))) {
        p = p.slice(1, -1);
    }
    if (p === "" || p.startsWith("&") || p.startsWith("/dev/") || p.startsWith("$") || p.startsWith("-")) {
        return null;
    }
    if (p.startsWith("/")) {
        return p.replace(/\/+/g, "/");
    }
    const dir = typeof directory === "string" ? directory.replace(/\/+$/, "") : "";
    return dir ? `${dir}/${p}`.replace(/\/+/g, "/") : p;
}

function shellWritePaths(command, directory) {
    if (typeof command !== "string" || command === "") {
        return [];
    }
    const paths = [];
    const add = (raw) => {
        if (!raw) {
            return;
        }
        const p = resolvePath(raw, directory);
        if (p && !paths.includes(p)) {
            paths.push(p);
        }
    };
    const lines = command.split("\n");
    let heredoc = null;
    for (let i = 0; i < lines.length; i++) {
        const line = lines[i];
        if (heredoc !== null) {
            // Inside a heredoc: a Python script may open files for writing.
            for (const m of line.matchAll(/\bopen\(\s*["']([^"']+)["']\s*,\s*["'][wa]/g)) {
                add(m[1]);
            }
            for (const m of line.matchAll(/\b(?:Path|pathlib\.Path)\(\s*["']([^"']+)["']\s*\)\.write_(?:text|bytes)\(/g)) {
                add(m[1]);
            }
            if (line.trim() === heredoc) {
                heredoc = null;
            }
            continue;
        }
        const start = /<<-?\s*['"]?([A-Za-z_][A-Za-z0-9_]*)['"]?/.exec(line);
        if (start) {
            heredoc = start[1];
        }
        // `> file`, `>> file` (not `2>&1`, not stderr, not /dev).
        for (const m of line.matchAll(/(^|[\s;|&(])(?:1?>>?)\s*("([^"]+)"|'([^']+)'|([^\s;|&<>()]+))/g)) {
            add(m[3] || m[4] || m[5]);
        }
        // `tee [-a] file`
        for (const m of line.matchAll(/(?:^|[\s;|&(])tee\s+(?:-a\s+)?("([^"]+)"|'([^']+)'|([^\s;|&<>()]+))/g)) {
            add(m[2] || m[3] || m[4]);
        }
        // `sed -i ... file`
        const sed = /(?:^|[\s;|&(])sed\s+-i(?:\.\w+)?\s+(.*)$/.exec(line);
        if (sed) {
            const parts = sed[1].split(/\s+/).filter(Boolean);
            add(parts[parts.length - 1]);
        }
        // `cp` / `mv`: the destination is the written path.
        for (const m of line.matchAll(/(?:^|[\s;|&(])(?:cp|mv)\s+(?:-[A-Za-z]+\s+)*(.*)$/g)) {
            const parts = m[1].split(/\s+/).filter(Boolean);
            if (parts.length >= 2) {
                add(parts[parts.length - 1]);
            }
        }
        // `python3 -c "open('file', 'w')..."` or inline Python on the command line.
        for (const m of line.matchAll(/\bopen\(\s*["']([^"']+)["']\s*,\s*["'][wa]/g)) {
            add(m[1]);
        }
        for (const m of line.matchAll(/\b(?:Path|pathlib\.Path)\(\s*["']([^"']+)["']\s*\)\.write_(?:text|bytes)\(/g)) {
            add(m[1]);
        }
    }
    return paths;
}


// Paths targeted by `rm` in a shell command.
function shellDeletePaths(command, directory) {
    if (typeof command !== "string" || command === "") {
        return [];
    }
    const paths = [];
    const lines = command.split("\n");
    let heredoc = null;
    for (const line of lines) {
        if (heredoc !== null) {
            if (line.trim() === heredoc) heredoc = null;
            continue;
        }
        const start = /<<-?\s*['"]?([A-Za-z_][A-Za-z0-9_]*)['"]?/.exec(line);
        if (start) heredoc = start[1];
        const rm = /(?:^|[\s;|&(])rm\s+(?:-[A-Za-z]+\s+)*((?:"[^"]+"|'[^']+'|[^\s;|&<>()]+)(?:\s+(?:"[^"]+"|'[^']+'|[^\s;|&<>()]+))*)/.exec(line);
        if (rm) {
            for (const token of rm[1].match(/"[^"]+"|'[^']+'|[^\s;|&<>()]+/g) || []) {
                const resolved = resolvePath(token, directory);
                if (resolved && !resolved.startsWith("/dev/") && !paths.includes(resolved)) {
                    paths.push(resolved);
                }
            }
        }
    }
    return paths;
}


// Parse a unified diff patch (the edit tool's metadata) into ordered line operations.
function parsePatch(patch) {
    const ops = [];
    let inHunk = false;
    let oldNo = 0;
    let newNo = 0;
    for (const line of String(patch || "").split("\n")) {
        const header = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(line);
        if (header) {
            inHunk = true;
            oldNo = Number.parseInt(header[1], 10) || 1;
            newNo = Number.parseInt(header[2], 10) || 1;
            continue;
        }
        if (!inHunk || line === "" || line.startsWith("\\") || line.startsWith("diff ") || line.startsWith("Index:") || line.startsWith("====")) {
            continue;
        }
        if (line.startsWith("-")) {
            ops.push({ type: "del", oldNo: oldNo++, newNo: 0, text: line.slice(1) });
        } else if (line.startsWith("+")) {
            ops.push({ type: "add", oldNo: 0, newNo: newNo++, text: line.slice(1) });
        } else if (line.startsWith(" ")) {
            ops.push({ type: "same", oldNo: oldNo++, newNo: newNo++, text: line.slice(1) });
        }
    }
    return ops;
}

function numberOps(ops) {
    let oldNo = 1;
    let newNo = 1;
    for (const op of ops) {
        if (op.type === "same") {
            op.oldNo = oldNo++;
            op.newNo = newNo++;
        } else if (op.type === "del") {
            op.oldNo = oldNo++;
            op.newNo = 0;
        } else {
            op.oldNo = 0;
            op.newNo = newNo++;
        }
    }
    return ops;
}

// Diff two texts into same/del/add operations (LCS on the changed middle block).
function diffOps(before, after) {
    const a = (before || "").split("\n");
    const b = (after || "").split("\n");
    let prefix = 0;
    while (prefix < a.length && prefix < b.length && a[prefix] === b[prefix]) {
        prefix++;
    }
    let suffix = 0;
    while (
        suffix < a.length - prefix &&
        suffix < b.length - prefix &&
        a[a.length - 1 - suffix] === b[b.length - 1 - suffix]
    ) {
        suffix++;
    }
    const aMid = a.slice(prefix, a.length - suffix);
    const bMid = b.slice(prefix, b.length - suffix);
    const ops = [];
    for (let i = 0; i < prefix; i++) {
        ops.push({ type: "same", text: a[i] });
    }
    if (aMid.length === 0) {
        for (const text of bMid) {
            ops.push({ type: "add", text });
        }
    } else if (bMid.length === 0) {
        for (const text of aMid) {
            ops.push({ type: "del", text });
        }
    } else if (aMid.length * bMid.length > 40000) {
        for (const text of aMid) {
            ops.push({ type: "del", text });
        }
        for (const text of bMid) {
            ops.push({ type: "add", text });
        }
    } else {
        const n = aMid.length;
        const m = bMid.length;
        const dp = Array.from({ length: n + 1 }, () => new Uint16Array(m + 1));
        for (let i = n - 1; i >= 0; i--) {
            for (let j = m - 1; j >= 0; j--) {
                dp[i][j] = aMid[i] === bMid[j] ? dp[i + 1][j + 1] + 1 : Math.max(dp[i + 1][j], dp[i][j + 1]);
            }
        }
        let i = 0;
        let j = 0;
        while (i < n || j < m) {
            if (i < n && j < m && aMid[i] === bMid[j]) {
                ops.push({ type: "same", text: aMid[i] });
                i++;
                j++;
            } else if (i < n && (j === m || dp[i + 1][j] >= dp[i][j + 1])) {
                ops.push({ type: "del", text: aMid[i++] });
            } else {
                ops.push({ type: "add", text: bMid[j++] });
            }
        }
    }
    for (let i = a.length - suffix; i < a.length; i++) {
        ops.push({ type: "same", text: a[i] });
    }
    return numberOps(ops);
}

function opStats(ops) {
    let added = 0;
    let removed = 0;
    let first = -1;
    let last = -1;
    ops.forEach((op, index) => {
        if (op.type === "add" || op.type === "del") {
            if (op.type === "add") added++;
            else removed++;
            if (first === -1) first = index;
            last = index;
        }
    });
    if (first === -1) {
        return { added, removed, first: 0, last: 0, rangeStart: 1, rangeEnd: 1 };
    }
    let startVal = 0;
    let endVal = 0;
    for (let i = first; i <= last; i++) {
        if (ops[i].type === "add" && ops[i].newNo > 0) {
            if (startVal === 0) startVal = ops[i].newNo;
            endVal = ops[i].newNo;
        }
    }
    if (startVal === 0) {
        // Pure deletion: point at the next new-side line.
        for (let i = last + 1; i < ops.length; i++) {
            if (ops[i].newNo > 0) {
                startVal = ops[i].newNo;
                endVal = startVal;
                break;
            }
        }
    }
    if (startVal === 0) {
        startVal = 1;
        endVal = 1;
    }
    return { added, removed, first, last, rangeStart: startVal, rangeEnd: Math.max(startVal, endVal) };
}

// Group ops into display rows: consecutive changed ops pair deleted lines with added lines
// (modified lines, animated token by token), leftovers stay removed or added rows.
function diffRows(ops) {
    const rows = [];
    let i = 0;
    while (i < ops.length) {
        const op = ops[i];
        if (op.type === "same") {
            rows.push({ kind: "same", text: op.text, newNo: op.newNo });
            i++;
            continue;
        }
        const dels = [];
        const adds = [];
        while (i < ops.length && ops[i].type !== "same") {
            if (ops[i].type === "del") dels.push(ops[i]);
            else adds.push(ops[i]);
            i++;
        }
        const count = Math.max(dels.length, adds.length);
        for (let k = 0; k < count; k++) {
            if (k < dels.length && k < adds.length) {
                rows.push({
                    kind: "mod",
                    oldText: dels[k].text,
                    text: adds[k].text,
                    oldNo: dels[k].oldNo,
                    newNo: adds[k].newNo,
                });
            } else if (k < dels.length) {
                rows.push({ kind: "del", text: dels[k].text, oldNo: dels[k].oldNo });
            } else {
                rows.push({ kind: "add", text: adds[k].text, newNo: adds[k].newNo });
            }
        }
    }
    return rows;
}

// Split a line into words/punctuation with their trailing whitespace, keeping code spacing.
function tokenizeLine(text) {
    const raw = text === "" ? " " : text;
    const parts = raw.match(/\S+\s*|\s+/g) || [raw];
    const occ = new Map();
    return parts.map((token) => {
        const n = occ.get(token) || 0;
        occ.set(token, n + 1);
        return { key: `${token}\u0000${n}`, text: token.replace(/ /g, "\u00a0").replace(/\t/g, "  ") };
    });
}

const KEYWORDS = new Set([
    "const", "let", "var", "function", "return", "if", "else", "for", "while", "class", "new",
    "import", "export", "from", "async", "await", "true", "false", "null", "undefined", "this",
    "typeof", "switch", "case", "break", "continue", "default", "try", "catch", "throw",
    "finally", "extends", "super", "in", "of", "do", "void", "yield", "static", "get", "set",
    "def", "elif", "lambda", "pass", "with", "as", "None", "True", "False", "fn", "pub", "use",
    "struct", "enum", "impl", "match", "type", "interface", "package", "func", "range",
]);

function syntaxColor(tokenText, state) {
    const raw = tokenText.replace(/\u00a0/g, " ");
    const trimmed = raw.trim();
    if (!trimmed) {
        return "text-base";
    }
    if (state.block) {
        if (trimmed.includes("*/")) state.block = false;
        return "text-weaker";
    }
    if (state.comment) {
        return "text-weaker";
    }
    if (trimmed.startsWith("/*")) {
        if (!trimmed.includes("*/")) state.block = true;
        return "text-weaker";
    }
    if (state.lineStart && (trimmed.startsWith("#") || trimmed.startsWith("//"))) {
        state.comment = true;
        return "text-weaker";
    }
    if (trimmed.startsWith("//") || trimmed.startsWith("#")) {
        state.comment = true;
        return "text-weaker";
    }
    if (raw.includes('"') || raw.includes("'") || raw.includes("`")) {
        return "status-success";
    }
    const word = trimmed.replace(/^[^A-Za-z_$]+|[^A-Za-z0-9_$]+$/g, "");
    if (word && KEYWORDS.has(word)) {
        return "text-interactive";
    }
    if (/^[0-9]+(?:\.[0-9]+)?/.test(trimmed)) {
        return "status-warning";
    }
    if (/^[A-Za-z_$][A-Za-z0-9_$]*\($/.test(trimmed) || /^[A-Z][A-Za-z0-9_$]*$/.test(trimmed)) {
        return "markdown-code";
    }
    return "text-base";
}

module.exports = plugin.defineWindow((ctx) => {
    const I18n = ctx.GetService("I18n");
    const Store = ctx.GetService("Store");
    const Sessions = ctx.GetService("Sessions");
    const Server = ctx.GetService("Server");
    const Layout = ctx.GetService("Layout");
    const Process = ctx.GetService("Process");
    const enabled = Store.SessionValue("enabled", false);
    const changed = ctx.CreateSignal();
    // Tool calls in flight: `session.tool.called` carries the path for write/edit results whose
    // success metadata has no patch (`write` has none; `edit` normally carries files), and the
    // command for a shell call.
    const calls = new Map();
    // Snapshots of files read before a write/shell call runs, so the first edit of an existing
    // file diffs against its real previous content.
    const baselines = new Map();
    // Per-session latest edit shown in the Follow panel: the file's text as read from disk and
    // the edited line range highlighted in it.
    const edits = new Map();

    function setEnabled(sessionId, value) {
        if (typeof sessionId !== "string" || sessionId === "") {
            return;
        }
        const on = value === true;
        enabled.Set(sessionId, on);
        if (on) {
            Layout.OpenPanel("edits", { sessionId });
        } else {
            Layout.ClosePanel("edits", { sessionId });
        }
        changed.Fire();
    }

    // The routed session to follow for `sessionId`: itself, or an ancestor chain that reaches it
    // (a subagent's edits land in its parent's workspace).
    function routedFor(sessionId) {
        const routed = Sessions.Routed();
        if (!routed) {
            return null;
        }
        if (sessionId === routed.id) {
            return routed;
        }
        let session = Sessions.Get(sessionId);
        for (let i = 0; session && i < 8; i++) {
            if (session.parentId === routed.id) {
                return routed;
            }
            session = session.parentId ? Sessions.Get(session.parentId) : null;
        }
        return null;
    }

    function stateFor(sessionId) {
        let state = edits.get(sessionId);
        if (!state) {
            state = {
                path: "",
                start: 1,
                end: 1,
                before: "",
                after: "",
                ops: [],
                added: 0,
                removed: 0,
                version: 0,
                readToken: 0,
                deleted: false,
            };
            edits.set(sessionId, state);
        }
        return state;
    }

    function bump(sessionId, state) {
        state.version = (state.version || 0) + 1;
        changed.Fire();
        Layout.OpenPanel("edits", { sessionId });
    }

    function readText(path) {
        return new Promise((resolve) => {
            task.spawn(async () => {
                const res = await Process.RunAsync({
                    program: "head",
                    args: ["-c", String(MAX_FILE_BYTES), "--", path],
                    timeout: 5,
                });
                resolve(res && res.ok ? res.stdout : null);
            });
        });
    }

    function snapshotBaseline(path) {
        if (!path || baselines.has(path)) {
            return;
        }
        baselines.set(path, readText(path));
        while (baselines.size > 64) {
            baselines.delete(baselines.keys().next().value);
        }
    }

    // Reads `path` off disk (outside the workspace included) and updates the live diff.
    // `patch` is the edit tool's unified diff; write/shell changes diff against the previous
    // text seen for the same path (or an empty file on first sight).
    function showFile(session, path, lines, patch) {
        if (typeof path !== "string" || path === "") {
            return false;
        }
        const state = stateFor(session.id);
        const token = ++state.readToken;
        const targetPath = path;
        task.spawn(async () => {
            const res = await Process.RunAsync({
                program: "head",
                args: ["-c", String(MAX_FILE_BYTES), "--", targetPath],
                timeout: 5,
            });
            if (!res || !res.ok) {
                return;
            }
            const current = edits.get(session.id);
            if (!current || current.readToken !== token) {
                return;
            }
            const after = res.stdout;
            let before = current.path === targetPath ? current.after : null;
            if (before === null) {
                const snap = baselines.get(targetPath);
                if (snap) {
                    before = await snap;
                    baselines.delete(targetPath);
                }
            }
            if (before === null) before = "";
            const ops =
                typeof patch === "string" && patch !== ""
                    ? parsePatch(patch)
                    : diffOps(before, after);
            if (ops.length === 0) {
                return;
            }
            const stats = opStats(ops);
            const range = lines || { start: stats.rangeStart, end: stats.rangeEnd };
            current.path = targetPath;
            current.deleted = false;
            current.before = before;
            current.after = after;
            current.ops = ops;
            current.added = stats.added;
            current.removed = stats.removed;
            current.start = range.start;
            current.end = range.end;
            bump(session.id, current);
        });
        return true;
    }

    // Shows a file removed by a shell command as a deletion diff from the last text seen.
    function showDeleted(session, path) {
        if (typeof path !== "string" || path === "") {
            return false;
        }
        const state = stateFor(session.id);
        const token = ++state.readToken;
        task.spawn(async () => {
            const current = edits.get(session.id);
            if (!current || current.readToken !== token) {
                return;
            }
            let before = current.path === path ? current.after : null;
            if (before === null) {
                const snap = baselines.get(path);
                if (snap) {
                    before = await snap;
                    baselines.delete(path);
                }
            }
            if (before === null) before = "";
            const ops = before === "" ? [] : diffOps(before, "");
            const stats = opStats(ops);
            current.path = path;
            current.deleted = true;
            current.before = before;
            current.after = "";
            current.ops = ops;
            current.added = 0;
            current.removed = stats.removed;
            current.start = 1;
            current.end = 1;
            bump(session.id, current);
        });
        return true;
    }

    Server.OnEvent("session.tool.called").Connect((event) => {
        const data = event && event.data;
        if (!data || typeof data.id !== "string") {
            return;
        }
        const routed = routedFor(data.sessionID);
        if (!routed || !enabled.Get(routed.id)) {
            return;
        }
        const input = data.input && typeof data.input === "object" ? data.input : {};
        const entry = {};
        if (typeof input.path === "string" && input.path !== "") {
            entry.path = input.path;
        }
        if (typeof input.command === "string" && input.command !== "") {
            entry.command = input.command;
        }
        if (typeof input.path === "string" && input.path !== "") {
            snapshotBaseline(input.path);
        }
        if (typeof input.command === "string" && input.command !== "") {
            for (const written of shellWritePaths(input.command, routed.directory)) {
                snapshotBaseline(written);
            }
            entry.deletes = shellDeletePaths(input.command, routed.directory);
            for (const deleted of entry.deletes) {
                snapshotBaseline(deleted);
            }
            if (entry.deletes.length > 0) {
                entry.command = input.command;
            }
        }
        if (entry.path || entry.command) {
            calls.set(data.id, entry);
            while (calls.size > 128) {
                calls.delete(calls.keys().next().value);
            }
        }
    });

    Server.OnEvent("session.tool.success").Connect((event) => {
        const data = event && event.data;
        if (!data || typeof data.sessionID !== "string") {
            return;
        }
        const call = typeof data.id === "string" ? calls.get(data.id) : null;
        if (typeof data.id === "string") {
            calls.delete(data.id);
        }
        const session = routedFor(data.sessionID);
        if (!session || !enabled.Get(session.id)) {
            return;
        }
        const files = data.metadata && Array.isArray(data.metadata.files) ? data.metadata.files : [];
        for (const file of files) {
            if (!file || typeof file.file !== "string") {
                continue;
            }
            const lines = changedLines(file.patch);
            if (lines && showFile(session, file.file, lines, file.patch)) {
                return;
            }
        }
        // A created or fully rewritten file (`write`): its result carries no patch; show the top.
        if (call && call.path) {
            if (showFile(session, call.path, null, null)) {
                return;
            }
        }
        // Files a shell command wrote or removed.
        if (call && call.command) {
            const written = shellWritePaths(call.command, session.directory);
            if (written.length > 0) {
                const target = written[written.length - 1];
                showFile(session, target, null, null);
                return;
            }
            if (Array.isArray(call.deletes) && call.deletes.length > 0) {
                showDeleted(session, call.deletes[call.deletes.length - 1]);
            }
        }
    });

    ctx.Disposing.Connect(() => {
        edits.clear();
        calls.clear();
    });

    ctx.AddPanel({
        id: "edits",
        title: I18n.T("panel.title"),
        icon: "review",
        launcher: false,
        render(view, props) {
            const state = edits.get(props.sessionId);
            const changes = changed.Version();
            const version = state ? state.version : 0;
            return view.Memo(
                "follow-edits",
                `${props.sessionId}:${state ? state.path : ""}:${state ? state.start : 0}:${state ? state.end : 0}:${changes}:${version}`,
                () => {
                    const hasFile = Boolean(state && state.ops && state.ops.length > 0);
                    if (!hasFile) {
                        return ui.col({ w: "full", h: "full", pad: 16, align: "center", justify: "center" }, [
                            ui.text(I18n.T("panel.waiting"), { size: 13, color: "text-weak", wrap: true }),
                        ]);
                    }
                    const tokenNodes = (text) => {
                        const tokens = tokenizeLine(text);
                        const st = { comment: false, block: false, lineStart: true };
                        return tokens.map((token) => {
                            const color = syntaxColor(token.text, st);
                            st.lineStart = false;
                            return ui.row(
                                {
                                    key: `tok:${token.key}`,
                                    align: "start",
                                    shrink: true,
                                    layout: true,
                                    enter: "slide-up spring:0.3:0",
                                    exit: "slide-up spring:0.3:0",
                                },
                                [
                                    ui.text(token.text, {
                                        size: 13,
                                        color,
                                        mono: true,
                                    }),
                                ]
                            );
                        });
                    };
                    const buildRow = (row) => {
                        const isAdd = row.kind === "add";
                        const isDel = row.kind === "del";
                        const isMod = row.kind === "mod";
                        const fill = isAdd || isMod ? "status-success-bg" : isDel ? "status-danger-bg" : undefined;
                        const prefix = isAdd || isMod ? "+" : isDel ? "-" : " ";
                        const lineNo = isAdd || isMod ? row.newNo : isDel ? row.oldNo : row.newNo;
                        const key = isDel ? `del:${row.oldNo}` : `line:${row.newNo}`;
                        const gutter = [
                            ui.text(prefix, {
                                size: 12,
                                color: isAdd || isMod ? "status-success" : isDel ? "status-danger" : "text-weaker",
                                mono: true,
                                w: 10,
                            }),
                            ui.text(String(lineNo || ""), {
                                size: 12,
                                color: "text-weaker",
                                mono: true,
                                w: 36,
                                textAlign: "end",
                            }),
                        ];
                        return ui.row(
                            {
                                key,
                                w: "full",
                                px: 8,
                                py: 1,
                                gap: 8,
                                align: "start",
                                fill,
                                layout: true,
                                enter: isAdd ? "slide-down spring:0.3:0" : undefined,
                                exit: isDel ? "slide-up spring:0.3:0" : undefined,
                            },
                            [
                                ...gutter,
                                ui.row(
                                    { w: "full", grow: 1, wrap: true, gap: 0, align: "start", layout: true },
                                    tokenNodes(row.text)
                                ),
                            ]
                        );
                    };
                    const renderFile = (data) => {
                        const start = Math.max(1, data.start);
                        const end = Math.max(start, data.end);
                        const rangeText =
                            start === end
                                ? I18n.T("panel.line", { line: start })
                                : I18n.T("panel.lines", { start, end });
                        const header = ui.row({ w: "full", h: 34, px: 12, gap: 8, align: "center", fill: "surface-1" }, [
                            ui.text(data.path, { size: 13, weight: "semibold", noWrap: true, truncate: true }),
                            ui.spacer(),
                            ui.text(`+${data.added} -${data.removed}`, { size: 12, color: "text-weak" }),
                            ui.text(rangeText, { size: 12, color: "text-weak" }),
                        ]);
                        const allRows = diffRows(data.ops);
                        let lastChanged = 0;
                        for (let i = 0; i < allRows.length; i++) {
                            if (allRows[i].kind !== "same") lastChanged = i;
                        }
                        const listNode = ui.virtualList({
                            key: `follow-diff:${data.path}`,
                            w: "full",
                            grow: 1,
                            count: allRows.length,
                            estimatedRowHeight: 24,
                            version: `${data.version || 0}:${data.path}`,
                            rowKey: (index) => {
                                const row = allRows[index];
                                return row.kind === "del" ? `del:${row.oldNo}` : `line:${row.newNo}`;
                            },
                            scrollToIndex: Math.min(Math.max(0, lastChanged), Math.max(0, allRows.length - 1)),
                            renderRow: (index) => buildRow(allRows[index]),
                        });
                        if (data.deleted && allRows.length === 0) {
                            return ui.col({ w: "full", h: "full" }, [
                                header,
                                ui.col({ w: "full", grow: 1, pad: 16, align: "center", justify: "center" }, [
                                    ui.text(I18n.T("panel.deleted"), { size: 13, color: "text-weak" }),
                                ]),
                            ]);
                        }
                        return ui.col({ w: "full", h: "full" }, [header, listNode]);
                    };
                    if (!hasFile) {
                        return ui.col({ w: "full", h: "full", pad: 16, align: "center", justify: "center" }, [
                            ui.text(I18n.T("panel.waiting"), { size: 13, color: "text-weak", wrap: true }),
                        ]);
                    }
                    // Host presence transitions (Rune's own spring/slide system) move the old file
                    // out to the left and the new one in from the right on the app's SIDE_SPRING.
                    return ui.col({ w: "full", h: "full", clip: true }, [
                        ui.col(
                            {
                                key: `file:${state.path}`,
                                w: "full",
                                h: "full",
                                enter: "slide-right spring:0.3:0",
                                exit: "slide-left spring:0.3:0",
                                layout: true,
                            },
                            [renderFile(state)]
                        ),
                    ]);
                }
            );
        },
    });

    ctx.AddComposerPill({
        id: "follow",
        order: 20,
        show(props) {
            const on = enabled.Get(props.sessionId);
            return {
                label: I18n.T(on ? "pill.following" : "pill.follow"),
                title: I18n.T(on ? "pill.title.on" : "pill.title.off"),
                icon: "bullseye",
                tone: on ? "accent" : undefined,
            };
        },
        run(props) {
            setEnabled(props.sessionId, !enabled.Get(props.sessionId));
        },
    });

    ctx.AddCommand({
        id: "toggle",
        title: I18n.T("command.toggle"),
        description: I18n.T("command.description"),
        keywords: "follow agent zed edits lines files side panel",
        section: "session",
        requiresSession: true,
        run() {
            const routed = Sessions.Routed();
            if (routed) {
                setEnabled(routed.id, !enabled.Get(routed.id));
            }
            return null;
        },
    });
});
