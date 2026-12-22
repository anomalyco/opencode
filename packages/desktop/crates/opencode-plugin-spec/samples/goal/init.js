// Goal: the session's /goal as a pill above its composer, with Pause, Resume and Clear in the
// popover it opens. Shows server requests in async tasks, server events as signals, a plugin
// signal as a memo version, and a composer pill whose popover the host owns.

const plugin = require("@opencode/plugin");
const ui = require("@opencode/ui");

/**
 * @typedef {{ status: "active" | "paused" | "complete", objective: string }} Goal
 * @typedef {"pause" | "resume" | "clear"} Action
 */

/**
 * @param {any} value
 * @returns {Goal | undefined}
 */
function parseGoal(value) {
    if (!value || typeof value !== "object" || typeof value.objective !== "string") {
        return undefined;
    }
    const status = value.status;
    if (status === "active" || status === "paused" || status === "complete") {
        return { status, objective: value.objective };
    }
    return undefined;
}

module.exports = plugin.defineWindow((ctx) => {
    const Sessions = ctx.GetService("Sessions");
    const Server = ctx.GetService("Server");
    const Toast = ctx.GetService("Toast");
    const Popover = ctx.GetService("Popover");

    /** @type {Record<string, Goal | undefined>} */
    const goals = {};
    /** @type {Record<string, boolean | undefined>} */
    const busy = {};
    // Fired on every real change: it redraws the window, and its version keys the menu's memo.
    const changed = ctx.CreateSignal();

    /**
     * @param {string} sessionId
     * @param {string} directory
     */
    function load(sessionId, directory) {
        task.spawn(async () => {
            const path = `/api/rpc/opencode.goal/get?location%5Bdirectory%5D=${Server.EncodeUri(directory)}`;
            const res = await Server.RequestAsync("POST", path, { input: { sessionID: sessionId } });
            if (res.ok && res.json) {
                const output = res.json.output || (res.json.data && res.json.data.output);
                goals[sessionId] = parseGoal(output);
                changed.Fire();
            }
        });
    }

    /**
     * @param {string} sessionId
     * @param {Action} action
     */
    function run(sessionId, action) {
        Popover.Close();
        busy[sessionId] = true;
        changed.Fire();
        task.spawn(async () => {
            const res = await Server.RequestAsync("POST", `/api/session/${sessionId}/command`, {
                name: "goal",
                text: action,
            });
            delete busy[sessionId];
            if (!res.ok) {
                Toast.Error("Couldn't update the goal", res.error);
            }
            changed.Fire();
        });
    }

    Server.OnEvent("rpc.opencode.goal.changed").Connect((event) => {
        const data = event.data.sessionID ? event.data : event.data.data;
        if (data && typeof data.sessionID === "string") {
            goals[data.sessionID] = parseGoal(data.goal);
            changed.Fire();
        }
    });

    Sessions.RoutedChanged.Connect((session) => {
        if (session && goals[session.id] == null) {
            load(session.id, session.directory);
        }
    });

    const routed = Sessions.Routed();
    if (routed) {
        load(routed.id, routed.directory);
    }

    ctx.AddComposerPill({
        id: "goal",
        show: (props) => {
            const goal = goals[props.sessionId];
            if (!goal) {
                return null;
            }
            if (goal.status === "paused") {
                return { label: "Goal paused", icon: "circle-exclamation", tone: "warning", title: goal.objective };
            }
            if (goal.status === "complete") {
                return { label: "Goal met", icon: "circle-check", tone: "success", title: goal.objective };
            }
            return { label: "Goal", icon: "outline-steer", title: goal.objective };
        },
        renderMenu: (view, props) => {
            const sid = props.sessionId;
            return view.Memo("goal-menu", `${sid}:${changed.Version()}`, () => {
                const goal = goals[sid];
                const disabled = busy[sid] === true;
                /** @type {UiNode[]} */
                const actions = [ui.spacer()];
                if (goal && goal.status === "active") {
                    actions.push(
                        ui.button({
                            key: "goal-pause",
                            text: "Pause",
                            icon: "stop",
                            variant: "ghost",
                            size: "small",
                            disabled,
                            onPress: view.Handler(() => {
                                run(sid, "pause");
                            }),
                        })
                    );
                } else if (goal && goal.status === "paused") {
                    actions.push(
                        ui.button({
                            key: "goal-resume",
                            text: "Resume",
                            icon: "refresh",
                            variant: "ghost",
                            size: "small",
                            disabled,
                            onPress: view.Handler(() => {
                                run(sid, "resume");
                            }),
                        })
                    );
                }
                actions.push(
                    ui.button({
                        key: "goal-clear",
                        text: "Clear",
                        icon: "outline-trash",
                        variant: "ghost",
                        size: "small",
                        disabled,
                        onPress: view.Handler(() => {
                            run(sid, "clear");
                        }),
                    })
                );
                return ui.row({ key: "goal-actions", w: "full", gap: 4, px: 4, pt: 4 }, actions);
            });
        },
    });

    ctx.AddCommand({
        id: "clear",
        title: "Goal: Clear",
        section: "session",
        slash: { name: "goal-clear" },
        requiresSession: true,
        run: () => {
            const session = Sessions.Routed();
            if (!session) {
                return false;
            }
            run(session.id, "clear");
        },
    });
});
