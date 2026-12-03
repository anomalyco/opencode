// The Review tab (panel.tsx, SessionReviewV2): the file sidebar with the change source, the
// totals, a filter and the change tree; then the toolbar (with the sidebar shut, the source, the
// totals and the file's place among them), the file arrows, Open in, Show all lines / Hide
// unchanged lines and Unified / Split; and the preview of one file: the one picked, else the
// newest change. With no changes, Desktop's empty view.

const ui = require("@opencode/ui");
const kinds = require("./kinds");

const panel = {};

// Session `sid`'s changes, read from its source.
panel.doc = function (env, sid) {
    let doc = env.docs[sid];
    if (doc == null) {
        const stored = env.source.Get(sid);
        doc = env.Diff.Open({ sessionId: sid, source: stored.mode || "git" });
        env.docs[sid] = doc;
        // The file picked last shows again while the changes still list it (`activeFile`).
        if (stored.file) {
            doc.Focus(stored.file);
        }
    }
    return doc;
};

// Memoizes `doc.Files()`, `kinds.of(...)`, `kinds.marks(...)` and `kinds.sorted(...)` per
// `doc.Version()`, so file reloads and multi-consumer reads do not re-marshal or re-sort paths.
panel.cached = function (env, sid) {
    const doc = panel.doc(env, sid);
    const v = doc.Version();
    let store = env.cache;
    if (store == null) {
        store = {};
        env.cache = store;
    }
    const cur = store[sid];
    if (cur != null && cur.version === v) {
        return cur;
    }
    const files = doc.Files();
    const k = kinds.of(files);
    const built = {
        version: v,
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
    let store = env.kindsCache;
    if (store == null) {
        store = {};
        env.kindsCache = store;
    }
    const cur = store[sid];
    if (cur != null && cur.treeVersion === tv) {
        return cur;
    }
    const files = doc.Files();
    const k = kinds.of(files);
    const built = {
        treeVersion: tv,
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
        return ui.row({ key: `${key}-static`, h: 24, pl: 8, pr: 4, align: "center" }, [label]);
    }
    const chevron = ui.icon("select-chevron", { size: 16, color: "icon-weak" });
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
            onPress: view.Handler(async () => {
                const items = [];
                for (const mode of sources) {
                    items.push({ id: mode, title: sourceLabel(env, mode), checked: mode === current });
                }
                const picked = await env.Menu.OpenAsync({ anchorKey: key, items, minWidth: 164 });
                if (picked != null && picked !== current) {
                    panel.setSource(env, sid, picked);
                }
            }),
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
    return ui.row({ key: "stats", gap: 8, align: "center" }, parts);
}

// A file arrow: 36 × 28, 6 round, its 16 pt arrow; quiet and inert without changes.
function arrow(env, view, key, icon, help, go) {
    const props = {
        key,
        w: 36,
        h: 28,
        radius: 6,
        center: true,
        role: "button",
        label: help,
        help,
        hoverTransition: "instant",
        disabled: go == null,
    };
    if (go) {
        props.hover = "surface-hover";
        props.onPress = view.Handler(() => {
            go();
        });
    } else {
        props.opacity = 0.35;
    }
    return ui.row(props, [ui.icon(icon, { size: 16, color: "icon-base" })]);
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
                    onPress: view.Handler(() => {
                        doc.Retry();
                    }),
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
                onSelect: view.Handler((event) => {
                    if (event.path) {
                        panel.focus(env, sid, event.path);
                        if (compact && env.Layout.PanelSidebar().opened) {
                            env.Layout.TogglePanelSidebar();
                        }
                    }
                }),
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
function toolbar(env, view, sid, doc, order, active, opened, treeVer, side, compact) {
    const index = active != null ? order.indexOf(active) : -1;
    const expandMode = env.expand.Get().expandMode;
    const diffStyle = env.style.Get().diffStyle;
    const look = `${env.I18n.Locale().id}:${String(view.dark)}`;
    let shutMeta = "";
    if (!opened) {
        const totals = doc.Totals();
        shutMeta = `${doc.Source()}:${doc.Sources().length}:${totals.added}:${totals.removed}`;
    }
    return view.Memo(
        "review-toolbar-slot",
        `${sid}:${active || ""}:${order.length}:${index}:${treeVer}:${String(opened)}:${side}:${String(compact)}:${expandMode}:${diffStyle}:${shutMeta}:${look}`,
        () => {
            const start = [];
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
                        })
                    );
                }
                start.push(
                    ui.row(
                        { key: "review-collapsed-meta", gap: compact ? 4 : 8, pr: compact ? 4 : 8, align: "center", shrink: true, minW: 0 },
                        meta
                    )
                );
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
                    step(-1)
                )
            );
            start.push(
                arrow(
                    env,
                    view,
                    "review-next-file",
                    "review-arrow-right",
                    `${env.I18n.T("ui.sessionReviewV2.nextFile")} \u2192`,
                    step(1)
                )
            );
            const segments = [];
            if (active) {
                segments.push(ui.openInButton({ key: "review-open-in", path: active }));
            }
            segments.push(
                ui.segmented({
                    key: "review-expand-seg",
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
                    onChange: view.Handler((event) => {
                        env.expand.Set({ expandMode: event.value || "collapse" });
                    }),
                })
            );
            segments.push(
                ui.segmented({
                    key: "review-style-seg",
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
                    onChange: view.Handler((event) => {
                        panel.setStyle(env, event.value || "split");
                    }),
                })
            );
            // 48 tall with its rule inside (`session-review-v2-toolbar`: `h-12`, border-box). Shut, it
            // leaves the toggle 46: at its start, or at its end with the sidebar on the end edge.
            const shutEnd = !opened && side === "end";
            return ui.col({ w: "full", h: 48 }, [
                ui.row(
                    {
                        key: "review-toolbar",
                        w: "full",
                        grow: 1,
                        minH: 0,
                        pl: opened || shutEnd ? 8 : 46,
                        pr: shutEnd ? 46 : (compact ? 8 : 12),
                        gap: compact ? 4 : 8,
                        align: "center",
                        fill: "bg-base",
                        clip: true,
                    },
                    [
                        ui.row({ key: "review-toolbar-start", align: "center", shrink: true, minW: 0 }, start),
                        ui.spacer(),
                        ui.row({ key: "review-toolbar-segments", gap: compact ? 6 : 12, align: "center" }, segments),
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
    const main = [];
    const hasRows = doc.Totals().files > 0;
    if (hasRows || !bar.opened) {
        main.push(toolbar(env, view, sid, doc, order, active, bar.opened, cur.treeVersion, bar.side, compact));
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
    const maxW = Math.min(480, Math.max(200, props.width * 0.6));
    return ui.panelSidebar({ id: "review", maxWidth: maxW }, [
        bar.opened ? sidebar(env, view, sid, doc, cur.marks, active, cur.treeVersion, bar.side, compact) : ui.col({}, []),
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
