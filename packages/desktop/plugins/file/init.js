// Desktop's built-in file plugin (`packages/gui-plugins/src/file`): a session's file tabs in its
// side region (`file:open`, the Open file launcher, and `file://<path>`, one per open file), Open
// file (Ctrl+Alt+P, ^?P on macOS) and the + menu's Open file row, and the narrow window's Files
// view. The tree, the files and their code come from the host's file engine (`Workspace`); the
// change letters from `review.changes` when provided, else directly from host `Diff.Files`.

const plugin = require("@opencode/plugin");
const panel = require("./panel");

// The panel's id: its tabs key as `file:<instance>`, as Desktop's.
const PANEL = "main";

// `raw` outside `dir` as the absolute path Files reads it by, `..` resolved (`../notes.md`,
// `/tmp/out.log`, `C:\notes.md`); null for a UNC or drive-relative path, for a relative one
// against a folder that isn't rooted locally (a UNC share), and for the folder itself or a
// root. The host checks it again.
function outsidePath(raw, dir) {
    const norm = raw.replace(/\\/g, "/");
    if (norm.trim() === "") {
        return null;
    }
    const rooted = (norm.startsWith("/") && !norm.startsWith("//")) || /^[A-Za-z]:\//.test(norm);
    const folder = normalize(dir.replace(/\\/g, "/"));
    if (!rooted && (norm.startsWith("//") || /^[A-Za-z]:/.test(norm) || folder == null)) {
        return null;
    }
    const path = normalize(rooted ? norm : `${folder.replace(/\/$/, "")}/${norm}`);
    return path == null || path === folder || path.endsWith("/") ? null : path;
}

// `path` (`/` separators) with `.` and `..` resolved under its root, `/` or `C:/` (`C:` too);
// null for one with no such root (UNC, drive-relative, relative). The root alone stays `/` or `C:/`.
function normalize(path) {
    const drive = /^[A-Za-z]:(\/|$)/.test(path);
    if (!drive && (!path.startsWith("/") || path.startsWith("//"))) {
        return null;
    }
    const root = drive ? `${path.slice(0, 2)}/` : "/";
    const parts = [];
    for (const part of path.slice(drive ? 2 : 1).split("/")) {
        if (part === "..") {
            parts.pop();
        } else if (part !== "" && part !== ".") {
            parts.push(part);
        }
    }
    return root + parts.join("/");
}

module.exports = plugin.defineWindow((ctx) => {
    const I18n = ctx.GetService("I18n");
    const Sessions = ctx.GetService("Sessions");
    const Layout = ctx.GetService("Layout");
    const App = ctx.GetService("App");
    const Workspace = ctx.GetService("Workspace");
    const Diff = ctx.GetService("Diff");
    const Contracts = ctx.GetService("Contracts");
    const env = {
        I18n,
        Layout,
        Workspace,
        Diff,
        changes: Contracts.Use("review.changes"),
        // Editor 0 of the built-in `file` plugin: synced by host `open_file_picker` prefills.
        filter: ctx.CreateEditor(""),
    };

    // Opens the Open file launcher in the routed session's side region with a clean filter and
    // focuses it (`openPicker`): the one tab Desktop's narrow screens keep.
    function browse(sid) {
        const session = sid ? Sessions.Get(sid) : Sessions.Routed();
        if (session == null) {
            return;
        }
        env.filter.SetText("");
        Layout.OpenPanel(PANEL, { sessionId: session.id, instance: panel.OPEN });
        env.filter.Focus();
    }

    // Enter in the filter opens the file it found first, kept (`onSelectPermanent`); the filter
    // keeps its text.
    env.filter.Submitted.Connect((text) => {
        const session = Sessions.Routed();
        const first = session ? panel.found(env, session.directory, text) : null;
        if (session && first) {
            panel.open(env, session.id, first);
        }
    });

    ctx.AddPanel({
        id: PANEL,
        title: I18n.T("command.open"),
        icon: "file-tree",
        launcher: false,
        list(sid, open) {
            return panel.tabs(env, sid, open);
        },
        mobile: { title: I18n.T("mobile.title"), order: 20, kind: "menu", icon: "folder" },
        render(view, props) {
            if (props.placement === "mobile") {
                return panel.narrow(env, props);
            }
            return panel.wide(env, view, props);
        },
    });

    ctx.AddCommand({
        id: "browse",
        title: I18n.T("command.open"),
        group: I18n.T("command.category.view"),
        section: "session",
        bind: App.Platform === "macos" ? "ctrl+mod+p" : "ctrl+alt+p",
        editable: true,
        requiresSession: true,
        run() {
            browse(null);
        },
    });

    // Opens a file for the agent, as Desktop's file plugin's `open_file` does.
    ctx.AddMcpTool({
        name: "open_file",
        description: "Open a file in the OpenCode (Rune) side panel, optionally selecting a line or line range.",
        inputSchema: {
            type: "object",
            properties: {
                path: { type: "string", description: "Workspace-relative or absolute file path, inside or outside the session folder." },
                startLine: { type: "integer", minimum: 1, description: "1-based start line to select and scroll into view." },
                endLine: { type: "integer", minimum: 1, description: "1-based end line (defaults to startLine)." },
                preview: { type: "boolean", description: "Open in the transient preview tab instead of pinning (default false)." },
            },
            required: ["path"],
            additionalProperties: false,
        },
        call(args, context) {
            const raw = typeof args.path === "string" ? args.path : "";
            if (/^\s*$/.test(raw)) {
                throw new Error("Missing 'path'");
            }
            const targetSid = context.targetSessionId || context.sessionId;
            const session = Sessions.Get(targetSid);
            const dir = session && session.directory !== "" ? session.directory : context.directory;
            // A file outside the session folder opens too, read through the server as the
            // timeline's View file reads one. It only shows the file to the user (nothing of it
            // comes back here); what the agent may read is up to the server's permissions.
            const path = Workspace.Relative(raw, dir) || outsidePath(raw, dir);
            if (path == null) {
                throw new Error(`Path '${raw}' is not a file path`);
            }
            const first = typeof args.startLine === "number" ? Math.max(1, Math.floor(args.startLine)) : null;
            let last = first;
            if (first !== null && typeof args.endLine === "number") {
                last = Math.max(first, Math.floor(args.endLine));
            }
            const opts = { preview: args.preview === true };
            if (first !== null) opts.startLine = first;
            if (last !== null) opts.endLine = last;
            Workspace.OpenFile(targetSid, path, opts);
            const out = { path };
            if (first !== null && last !== null) {
                out.lines = [first, last];
            }
            return out;
        },
    });

    // The + menu's and New tab's Open file row (order 30): offered for every session, with or
    // without a project (`packages/gui-plugins/src/file/renderer.tsx:513-527`).
    ctx.AddMenuItem({
        menu: "session.panel",
        id: "open",
        title: I18n.T("command.open"),
        icon: "file-tree",
        keybind: "file.browse",
        order: 30,
        when(sid) {
            return Boolean(sid) && Sessions.Get(sid) != null;
        },
        run(sid) {
            browse(sid ?? null);
        },
    });
});
