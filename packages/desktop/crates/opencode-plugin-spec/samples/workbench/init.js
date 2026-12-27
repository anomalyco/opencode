// Workbench: the native nodes driven from JavaScript. The host keeps every heavy engine (the
// terminal emulator, the diff engine, the code view, the file tree, the browser, Markdown and UI
// outlines) and the plugin owns tabs, state, commands, MCP tools and contracts.

const plugin = require("@opencode/plugin");
const ui = require("@opencode/ui");

module.exports = plugin.defineWindow((ctx) => {
    const Terminal = ctx.GetService("Terminal");
    const Workspace = ctx.GetService("Workspace");
    const Diff = ctx.GetService("Diff");
    const Browser = ctx.GetService("Browser");
    const Sessions = ctx.GetService("Sessions");
    const Store = ctx.GetService("Store");
    const Layout = ctx.GetService("Layout");
    const Popover = ctx.GetService("Popover");
    const Menu = ctx.GetService("Menu");
    const Contracts = ctx.GetService("Contracts");
    const Console = ctx.GetService("Console");

    /** @type {StoreValue<DiffMode>} */
    const diffMode = Store.Value("diff-mode", /** @type {DiffMode} */ ("split"));
    /** @type {SessionStoreValue<string[]>} */
    const openTerminals = Store.SessionValue("terminals", /** @type {string[]} */ ([]));
    /** @type {Record<string, PtySession>} */
    const terminals = {};
    /** @type {Record<string, DiffDocument>} */
    const diffs = {};
    /** @type {Record<string, FileTreeModel>} */
    const trees = {};
    /** @type {BrowserTab | undefined} */
    let preview;
    const changed = ctx.CreateSignal();

    /**
     * @param {string} sessionId
     * @param {string} instance
     * @returns {PtySession}
     */
    function terminalFor(sessionId, instance) {
        const existing = terminals[instance] || Terminal.Attach(instance);
        if (existing) {
            terminals[instance] = existing;
            return existing;
        }
        const session = Sessions.Get(sessionId);
        const pty = Terminal.Create({ directory: session ? session.directory : "", title: "Scratch" });
        pty.Exited.Connect((code) => {
            Console.Log(`terminal ${pty.Id} exited with ${code ?? "no code"}`);
            changed.Fire();
        });
        terminals[pty.Id] = pty;
        return pty;
    }

    /**
     * @param {string} sessionId
     * @returns {DiffDocument}
     */
    function openDiff(sessionId) {
        const diff = Diff.Open({ sessionId, source: "git" });
        diff.Changed.Connect(() => {
            changed.Fire();
        });
        diffs[sessionId] = diff;
        return diff;
    }

    /**
     * @param {string} sessionId
     * @returns {PtySession}
     */
    function openTerminal(sessionId) {
        const pty = terminalFor(sessionId, "");
        const ids = openTerminals.Get(sessionId).slice();
        ids.push(pty.Id);
        openTerminals.Set(sessionId, ids);
        Layout.OpenPanel("shell", { sessionId, instance: pty.Id });
        return pty;
    }

    ctx.AddPanel({
        id: "shell",
        title: "Scratch terminal",
        icon: "console",
        list: (_sessionId, open) => open.map((id, i) => ({ instance: id, title: `Terminal ${i + 1}` })),
        render: (_view, props) => {
            const pty = terminalFor(props.sessionId, props.instance || "");
            return ui.terminalSurface({
                key: `pty-${pty.Id}`,
                session: pty,
                w: "full",
                h: "full",
                focused: props.active,
            });
        },
        label: (_view, props) => {
            const pty = terminals[props.instance || ""];
            return ui.row({ gap: 6, align: "center" }, [
                ui.icon("console", { size: 14, color: props.active ? "icon-strong" : "icon-weak" }),
                ui.text(pty ? pty.Title() : "Terminal", { size: 12, truncate: true }),
            ]);
        },
        onClose: (props) => {
            const pty = terminals[props.instance || ""];
            if (pty) {
                pty.Close();
                delete terminals[pty.Id];
            }
        },
    });

    ctx.AddPanel({
        id: "changes",
        title: "Changes",
        icon: "review",
        wide: true,
        render: (view, props) => {
            const sid = props.sessionId;
            const diff = diffs[sid] || openDiff(sid);
            const session = Sessions.Get(sid);
            let tree = trees[sid];
            if (!tree && session) {
                tree = Workspace.OpenTree(session.directory);
                trees[sid] = tree;
            }
            const mode = diffMode.Get();
            return view.Memo("changes", `${sid}:${diff.Version()}:${mode}:${diffMode.Version()}`, () => {
                const totals = diff.Totals();
                const header = ui.row(
                    { key: "changes-header", w: "full", h: 36, px: 12, gap: 8, align: "center" },
                    [
                        ui.metric({ value: totals.added, text: `+${totals.added}`, color: "status-success" }),
                        ui.metric({ value: totals.removed, text: `-${totals.removed}`, color: "status-danger" }),
                        ui.spacer(),
                        ui.iconButton({
                            key: "changes-options",
                            icon: "settings",
                            label: "Diff options",
                            onPress: view.Handler(() => {
                                Popover.Toggle({
                                    id: "options",
                                    anchorKey: "changes-options",
                                    side: "bottom",
                                    align: "end",
                                    gap: 4,
                                });
                            }),
                        }),
                        ui.iconButton({
                            key: "changes-source",
                            icon: "chevron-down",
                            label: "Compare",
                            onPress: view.Handler(async () => {
                                const picked = await Menu.OpenAsync({
                                    anchorKey: "changes-source",
                                    align: "end",
                                    items: [
                                        { kind: "group", title: "Compare" },
                                        { id: "git", title: "Working tree" },
                                        { id: "branch", title: "Branch" },
                                        { kind: "separator" },
                                        { id: "turn", title: "Last turn" },
                                    ],
                                });
                                if (picked === "git" || picked === "branch" || picked === "turn") {
                                    diff.SetSource(picked);
                                }
                            }),
                        }),
                    ]
                );
                /** @type {UiNode[]} */
                const body = [];
                if (tree) {
                    body.push(
                        ui.fileTree({
                            key: "changes-tree",
                            tree,
                            w: 240,
                            h: "full",
                            onSelect: view.Handler((event) => {
                                if (event.path) {
                                    Layout.OpenPanel("changes", { sessionId: sid, transition: "none" });
                                }
                            }),
                        })
                    );
                }
                body.push(ui.diffView({ key: "changes-diff", diff, mode, grow: 1, h: "full" }));
                return ui.col({ w: "full", h: "full" }, [
                    header,
                    ui.divider(),
                    ui.row({ w: "full", grow: 1, minH: 0 }, body),
                ]);
            });
        },
    });

    ctx.AddPopover({
        id: "options",
        title: "Diff options",
        width: 220,
        render: (view) => {
            const mode = diffMode.Get();
            return ui.col({ pad: 8, gap: 4 }, [
                ui.radio({
                    text: "Split",
                    description: "Old and new side by side",
                    checked: mode === "split",
                    onChange: view.Handler(() => {
                        diffMode.Set("split");
                    }),
                }),
                ui.radio({
                    text: "Unified",
                    checked: mode === "unified",
                    onChange: view.Handler(() => {
                        diffMode.Set("unified");
                    }),
                }),
                ui.divider(),
                ui.flyoutRow({ text: "About diffs", icon: "help", popover: "about" }),
            ]);
        },
    });

    ctx.AddPopover({
        id: "about",
        render: () =>
            ui.markdown({
                source: "**Split** shows old and new side by side.\n\n**Unified** shows one column.",
                pad: 12,
            }),
    });

    ctx.AddFileViewer({
        id: "js",
        title: "JavaScript source",
        extensions: ["js", "mjs", "cjs"],
        render: (_view, props) =>
            ui.codeView({
                key: props.path,
                doc: Workspace.OpenDocument(props.path),
                w: "full",
                h: "full",
                lineWrap: false,
            }),
    });

    ctx.AddCodeBlock({
        id: "outline",
        languages: ["ui"],
        render: (_view, props) => ui.genUi({ source: props.code, w: "full" }),
    });

    ctx.AddCodeBlockAction({
        id: "run",
        languages: ["sh", "bash", "shell"],
        icon: "console",
        title: "Run in a scratch terminal",
        run: (props) => {
            const session = Sessions.Routed();
            if (session) {
                openTerminal(session.id).Write(props.code + "\n");
            }
        },
    });

    ctx.AddLinkHandler({
        id: "localhost",
        priority: 10,
        match: (link) => /^https?:\/\/localhost[:/]/.test(link.href),
        open: (link) => {
            task.spawn(async () => {
                if (preview) {
                    preview.Navigate(link.href);
                } else {
                    preview = await Browser.OpenAsync({ url: link.href, sessionId: link.sessionId });
                }
                Layout.OpenPanel("preview", { sessionId: link.sessionId, background: link.background });
            });
        },
    });

    ctx.AddPanel({
        id: "preview",
        title: "Preview",
        icon: "globe",
        launcher: false,
        render: () => {
            const tab = preview;
            if (!tab) {
                return ui.col({ w: "full", h: "full", center: true }, [
                    ui.text("Open a localhost link to preview it.", { color: "text-weak" }),
                ]);
            }
            return ui.browserSurface({ key: `page-${tab.Id}`, tab, w: "full", h: "full" });
        },
    });

    ctx.AddSlot({
        id: "count",
        at: "session.panel.end",
        render: (_view, props) => {
            const count = props.sessionId ? openTerminals.Get(props.sessionId).length : 0;
            if (count === 0) return null;
            return ui.pill({ text: `${count} terminals`, icon: "console" });
        },
    });

    ctx.AddMcpTool({
        name: "open_terminal",
        description: "Opens a scratch terminal in the routed session and types a command into it.",
        inputSchema: {
            type: "object",
            properties: { command: { type: "string" } },
        },
        call: (args) => {
            const session = Sessions.Routed();
            if (!session) {
                throw new Error("no session is open");
            }
            const pty = openTerminal(session.id);
            if (typeof args.command === "string") {
                pty.Write(args.command + "\n");
            }
            return { terminal: pty.Id };
        },
    });

    Contracts.Provide("workbench.terminals", {
        count: () => Object.keys(terminals).length,
    });

    ctx.Disposing.Connect(() => {
        for (const diff of Object.values(diffs)) diff.Close();
        for (const tree of Object.values(trees)) tree.Close();
    });
});
