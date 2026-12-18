// The Files tab (browser.tsx, SessionFilePanelV2): the sidebar with the folder's name, Open in,
// a filter and the workspace tree (or the files the filter finds), its change letters from the
// review; beside it the open file. With the sidebar shut, a toolbar with the name and Open in;
// the Open file launcher keeps the sidebar open and shows what to do in place of a file.

const ui = require("@opencode/ui");

const panel = {};

// The Open file launcher's instance: its tab keys as `file:open`.
panel.OPEN = "open";

function isLauncher(id) {
    return id === panel.OPEN || id.startsWith(`${panel.OPEN}:`);
}

// The path a file tab shows (`//<path>`), null for a launcher.
panel.path = function (id) {
    if (id.startsWith("//") && id.length > 2) {
        return id.slice(2);
    }
    return null;
};

function basename(path) {
    const match = path.match(/([^/\\]+)[/\\]*$/);
    return match ? match[1] : path;
}

// The open tabs: the launcher (transient, not draggable) and one per file, named for it or as
// not found; a gone selection falls back to a file tab.
panel.tabs = function (env, sid, open) {
    const out = [];
    for (const id of open) {
        const path = panel.path(id);
        if (isLauncher(id)) {
            out.push({
                instance: id,
                title: env.I18n.T("command.open"),
                icon: "file-tree",
                transient: true,
                draggable: false,
            });
        } else if (path) {
            const name = basename(path);
            // Lazy handle: reads cached missing state in O(1) without eager background loading.
            const missing = env.Workspace.OpenDocument(path).Missing();
            out.push({
                instance: id,
                title: missing ? env.I18n.T("tab.notFound", { name }) : name,
                icon: `file:${name}`,
                file: path,
                missing,
                fallback: true,
            });
        }
    }
    return out;
};

// Opens `path` in a kept tab (or browser preview for HTML files), in place of the launcher.
panel.open = function (env, sid, path) {
    env.Layout.ClosePanel("main", { sessionId: sid, instance: panel.OPEN });
    env.Workspace.OpenFile(sid, path, { preview: false });
};

// The first file the filter finds for `text` in `directory`.
panel.found = function (env, directory, text) {
    const query = text.trim();
    if (query === "") {
        return null;
    }
    const found = env.Workspace.OpenTree(directory).Find(query);
    return found.length > 0 ? found[0] : null;
};

// Each changed file's kind (`add`, `del`, `mix`) and its ancestor folders' rolled-up kind,
// matching `plugins/review/kinds.js` so git status badges render without waking `plugins/review`.
function kindsOf(files) {
    const out = {};
    for (const f of files) {
        const kind = f.status === "added" ? "add" : f.status === "deleted" ? "del" : "mix";
        out[f.path] = kind;
        const parts = f.path.split("/");
        let dir = "";
        for (let i = 0; i < parts.length - 1; i++) {
            dir = dir === "" ? parts[i] : `${dir}/${parts[i]}`;
            const was = out[dir];
            out[dir] = was == null || was === kind ? kind : "mix";
        }
    }
    return out;
}

// Small bounded per-session snapshot cache of `Diff.Files(sid)` path/status pairs (prevents
// thrashing when multiple Files panels for different sessions are open) and bumps `diffVer` only
// when the changed-file path or status set actually changes.
const MAX_DIFF_CACHE = 4;

function touchDiffOrder(env, sid) {
    let order = env.diffOrder;
    if (order == null) {
        order = [];
        env.diffOrder = order;
    }
    const idx = order.indexOf(sid);
    if (idx !== -1) {
        order.splice(idx, 1);
    }
    order.push(sid);
    while (order.length > MAX_DIFF_CACHE) {
        const evicted = order.shift();
        if (env.diffCache != null) {
            delete env.diffCache[evicted];
        }
    }
}

function diffSnapshot(env, sid, directory) {
    const files = env.Diff.Files(sid);
    let cache = env.diffCache;
    if (cache == null) {
        cache = {};
        env.diffCache = cache;
    }
    // Multi-root review paths carry their root (`@<root>/rel`): the Files tree knows only
    // workspace files, so the main root's prefix strips while reference paths stay prefixed
    // (they match nothing in this tree and are ignored).
    const mainRoot = directory ? basename(directory) || "main" : null;
    const mapped = files.map((f) => {
        let path = f.path;
        if (mainRoot != null && path.startsWith("@")) {
            const slash = path.indexOf("/");
            if (slash > 1 && path.slice(1, slash) === mainRoot) {
                path = path.slice(slash + 1);
            }
        }
        return { path, status: f.status };
    });
    const prev = cache[sid];
    if (prev != null && prev.files.length === mapped.length) {
        let same = true;
        for (let i = 0; i < mapped.length; i++) {
            if (prev.files[i].path !== mapped[i].path || prev.files[i].status !== mapped[i].status) {
                same = false;
                break;
            }
        }
        if (same) {
            touchDiffOrder(env, sid);
            return prev;
        }
    }
    const ver = (env.diffVer || 0) + 1;
    env.diffVer = ver;
    const compact = mapped;
    const snap = {
        ver,
        files: compact,
        kinds: compact.length > 0 ? kindsOf(compact) : null,
    };
    cache[sid] = snap;
    touchDiffOrder(env, sid);
    return snap;
}

// Maps review change kinds keyed by multi-root paths (`@<root>/rel`) onto the Files tree's
// workspace paths: the main root's prefix strips, reference roots are dropped (they are not
// workspace files and match nothing in this tree).
function mapWorkspaceKinds(kinds, mainRoot) {
    if (kinds == null || mainRoot == null) return kinds;
    const out = {};
    for (const [path, kind] of Object.entries(kinds)) {
        if (!path.startsWith("@")) {
            out[path] = kind;
            continue;
        }
        const slash = path.indexOf("/");
        if (slash === -1 || path.slice(1, slash) !== mainRoot) continue;
        out[path.slice(slash + 1)] = kind;
    }
    return out;
}

// Resolves change badges and their memo version: prefers an active `review.changes` provider
// (third-party or already-awake `review`), and falls back directly to host `Diff.Files(sid)`
// when no provider is running.
function resolveKinds(env, sid, directory) {
    const gen = env.changes.Generation();
    const changes = env.changes.Get();
    const mainRoot = directory ? basename(directory) || "main" : null;
    if (changes != null) {
        env.diffCache = null;
        env.diffOrder = null;
        const kv = changes.kindsVersion ? changes.kindsVersion(sid) : 0;
        return {
            version: `${gen}:${kv}`,
            read: () => mapWorkspaceKinds(changes.kinds(sid), mainRoot),
        };
    }
    const snap = diffSnapshot(env, sid, directory);
    return {
        version: `${gen}:diff:${snap.ver}`,
        read: () => snap.kinds,
    };
}

// The folder's name (`title()`): the last part of the session's folder.
function title(env, directory) {
    let name = basename(directory);
    if (name === "") {
        name = env.I18n.T("rune.files.workspace");
    }
    return ui.text(name, {
        size: 13,
        weight: "medium",
        lineHeight: 16,
        tracking: -0.04,
        color: "text-strong",
        fadeOut: true,
        shrink: true,
        minW: 0,
    });
}

// `session-review-v2-sidebar`: its header 48 tall, 54 in past the toggle (gap 10), Open in at its
// end for a file (not the launcher), the filter, then the tree or what the filter finds. With the
// sidebar on the end edge the toggle is at the header's end (`data-sidebar-side="end"`: `8px 54px`,
// and the title, no select, 8 further in).
function sidebar(env, view, props, tree, path, side) {
    const locale = env.I18n.Locale().id;
    const look = `${locale}:${String(view.dark)}`;
    const atEnd = side === "end";
    const header = view.Memo("files-sidebar-header-slot", `${props.directory}:${path || ""}:${side}:${look}`, () => {
        const items = [title(env, props.directory), ui.spacer()];
        if (path) {
            items.push(ui.openInButton({ key: "files-open-in", path }));
        }
        return ui.col({ w: "full" }, [
            ui.row(
                {
                    key: "files-sidebar-header",
                    w: "full",
                    h: 48,
                    pl: atEnd ? 16 : 54,
                    pr: atEnd ? 54 : 16,
                    gap: 8,
                    align: "center",
                },
                items
            ),
        ]);
    });
    const filter = view.Memo("files-filter-slot", `${env.filter.Version()}:${look}`, () =>
        ui.col({ w: "full" }, [
            ui.field({
                key: "files-filter",
                editor: env.filter,
                variant: "filter",
                placeholder: env.I18n.T("ui.sessionReviewV2.filterFiles"),
            }),
        ])
    );
    const query = env.filter.Text();
    const resolved = resolveKinds(env, props.sessionId, props.directory);
    const list = view.Memo(
        "files-tree-slot",
        `${props.sessionId}:${path || ""}:${tree.Version()}:${query}:${resolved.version}:${look}`,
        () => {
            const treeProps = { tree, filter: query, pt: 4, grow: 1 };
            const k = resolved.read();
            if (k != null) {
                treeProps.kinds = k;
            }
            if (path != null) {
                treeProps.selectedPath = path;
            }
            return ui.col({ w: "full", grow: 1, minH: 0 }, [ui.fileTree(treeProps)]);
        }
    );
    return ui.col({ w: "full", h: "full" }, [header, filter, list]);
}

// `SessionFilePanelV2Empty` for the launcher: the file-tree icon, Open file and its hint.
function empty(env, view) {
    return view.Memo("files-empty-slot", `${env.I18n.Locale().id}:${String(view.dark)}`, () =>
        ui.col({ w: "full", grow: 1 }, [
            ui.col({ key: "files-placeholder", w: "full", grow: 1, align: "center", pad: 24 }, [
                ui.icon("file-tree", { size: 20, color: "text-weak" }),
                ui.col({ h: 16 }, []),
                ui.text(env.I18n.T("command.open"), { size: 13, weight: "medium", lineHeight: 16, color: "text-strong", wrap: true, textAlign: "center" }),
                ui.col({ h: 8 }, []),
                ui.text(env.I18n.T("selectToOpen"), {
                    size: 13,
                    lineHeight: 20,
                    tracking: -0.04,
                    color: "text-weak",
                    wrap: true,
                    textAlign: "center",
                }),
            ]),
        ])
    );
}

panel.wide = function (env, view, props) {
    const id = props.instance || panel.OPEN;
    const path = panel.path(id);
    const launcher = path === null;
    const bar = env.Layout.PanelSidebar();
    const opened = bar.opened || launcher;
    const atEnd = bar.side === "end";
    const main = [];
    // `session-review-v2-toolbar` while the sidebar is shut: the name and Open in, 54 in past the
    // toggle, which is at its end with the sidebar on the end edge (`8px 54px`).
    if (!opened) {
        const look = `${env.I18n.Locale().id}:${String(view.dark)}`;
        main.push(
            view.Memo("files-shut-toolbar-slot", `${props.directory}:${path || ""}:${bar.side}:${look}`, () =>
                ui.col({ w: "full" }, [
                    ui.row(
                        {
                            key: "files-toolbar",
                            w: "full",
                            h: 47,
                            pl: atEnd ? 8 : 54,
                            pr: atEnd ? 54 : 12,
                            gap: 8,
                            align: "center",
                        },
                        [title(env, props.directory), ui.spacer(), ui.openInButton({ key: "files-open-in", path })]
                    ),
                    ui.col({ w: "full", h: 1, fill: "border-base" }, []),
                ])
            )
        );
    }
    if (path) {
        main.push(ui.codeView({ doc: env.Workspace.OpenDocument(path), grow: 1 }));
    } else {
        main.push(empty(env, view));
    }
    const maxW = Math.min(480, Math.max(200, props.width * 0.6));
    return ui.panelSidebar({ id: "files", maxWidth: maxW, locked: launcher }, [
        opened ? sidebar(env, view, props, env.Workspace.OpenTree(props.directory), path, bar.side) : ui.col({}, []),
        ui.col({ key: "files-main", w: "full", h: "full" }, main),
    ]);
};

// The narrow window's Files view: All files and the open files over the tree or the file.
panel.narrow = function (env, props) {
    return ui.fileTree({ tree: env.Workspace.OpenTree(props.directory), narrow: true, width: props.width, grow: 1 });
};

module.exports = panel;
