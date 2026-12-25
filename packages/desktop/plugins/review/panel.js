// The Review tab (panel.tsx, SessionReviewV2): the file sidebar with the change source, the
// totals, a filter and the change tree; then the toolbar (with the sidebar shut, the source, the
// totals and the file's place among them), the file arrows, Open in, Show all lines / Hide
// unchanged lines and Unified / Split; and the preview of one file: the one picked, else the
// newest change. With no changes, Desktop's empty view.

const ui = require("@opencode/ui");
const kinds = require("./kinds");

const panel = {};

// Maximum inactive sessions retained in `env.docs` / `env.cache` (LRU eviction).
const MAX_CACHED_SESSIONS = 8;

function touchSessionOrder(env, sid) {
    let order = env.docOrder;
    if (order == null) {
        order = [];
        env.docOrder = order;
    }
    const idx = order.indexOf(sid);
    if (idx !== -1) {
        if (idx === order.length - 1) {
            return;
        }
        order.splice(idx, 1);
    }
    order.push(sid);
}

function evictSessions(env, keepSid) {
    const order = env.docOrder;
    if (order == null || order.length <= MAX_CACHED_SESSIONS) {
        return;
    }
    const routedId = env.routedId || null;
    for (let i = 0; i < order.length && order.length > MAX_CACHED_SESSIONS; ) {
        const oldSid = order[i];
        if (oldSid === keepSid || oldSid === routedId) {
            i++;
            continue;
        }
        order.splice(i, 1);
        const oldDoc = env.docs[oldSid];
        if (oldDoc != null) {
            oldDoc.Close();
            delete env.docs[oldSid];
        }
        if (env.cache != null) {
            delete env.cache[oldSid];
        }
    }
}

// Session `sid`'s changes, read from its source.
panel.doc = function (env, sid) {
    let doc = env.docs[sid];
    if (doc == null) {
        const stored = env.source.Get(sid);
        doc = env.Diff.Open({ sessionId: sid, source: stored.mode || "git" });
        doc.Tree().SetRootSort(env.expand.Get().rootSort || "main-first");
        env.docs[sid] = doc;
        touchSessionOrder(env, sid);
        evictSessions(env, sid);
        // The file picked last shows again while the changes still list it (`activeFile`).
        if (stored.file) {
            doc.Focus(stored.file);
        }
    } else {
        touchSessionOrder(env, sid);
    }
    return doc;
};

function cacheStore(env) {
    if (env.cache == null) {
        env.cache = {};
    }
    return env.cache;
}

// Single per-session cache deduplicating tree metadata (`kinds`, `marks`, `order` keyed on
// `doc.Tree().Version()` / `Dep::DiffTree`) and full `files` snapshots (keyed on `doc.Version()`
// / `Dep::Diff` only when `panel.cached` is asked for `files`).
panel.cached = function (env, sid) {
    const doc = panel.doc(env, sid);
    const v = doc.Version();
    const store = cacheStore(env);
    const cur = store[sid];
    if (cur != null && cur.filesVersion === v && cur.files != null) {
        return cur;
    }
    const files = doc.Files();
    const tv = doc.Tree().Version();
    if (cur != null && cur.treeVersion === tv) {
        cur.filesVersion = v;
        cur.files = files;
        return cur;
    }
    const k = kinds.of(files);
    const built = {
        treeVersion: tv,
        filesVersion: v,
        files,
        kinds: k,
        marks: kinds.marks(k),
        order: kinds.sorted(kinds.paths(files)),
    };
    store[sid] = built;
    return built;
};

// Memoizes `kinds`, `marks` and `order` per `doc.Tree().Version()` (`Dep::DiffTree`), so line-only
// edits inside an already-modified file never re-marshal `doc.Files()` or dirty `review.changes`.
panel.cachedTree = function (env, sid) {
    const doc = panel.doc(env, sid);
    const tv = doc.Tree().Version();
    const store = cacheStore(env);
    const cur = store[sid];
    if (cur != null && cur.treeVersion === tv) {
        return cur;
    }
    const files = doc.Files();
    const k = kinds.of(files);
    const built = {
        treeVersion: tv,
        filesVersion: null,
        files: null,
        kinds: k,
        marks: kinds.marks(k),
        order: kinds.sorted(kinds.paths(files)),
    };
    store[sid] = built;
    return built;
};

panel.cachedKinds = function (env, sid) {
    return panel.cachedTree(env, sid).kinds;
};

// Desktop's review style, kept, and the diffs drawn in it.
panel.setStyle = function (env, style) {
    env.style.Set({ diffStyle: style });
    env.Diff.SetMode(style);
};

// Compares `mode` in session `sid`, and remembers it.
panel.setSource = function (env, sid, mode) {
    const entry = { mode };
    const existing = env.source.Get(sid);
    if (existing && existing.file != null) {
        entry.file = existing.file;
    }
    env.source.Set(sid, entry);
    panel.doc(env, sid).SetSource(mode);
};

// Shows `path` in session `sid`'s preview, and remembers it (`focusFile`).
panel.focus = function (env, sid, path) {
    const entry = { file: path };
    const existing = env.source.Get(sid);
    if (existing && existing.mode != null) {
        entry.mode = existing.mode;
    }
    env.source.Set(sid, entry);
    panel.doc(env, sid).Focus(path);
};

function sourceLabel(env, mode) {
    if (mode === "git") {
        return env.I18n.T("ui.sessionReview.title.git");
    } else if (mode === "branch") {
        return env.I18n.T("ui.sessionReview.title.branch");
    }
    return env.I18n.T("ui.sessionReview.title.lastTurn");
}

// The source picker (`ReviewTitle`: select-v2 inline, 24 tall, 8 4 in, 4 round): the source in
// 13 / 16 at 530 in select-v2's text-text-base and its 16 pt chevron, which lists the sources
// this folder has; with one source, just its name (`ps-2 pe-1`).
panel.title = function (env, view, sid, key) {
    const doc = panel.doc(env, sid);
    const sources = doc.Sources();
    // No source to name yet (`ReviewTitle`, `parts.tsx`: nothing until `canReview` and an option):
    // the session isn't listed, so its saved source can't be read.
    if (sources.length === 0) {
        return ui.row({ key: `${key}-held`, h: 24 }, []);
    }
    const current = doc.Source();
    const label = ui.text(sourceLabel(env, current), {
        size: 13,
        weight: "medium",
        lineHeight: 16,
        tracking: -0.04,
        color: "text-chrome",
        fadeOut: true,
        shrink: true,
        minW: 0,
    });
    if (sources.length <= 1) {
        return ui.row({ key: `${key}-static`, h: 24, pl: 8, pr: 4, align: "center", shrink: true, minW: 0 }, [label]);
    }
    const chevron = ui.icon("select-chevron", { size: 16, color: "icon-weak", shrink: false });
    return ui.row(
        {
            key,
            role: "button",
            label: env.I18n.T("rune.review.scope"),
            h: 24,
            py: 4,
            pl: 8,
            pr: 4,
            gap: 4,
            align: "center",
            radius: 4,
            hover: "surface-hover",
            press: "surface-press",
            hoverTransition: "instant",
            shrink: true,
            minW: 0,
            menuTrigger: env.menuTrigger,
            onPress: async () => {
                const items = [];
                for (const mode of sources) {
                    items.push({ id: mode, title: sourceLabel(env, mode), checked: mode === current });
                }
                const picked = await env.Menu.OpenAsync({ anchorKey: key, items, minWidth: 164 });
                if (picked != null && picked !== current) {
                    panel.setSource(env, sid, picked);
                }
            },
        },
        [label, chevron]
    );
};

// `DiffChanges` compact: `+N` and `-M`, 8 apart, in 11 / 11 at 440 with 0.05 tracking; nothing
// without changes.
function counts(added, removed) {
    const parts = [];
    function style(color) {
        return { size: 11, weight: "regular", lineHeight: 11, tracking: 0.05, color, noWrap: true };
    }
    if (added + removed > 0) {
        parts.push(ui.text(`+${added}`, style("status-success")));
        parts.push(ui.text(`-${removed}`, style("status-danger")));
    }
    return ui.row({ key: "stats", gap: 8, align: "center", shrink: false }, parts);
}

// Pre-blends `icon-base` at 35% alpha for disabled arrows instead of promoting the button row
// into an offscreen opacity layer.
function disabledArrowColor(env, themeKey) {
    if (env._disabledArrowKey === themeKey && env._disabledArrowHex) {
        return env._disabledArrowHex;
    }
    const raw = String(env.Theme.Resolve("icon-base") || "");
    const hex = raw.startsWith("#") ? raw.slice(1) : raw;
    if (hex.length >= 6) {
        const baseA = hex.length >= 8 ? parseInt(hex.slice(6, 8), 16) : 255;
        const a = Math.max(0, Math.min(255, Math.round((Number.isFinite(baseA) ? baseA : 255) * 0.35)));
        const h = a.toString(16).padStart(2, "0");
        env._disabledArrowKey = themeKey;
        env._disabledArrowHex = `#${hex.slice(0, 6)}${h}`;
        return env._disabledArrowHex;
    }
    return "icon-weaker";
}

// A file arrow: 36 × 28, 6 round, its 16 pt arrow; quiet and inert without changes.
function arrow(env, view, key, icon, help, go, themeKey) {
    const props = {
        key,
        w: 36,
        h: 28,
        radius: 6,
        center: true,
        shrink: false,
        role: "button",
        label: help,
        help,
        hoverTransition: "instant",
        disabled: go == null,
    };
    if (go) {
        props.hover = "surface-hover";
        props.onPress = () => {
            go();
        };
    }
    return ui.row(props, [ui.icon(icon, { size: 16, color: go ? "icon-base" : disabledArrowColor(env, themeKey) })]);
}

// Desktop's empty Review (`SessionReviewEmptyChangesV2`): the review icon, "No file changes yet"
// and "Project changes will appear here", 160 above the foot.
function emptyChanges(env) {
    return ui.col(
        { key: "review-empty", w: "full", grow: 1, align: "center", justify: "center", gap: 8, pad: 24, pb: 160 },
        [
            ui.icon("review", { size: 20, color: "icon-weak", mb: 8 }),
            ui.text(env.I18n.T("ui.sessionReviewV2.empty.changes.title"), {
                size: 13,
                weight: "medium",
                lineHeight: 16,
                tracking: -0.04,
                color: "text-base",
                wrap: true,
                textAlign: "center",
            }),
            ui.text(env.I18n.T("ui.sessionReviewV2.empty.changes.description"), {
                size: 13,
                weight: "regular",
                lineHeight: 20,
                tracking: -0.04,
                color: "text-muted",
                maxW: 282,
                wrap: true,
                textAlign: "center",
            }),
        ]
    );
}

// Before the changes load (`ReviewPanelEmpty`'s loading).
function loading(env) {
    return ui.col({ key: "review-loading", w: "full", grow: 1, px: 24, py: 16 }, [
        ui.text(env.I18n.T("loadingChanges"), { size: 14, lineHeight: 20, color: "text-weak", wrap: true }),
    ]);
}

// Beyond Desktop, which says "No file changes yet" when the read fails: what failed, why, and
// Try again, where the empty view stands.
function failed(env, view, doc, why) {
    return ui.col(
        { key: "review-failed", w: "full", grow: 1, align: "center", justify: "center", gap: 8, pad: 24, pb: 160 },
        [
            ui.text(env.I18n.T("rune.review.readFailed"), {
                size: 13,
                weight: "medium",
                lineHeight: 16,
                tracking: -0.04,
                color: "text-base",
                wrap: true,
                textAlign: "center",
            }),
            ui.text(why, {
                size: 13,
                weight: "regular",
                lineHeight: 20,
                tracking: -0.04,
                color: "text-muted",
                maxW: 360,
                wrap: true,
                textAlign: "center",
                mb: 4,
            }),
            ui.row(
                {
                    key: "review-retry",
                    h: 28,
                    px: 10,
                    radius: 6,
                    center: true,
                    role: "button",
                    label: env.I18n.T("common.retry"),
                    fill: "surface-2",
                    hover: "surface-hover",
                    press: "surface-press",
                    hoverTransition: "instant",
                    onPress: () => {
                        doc.Retry();
                    },
                },
                [ui.text(env.I18n.T("common.retry"), { size: 13, weight: "medium", lineHeight: 20, color: "text-base" })]
            ),
        ]
    );
}

// A folder outside version control (`SessionReviewEmptyNoGitV2`).
function noGit(env) {
    return ui.col(
        { key: "review-no-git", w: "full", grow: 1, align: "center", justify: "center", gap: 16, pad: 24, pb: 160 },
        [
            ui.icon("file:.gitignore", { size: 20, color: "icon-weak" }),
            ui.text(env.I18n.T("ui.sessionReviewV2.empty.noGit.title"), {
                size: 13,
                weight: "medium",
                lineHeight: 16,
                tracking: -0.04,
                color: "text-base",
                wrap: true,
                textAlign: "center",
            }),
            ui.text(env.I18n.T("ui.sessionReviewV2.empty.noGit.description"), {
                size: 13,
                weight: "regular",
                lineHeight: 20,
                tracking: -0.04,
                color: "text-muted",
                maxW: 360,
                wrap: true,
                textAlign: "center",
                mb: 4,
            }),
        ]
    );
}

// The reference-root folders in the change tree: the `@alias/…` paths the core prefixes.
function rootAliases(doc) {
    const aliases = new Set();
    for (const file of doc.Files()) {
        if (!file.path.startsWith("@")) continue;
        const slash = file.path.indexOf("/");
        if (slash > 1) aliases.add(file.path.slice(0, slash));
    }
    return [...aliases].sort();
}

// The sidebar: its header (source, totals, Open in without changes), the filter and the tree.
function sidebar(env, view, sid, doc, marks, active, treeVer, side, compact) {
    const totals = doc.Totals();
    const status = doc.Status();
    const query = env.filter.Text();
    const look = `${env.I18n.Locale().id}:${String(view.dark)}`;
    const titleNode = view.Memo("review-title-sidebar-slot", `${sid}:${doc.Source()}:${doc.Sources().length}:${look}`, () =>
        ui.row({ align: "center", shrink: true, minW: 0 }, [panel.title(env, view, sid, "review-mode-btn")])
    );
    const headerEnd = [];
    const roots = rootAliases(doc);
    if (roots.length > 0) {
        const viewPrefs = env.expand.Get();
        const tree = doc.Tree();
        const rootsMode = tree.RootsMode ? tree.RootsMode() : (viewPrefs.rootsMode || "expand");
        const rootSort = viewPrefs.rootSort || "main-first";
        headerEnd.push(
            ui.segmented({
                key: "review-roots-seg",
                shrink: true,
                value: rootsMode,
                items: [
                    {
                        id: "expand",
                        icon: "review-expand-lines",
                        label: env.I18n.T("ui.sessionReviewV2.expandRoots"),
                        key: "review-roots-expand",
                    },
                    {
                        id: "collapse",
                        icon: "review-collapse-lines",
                        label: env.I18n.T("ui.sessionReviewV2.collapseRoots"),
                        key: "review-roots-collapse",
                    },
                ],
                onChange: (event) => {
                    const mode = event.value === "expand" ? "expand" : "collapse";
                    env.expand.Set({ ...env.expand.Get(), rootsMode: mode });
                    for (const alias of roots) {
                        if (mode === "expand") tree.Expand(alias);
                        else tree.Collapse(alias);
                    }
                },
            }),
            ui.iconButton({
                key: "review-roots-sort",
                icon: "sliders",
                label: env.I18n.T("ui.sessionReviewV2.sortRoots"),
                help: env.I18n.T("ui.sessionReviewV2.sortRoots"),
                onPress: async () => {
                    const items = [
                        {
                            id: "main-first",
                            title: env.I18n.T("ui.sessionReviewV2.sortRoots.mainFirst"),
                            checked: rootSort === "main-first",
                        },
                        {
                            id: "name",
                            title: env.I18n.T("ui.sessionReviewV2.sortRoots.name"),
                            checked: rootSort === "name",
                        },
                    ];
                    const picked = await env.Menu.OpenAsync({ anchorKey: "review-roots-sort", items, minWidth: 180 });
                    if (picked == null || picked === rootSort) return;
                    env.expand.Set({ ...env.expand.Get(), rootSort: picked });
                    doc.Tree().SetRootSort(picked);
                },
            })
        );
    }
    if (totals.added + totals.removed > 0) {
        headerEnd.push(counts(totals.added, totals.removed));
    }
    if (totals.files === 0) {
        headerEnd.push(ui.openInButton({ key: "review-open-in", path: "" }));
    }
    const headerItems = [titleNode];
    if (headerEnd.length > 0) {
        headerItems.push(ui.row({ gap: 8, align: "center" }, headerEnd));
    }
    // `session-review-v2-sidebar-header`: 48 tall, 46 in past the toggle, 16 from the end; with the
    // sidebar on the end edge the toggle is at its end (`data-sidebar-side="end"`: `8px 46px`).
    const atEnd = side === "end";
    const header = ui.row(
        {
            key: "review-sidebar-header",
            w: "full",
            h: 48,
            pl: atEnd ? 8 : 46,
            pr: atEnd ? 46 : 16,
            gap: 8,
            align: "center",
            justify: "between",
        },
        headerItems
    );
    const filter = view.Memo("review-filter-slot", `${env.filter.Version()}:${look}`, () =>
        ui.col({ w: "full" }, [
            ui.field({
                key: "review-filter",
                editor: env.filter,
                variant: "filter",
                placeholder: env.I18n.T("ui.sessionReviewV2.filterFiles"),
            }),
        ])
    );
    const listVer = query === "" ? treeVer : doc.Version();
    const list = view.Memo(
        "review-tree-slot",
        `${sid}:${status}:${totals.files}:${query}:${active || ""}:${listVer}:${String(compact)}:${look}`,
        () => {
            // `session-review-v2-sidebar-viewport` (`padding: 4px 8px 12px`) + `px-2 py-2 text-12-regular text-text-weak`
            // (`panel.tsx:448-462`; `.text-12-regular` resolves via `utilities.css:21-28` + `theme.css:8,16` to `--font-size-small: 13px`, `--line-height-large: 150%` = `19.5px`).
            function sidebarMessage(key, words, isStatus) {
                const colProps = { key, w: "full", grow: 1, px: 16, pt: 12, pb: 20 };
                if (isStatus) {
                    colProps.role = "status";
                }
                return ui.col(colProps, [
                    ui.text(words, { size: 13, weight: "regular", lineHeight: 19.5, color: "text-weak", wrap: true }),
                ]);
            }
            // Keep the loaded file tree during background refreshes and transient disconnects/errors,
            // matching the main pane and official `review/machine.ts:150-153, 171-172, 220-225, 238-240`.
            if (totals.files === 0) {
                if (status === "loading") {
                    return sidebarMessage("review-tree-loading", env.I18n.T("ui.sessionReview.image.loading"), false);
                }
                if (status === "offline") {
                    return sidebarMessage("review-tree-offline", env.I18n.T("offline"), false);
                }
                if (status === "error") {
                    return sidebarMessage("review-tree-error", env.I18n.T("load.failed"), false);
                }
                return sidebarMessage("review-tree-empty", env.I18n.T("sidebar.noChanges"), true);
            }
            const treeProps = {
                tree: doc.Tree(),
                filter: query,
                kinds: marks,
                pt: 4,
                grow: 1,
                onSelect: (event) => {
                    if (event.path) {
                        panel.focus(env, sid, event.path);
                        if (compact && env.Layout.PanelSidebar().opened) {
                            env.Layout.TogglePanelSidebar();
                        }
                    }
                },
            };
            if (active != null) {
                treeProps.selectedPath = active;
            }
            return ui.col({ w: "full", grow: 1, minH: 0 }, [ui.fileTree(treeProps)]);
        }
    );
    return ui.col({ w: "full", h: "full" }, [header, filter, list]);
}

// The toolbar: with the sidebar shut its title, totals and the file's place; the file arrows;
// then Open in, the line folding and the layout, 12 apart.
function toolbar(env, view, sid, doc, order, active, opened, treeVer, side, mainWidth) {
    const index = active != null ? order.indexOf(active) : -1;
    const expandMode = env.expand.Get().expandMode;
    const diffStyle = env.style.Get().diffStyle;
    const themeKey = `${env.Theme.Current().id}:${String(view.dark)}`;
    const look = `${env.I18n.Locale().id}:${themeKey}`;
    // Single-row layout minimums inside the main pane (pt):
    //   pad: opened 8+12=20, shut 46+12=58 (46 clears the pinned sidebar toggle)
    //   gaps: 2*8=16 (flanking spacer) | arrows: 2*36=72
    //   segments: 2*80=160 (two 2x40 segmented controls) + 12 gap = 172; +48 Open in (28+20) + 12 = 232
    //   meta (shut): 220 (~118 title+chevron + 50 counts + 28 counter + 2*8 gaps + 8 pr)
    // Totals: 340 pt open / 598 pt shut with Open in; 280 pt open / 538 pt shut without.
    const minSingleRowW = (opened ? 20 : 58) + 16 + 72 + (active ? 232 : 172) + (opened ? 0 : 220);
    const stacked = mainWidth > 0 && mainWidth < minSingleRowW;
    let shutMeta = "";
    if (!opened) {
        const totals = doc.Totals();
        shutMeta = `${doc.Source()}:${doc.Sources().length}:${totals.added}:${totals.removed}`;
    }
    return view.Memo(
        "review-toolbar-slot",
        `${sid}:${active || ""}:${order.length}:${index}:${treeVer}:${String(opened)}:${side}:${String(stacked)}:${expandMode}:${diffStyle}:${shutMeta}:${look}`,
        () => {
            const start = [];
            let metaRow = null;
            if (!opened) {
                const totals = doc.Totals();
                const meta = [panel.title(env, view, sid, "review-mode-btn"), counts(totals.added, totals.removed)];
                if (order.length > 0) {
                    const displayIndex = index === -1 ? 1 : index + 1;
                    meta.push(
                        ui.text(`${displayIndex}/${order.length}`, {
                            size: 11,
                            lineHeight: 13,
                            tracking: 0.05,
                            tabular: true,
                            color: "text-faint",
                            noWrap: true,
                            shrink: false,
                        })
                    );
                }
                metaRow = ui.row(
                    stacked
                        ? { key: "review-collapsed-meta", h: 24, gap: 6, align: "center", grow: 1, shrink: true, minW: 0, clip: true }
                        : { key: "review-collapsed-meta", h: 24, gap: 8, pr: 8, align: "center", shrink: true, minW: 0, clip: true },
                    meta
                );
                if (!stacked) {
                    start.push(metaRow);
                }
            }
            function step(by) {
                if (order.length === 0) {
                    return null;
                }
                return () => {
                    const at = index === -1 ? 0 : index;
                    const next = (((at + by) % order.length) + order.length) % order.length;
                    panel.focus(env, sid, order[next]);
                };
            }
            start.push(
                arrow(
                    env,
                    view,
                    "review-prev-file",
                    "review-arrow-left",
                    `${env.I18n.T("ui.sessionReviewV2.previousFile")} \u2190`,
                    step(-1),
                    themeKey
                )
            );
            start.push(
                arrow(
                    env,
                    view,
                    "review-next-file",
                    "review-arrow-right",
                    `${env.I18n.T("ui.sessionReviewV2.nextFile")} \u2192`,
                    step(1),
                    themeKey
                )
            );
            const segments = [];
            if (active) {
                segments.push(ui.openInButton({ key: "review-open-in", path: active, shrink: false }));
            }
            segments.push(
                ui.segmented({
                    key: "review-expand-seg",
                    shrink: false,
                    value: expandMode,
                    items: [
                        {
                            id: "expand",
                            icon: "review-expand-lines",
                            label: env.I18n.T("ui.sessionReviewV2.showAllLines"),
                            key: "review-expand-all",
                        },
                        {
                            id: "collapse",
                            icon: "review-collapse-lines",
                            label: env.I18n.T("ui.sessionReviewV2.hideNonDiffLines"),
                            key: "review-collapse-unchanged",
                        },
                    ],
                    onChange: (event) => {
                        const next = event.value || "collapse";
                        if (env.expand.Get().expandMode === next) return;
                        env.expand.Set({ ...env.expand.Get(), expandMode: next });
                    },
                })
            );
            segments.push(
                ui.segmented({
                    key: "review-style-seg",
                    shrink: false,
                    value: diffStyle,
                    items: [
                        {
                            id: "unified",
                            icon: "review-unified",
                            label: env.I18n.T("ui.sessionReviewV2.unifiedDiff"),
                            key: "review-style-unified",
                        },
                        {
                            id: "split",
                            icon: "review-split",
                            label: env.I18n.T("ui.sessionReviewV2.splitDiff"),
                            key: "review-style-split",
                        },
                    ],
                    onChange: (event) => {
                        const next = event.value || "split";
                        if (env.style.Get().diffStyle === next) return;
                        panel.setStyle(env, next);
                    },
                })
            );
            // 48 tall with its rule inside (`session-review-v2-toolbar`: `h-12`, border-box). Shut, it
            // leaves the toggle 46: at its start, or at its end with the sidebar on the end edge.
            // When `mainWidth` cannot fit one row (`minSingleRowW` above), stack onto two rows with
            // `wrap: true` on the action row so totals, counters, arrows, and Open in stay visible and
            // clickable; `clip: true` remains a last-resort guard on ultra-tiny panes (< 144 pt). The
            // action row's `pt: 1` keeps the segmented controls' 0.5 pt outer ring inside that clip.
            const shutEnd = !opened && side === "end";
            if (stacked) {
                const startRow = ui.row({ key: "review-toolbar-start", align: "center", shrink: false }, start);
                const segRow = ui.row(
                    metaRow != null
                        ? { key: "review-toolbar-segments", gap: 6, align: "center", shrink: true, minW: 0, wrap: true }
                        : { key: "review-toolbar-segments", w: "full", gap: 6, align: "center", shrink: true, minW: 0, wrap: true },
                    segments
                );
                return ui.col({ w: "full", shrink: false }, [
                    ui.row(
                        {
                            key: "review-toolbar",
                            w: "full",
                            h: 48,
                            pl: opened || shutEnd ? 8 : 46,
                            pr: shutEnd ? 46 : 8,
                            gap: 4,
                            align: "center",
                            fill: "bg-base",
                            clip: true,
                        },
                        metaRow != null ? [metaRow] : [startRow]
                    ),
                    ui.row(
                        {
                            key: "review-toolbar-actions",
                            w: "full",
                            px: 8,
                            pt: 1,
                            pb: 8,
                            gap: 6,
                            align: "center",
                            justify: "between",
                            wrap: true,
                            fill: "bg-base",
                            clip: true,
                        },
                        metaRow != null ? [startRow, segRow] : [segRow]
                    ),
                    ui.divider({ color: "border-base" }),
                ]);
            }
            return ui.col({ w: "full", h: 48, shrink: false }, [
                ui.row(
                    {
                        key: "review-toolbar",
                        w: "full",
                        grow: 1,
                        minH: 0,
                        pl: opened || shutEnd ? 8 : 46,
                        pr: shutEnd ? 46 : 12,
                        gap: 8,
                        align: "center",
                        fill: "bg-base",
                        clip: true,
                    },
                    [
                        ui.row({ key: "review-toolbar-start", align: "center", shrink: true, minW: 0, clip: true }, start),
                        ui.spacer(),
                        ui.row({ key: "review-toolbar-segments", gap: 12, align: "center", shrink: false }, segments),
                    ]
                ),
                ui.divider({ color: "border-base" }),
            ]);
        }
    );
}

// The Review tab in the side region.
panel.wide = function (env, view, props) {
    const sid = props.sessionId;
    const doc = panel.doc(env, sid);
    const status = doc.Status();
    const cur = panel.cachedTree(env, sid);
    const order = cur.order;
    const active = doc.Active();
    const bar = env.Layout.PanelSidebar();
    const compact = props.width > 0 && props.width < 420;
    const maxW = Math.min(480, Math.max(200, props.width * 0.6));
    const sidebarW = bar.opened && !compact
        ? Math.min(maxW, Math.max(200, Number.isFinite(bar.width) ? bar.width : 240))
        : 0;
    const mainWidth = props.width > 0 ? Math.max(0, props.width - sidebarW) : 0;
    const main = [];
    const hasRows = doc.Totals().files > 0;
    if (hasRows || !bar.opened) {
        main.push(toolbar(env, view, sid, doc, order, active, bar.opened, cur.treeVersion, bar.side, mainWidth));
    }
    if (status === "loading" && order.length === 0) {
        main.push(loading(env));
    } else if ((status === "error" || status === "offline") && order.length === 0) {
        main.push(failed(env, view, doc, doc.Error() || ""));
    } else if (status === "no-vcs") {
        main.push(noGit(env));
    } else if (!hasRows) {
        main.push(emptyChanges(env));
    } else {
        const diffProps = {
            diff: doc,
            mode: env.style.Get().diffStyle,
            expand: env.expand.Get().expandMode === "expand",
            grow: 1,
        };
        if (active != null) {
            diffProps.file = active;
        }
        main.push(ui.diffView(diffProps));
    }
    return ui.panelSidebar({ id: "review", maxWidth: maxW }, [
        bar.opened ? sidebar(env, view, sid, doc, cur.kinds, active, cur.treeVersion, bar.side, compact) : ui.col({}, []),
        ui.col({ w: "full", h: "full" }, main),
    ]);
};

// The narrow Changes view: every file in one list, its source picker at the header's start.
panel.mobile = function (env, view, props) {
    const sid = props.sessionId;
    const doc = panel.doc(env, sid);
    return ui.diffView(
        {
            diff: doc,
            mode: env.style.Get().diffStyle,
            expand: env.expand.Get().expandMode === "expand",
            list: true,
            grow: 1,
        },
        [panel.title(env, view, sid, "narrow-review-scope")]
    );
};

module.exports = panel;
