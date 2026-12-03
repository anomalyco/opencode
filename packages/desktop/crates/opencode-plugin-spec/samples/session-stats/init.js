// Session stats: the routed session's context tokens, its spend, and its last 20 tool calls in a
// side panel. Shows a command with a keybind and a slash form, a settings row backed by a store,
// a host-owned text field, a cached server read, memoized rendering and a 0-based virtual list.

const plugin = require("@opencode/plugin");
const ui = require("@opencode/ui");
const format = require("./format");

/**
 * @typedef {{ id: string, tool: string, target: string, href?: string, failed: boolean }} ToolCall
 */

const MAX_CALLS = 20;

/**
 * @param {any} messages
 * @param {string} directory
 * @returns {ToolCall[]}
 */
function recentToolCalls(messages, directory) {
    /** @type {ToolCall[]} */
    const calls = [];
    if (!Array.isArray(messages)) {
        return calls;
    }
    for (const message of messages) {
        const parts = message.content || message.parts || [];
        for (const part of parts) {
            if (part.type === "tool") {
                const input = (part.state && part.state.input) || {};
                const file = input.filePath || input.path;
                /** @type {string | undefined} */
                let href;
                if (typeof file === "string" && file.length > 0) {
                    const absolute = file[0] === "/" || file[1] === ":";
                    href = absolute ? `file://${file}` : `file://${directory}/${file}`;
                }
                calls.push({
                    id: String(part.id || part.callID),
                    tool: String(part.name || part.tool),
                    target: String(file || input.command || input.pattern || part.name || part.tool),
                    href,
                    failed: part.state != null && part.state.status === "error",
                });
            }
        }
    }
    return calls;
}

module.exports = plugin.defineWindow((ctx) => {
    const Sessions = ctx.GetService("Sessions");
    const Server = ctx.GetService("Server");
    const Models = ctx.GetService("Models");
    const Store = ctx.GetService("Store");
    const Layout = ctx.GetService("Layout");
    const Links = ctx.GetService("Links");
    const System = ctx.GetService("System");
    const Toast = ctx.GetService("Toast");
    const Commands = ctx.GetService("Commands");
    const Theme = ctx.GetService("Theme");

    const showSpend = Store.Value("show-spend", true);
    const filter = ctx.CreateEditor("");

    ctx.AddCommand({
        id: "open",
        title: "Session stats: Toggle panel",
        description: "Show token usage, spend and recent tool calls",
        keywords: "tokens cost tools usage stats",
        section: "session",
        bind: "mod+shift+s",
        slash: { name: "stats" },
        requiresSession: true,
        run: () => {
            Layout.TogglePanel("main", { transition: "default" });
        },
    });

    ctx.AddSetting({
        id: "show-spend",
        title: "Show session spend",
        description: "Display the session's cost in USD in the Session stats panel",
        keywords: "cost spend usd billing stats",
        render: (view) =>
            ui.switch({
                key: "session-stats-show-spend",
                label: "Show session spend",
                checked: showSpend.Get(),
                onChange: view.Handler((event) => {
                    showSpend.Set(event.checked === true);
                }),
            }),
    });

    ctx.AddPanel({
        id: "main",
        title: "Session stats",
        description: "Tokens, spend and the last 20 tool calls",
        icon: "window-analytics",
        order: 35,
        render: (view, props) => {
            const sid = props.sessionId;
            const session = Sessions.Get(sid);
            const sessionVersion = session ? session.version : 0;
            const messages = Server.Resource(`/api/session/${sid}/message?limit=60&order=desc`, sessionVersion);
            const spendVisible = showSpend.Get();
            const version = `${sid}:${sessionVersion}:${messages.generation}:${spendVisible}:${filter.Version()}:${Theme.Current().id}`;

            return view.Memo("panel", version, () => {
                const needle = filter.Text().trim().toLowerCase();

                let totalTokens = 0;
                /** @type {number | undefined} */
                let limit;
                if (session && session.usage) {
                    const u = session.usage;
                    totalTokens = u.input + u.output + u.reasoning + u.cacheRead + u.cacheWrite;
                    if (session.usageProviderId && session.usageModelId) {
                        limit = Models.Get(session.usageProviderId, session.usageModelId).contextLimit;
                    }
                }
                const tokenLabel =
                    limit && limit > 0
                        ? `${format.int(totalTokens)} / ${format.int(limit)} (${Math.round((totalTokens / limit) * 100)}%)`
                        : format.int(totalTokens);

                /** @type {UiNode[]} */
                const metrics = [
                    ui.col({ grow: 1, gap: 3 }, [
                        ui.text("Context tokens", { size: 12, color: "text-weak" }),
                        ui.metric({
                            value: totalTokens,
                            text: tokenLabel,
                            size: 14,
                            weight: "semibold",
                            color: "text-strong",
                        }),
                    ]),
                ];
                if (spendVisible) {
                    const cost = session ? session.cost : 0;
                    metrics.push(
                        ui.col({ grow: 1, gap: 3 }, [
                            ui.text("Session spend", { size: 12, color: "text-weak" }),
                            ui.metric({
                                value: cost,
                                text: format.usd(cost),
                                size: 14,
                                weight: "semibold",
                                color: "text-strong",
                            }),
                        ])
                    );
                }

                const directory = session && session.directory.length > 0 ? session.directory : props.directory;
                const data = messages.json ? messages.json.data : null;
                /** @type {ToolCall[]} */
                const calls = [];
                for (const call of recentToolCalls(data, directory)) {
                    const matches =
                        needle === "" ||
                        call.tool.toLowerCase().includes(needle) ||
                        call.target.toLowerCase().includes(needle);
                    if (matches) {
                        calls.push(call);
                        if (calls.length >= MAX_CALLS) break;
                    }
                }

                /** @type {UiNode} */
                let list;
                if (calls.length === 0) {
                    const message =
                        sid === ""
                            ? "Open a session to see its tool calls."
                            : needle !== ""
                              ? "No tool calls match the filter."
                              : "This session has no tool calls yet.";
                    list = ui.text(message, { size: 13, color: "text-weak", py: 12 });
                } else {
                    list = ui.virtualList({
                        key: "session-stats-list",
                        w: "full",
                        grow: 1,
                        count: calls.length,
                        estimatedRowHeight: 28,
                        gap: 2,
                        version,
                        rowKey: (index) => calls[index].id,
                        renderRow: (index) => {
                            const call = calls[index];
                            return ui.row(
                                {
                                    key: `tool-${call.id}`,
                                    role: "button",
                                    label: `${call.tool} ${call.target}`,
                                    w: "full",
                                    h: 28,
                                    px: 8,
                                    gap: 8,
                                    align: "center",
                                    radius: 4,
                                    hover: "surface-hover",
                                    press: "surface-press",
                                    hoverGroup: true,
                                    onPress: view.Handler(() => {
                                        if (call.href) {
                                            Links.Open({ href: call.href, sessionId: sid });
                                        } else {
                                            System.CopyText(call.target);
                                            Toast.Info("Copied tool input");
                                        }
                                    }),
                                },
                                [
                                    ui.box({
                                        w: 6,
                                        h: 6,
                                        radius: 3,
                                        fill: call.failed ? "status-danger" : "status-success",
                                    }),
                                    ui.text(call.tool, { size: 12, weight: "medium", mono: true, noWrap: true }),
                                    ui.text(call.target, {
                                        size: 12,
                                        mono: true,
                                        color: "text-weak",
                                        truncate: true,
                                        shrink: true,
                                    }),
                                    ui.icon(call.href ? "arrow-up-right" : "copy", {
                                        size: 14,
                                        color: "icon-weak",
                                        revealOnHover: true,
                                    }),
                                ]
                            );
                        },
                    });
                }

                return ui.col({ w: "full", h: "full", fill: "bg-base", pad: 16, gap: 14 }, [
                    ui.col({ w: "full", pad: 12, radius: 6, fill: "surface-1", border: "border-weak" }, [
                        ui.row({ w: "full", gap: 16 }, metrics),
                    ]),
                    ui.row({ w: "full", gap: 8, align: "center" }, [
                        ui.field({
                            key: "session-stats-filter",
                            editor: filter,
                            placeholder: "Filter tool calls",
                            grow: 1,
                        }),
                        ui.button({
                            key: "session-stats-compact",
                            text: "Compact",
                            variant: "neutral",
                            size: "small",
                            disabled: sid === "",
                            onPress: view.Handler(() => {
                                Commands.Run("session.compact");
                                Toast.Info("Asked the session to compact");
                            }),
                        }),
                    ]),
                    ui.text("Recent tool calls", { size: 12, weight: "medium", color: "text-weak" }),
                    list,
                ]);
            });
        },
    });
});
