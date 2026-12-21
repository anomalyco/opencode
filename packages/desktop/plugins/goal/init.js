// Desktop's built-in Goal plugin (`packages/gui-plugins/src/goal`): the session's `/goal` as a
// pill above its composer with its own glyph, Following goal, Goal paused or Goal reached, and a
// popover with the objective, the last reason and the actions that apply. The server's goal
// plugin owns the goal and serves it over its RPC (`opencode.goal`): `get` reads it, `changed`
// keeps it current, and the actions run `/goal pause|resume|clear` as the session's command.

const plugin = require("@opencode/plugin");
const ui = require("@opencode/ui");
const machine = require("./machine");

// The pill and the popover's status line of each goal status (`renderer.tsx`). The glyphs are the
// plugin's own `icons/*.svg`, tinted by `tone`.
const VIEWS = {
    active: { label: "active", status: "statusActive", icon: "active", tone: "accent", color: "text-interactive" },
    paused: { label: "paused", status: "statusPaused", icon: "paused", tone: "warning", color: "status-warning" },
    complete: { label: "reached", status: "statusFinished", icon: "complete", tone: "success", color: "status-success" },
};

// `goal.css`: the objective and reason in 13 pt body text, the status line in 12 pt.
const BODY = Object.freeze({ size: 13, lineHeight: 20, tracking: -0.04, color: "text-chrome", dir: "auto", wrap: true });
const STATUS = Object.freeze({ size: 12, lineHeight: 18, tracking: 0.05 });
// The host popover is 320 wide inside a 0.5 hairline, with a 4 pt inset; the panel pads 8 more.
const POPOVER_INNER = 319;
const INSET = 12;

module.exports = plugin.defineWindow((ctx) => {
    const I18n = ctx.GetService("I18n");
    const Sessions = ctx.GetService("Sessions");
    const Server = ctx.GetService("Server");
    const Servers = ctx.GetService("Servers");
    const Toast = ctx.GetService("Toast");
    const Popover = ctx.GetService("Popover");
    const state = machine.new();
    // Fired on every real change: it redraws the window and keys the menu's memo.
    const changed = ctx.CreateSignal();
    let attachTimer = null;
    let disposed = false;
    // Attempt numbers are unique across snapshots, retries, and independent user commands.
    const timers = new Map();
    // `machine.goal` is only ever non-null for `state.target.key` (detached entries become
    // `stale` or `empty`), so `hasGoal` tracks `shown()[1] != null` across every `dispatch`.
    let hasGoal = false;
    // Write-through cache kept fresh by `Server.Connected` (sorted ahead of
    // `Sessions.RoutedChanged` in `fire_watched`) when that signal exists.
    const tracksServer = Server.Connected != null;
    let cachedServer = null;

    function readServer() {
        const server = Servers && typeof Servers.Current === "function" ? Servers.Current() || "" : "";
        if (tracksServer) {
            cachedServer = server;
        }
        return server;
    }

    function currentServer() {
        return cachedServer !== null ? cachedServer : readServer();
    }

    function keyFor(sessionId) {
        return machine.sessionKey(readServer(), sessionId);
    }

    function cancelTimer(attempt) {
        const handle = timers.get(attempt);
        if (handle != null) {
            timers.delete(attempt);
            task.cancel(handle);
        }
    }

    function armTimer(attempt, delay, event) {
        timers.set(attempt, task.delay(delay, () => {
            if (timers.delete(attempt)) {
                dispatch(event);
            }
        }));
    }

    function nowSeconds() {
        return Date.now() / 1000;
    }

    function cancelAttachTimer() {
        if (attachTimer != null) {
            task.cancel(attachTimer);
            attachTimer = null;
        }
    }

    ctx.Disposing.Connect(() => {
        disposed = true;
        cancelAttachTimer();
        for (const handle of timers.values()) {
            task.cancel(handle);
        }
        timers.clear();
    });

    // Runs one request under `attempt` and settles it once: its answer, or its timeout.
    function guard(attempt, timeout, request, done, timedOut) {
        armTimer(attempt, timeout, timedOut);
        task.spawn(async () => {
            if (!timers.has(attempt)) {
                return;
            }
            // A window without a server (a fixture run) answers nothing.
            let res;
            try {
                res = (await request()) || { ok: false, status: 0, text: "", error: "" };
            } catch (err) {
                res = { ok: false, status: 0, text: "", error: String(err) };
            }
            if (timers.has(attempt)) {
                cancelTimer(attempt);
                dispatch(done(res));
            }
        });
    }

    function run(effects) {
        for (const effect of effects) {
            if (effect.type === "fetch") {
                const attempt = effect.attempt;
                const path = `/api/rpc/opencode.goal/get?location%5Bdirectory%5D=${Server.EncodeUri(effect.directory)}`;
                const body = { input: { sessionID: effect.session } };
                guard(
                    attempt,
                    machine.SNAPSHOT_TIMEOUT,
                    () => Server.RequestAsync("POST", path, body),
                    (res) => {
                        if (!res.ok || res.json === null || typeof res.json !== "object") {
                            return { type: "snapshot.failed", attempt };
                        }
                        const json = res.json;
                        let hasOutput = false;
                        let output;
                        if (Object.prototype.hasOwnProperty.call(json, "output")) {
                            hasOutput = true;
                            output = json.output;
                        } else if (
                            json.data !== null &&
                            typeof json.data === "object" &&
                            Object.prototype.hasOwnProperty.call(json.data, "output")
                        ) {
                            hasOutput = true;
                            output = json.data.output;
                        }
                        if (!hasOutput) {
                            return { type: "snapshot.failed", attempt };
                        }
                        if (output === null) {
                            return { type: "snapshot.loaded", attempt, goal: null };
                        }
                        const parsed = machine.parse(output);
                        if (parsed === null) {
                            return { type: "snapshot.failed", attempt };
                        }
                        return { type: "snapshot.loaded", attempt, goal: parsed };
                    },
                    { type: "snapshot.failed", attempt }
                );
            } else if (effect.type === "schedule-attach") {
                cancelAttachTimer();
                const token = effect.token;
                attachTimer = task.delay(effect.delay, () => {
                    attachTimer = null;
                    dispatch({ type: "attach.due", token, now: nowSeconds() });
                });
            } else if (effect.type === "cancel-attach") {
                cancelAttachTimer();
            } else if (effect.type === "schedule-retry") {
                const attempt = effect.attempt;
                armTimer(attempt, effect.delay, { type: "retry.due", attempt });
            } else if (effect.type === "cancel-timer") {
                cancelTimer(effect.attempt);
            } else if (effect.type === "command") {
                const attempt = effect.attempt;
                const key = effect.key;
                const session = effect.session;
                const body = { name: "goal", text: effect.action };
                guard(
                    attempt,
                    machine.COMMAND_TIMEOUT,
                    () => Server.RequestAsync("POST", `/api/session/${Server.EncodeUri(session)}/command`, body),
                    (res) => ({
                        type: "command.settled",
                        key,
                        attempt,
                        error: res.ok ? null : res.error || "",
                    }),
                    { type: "command.timed-out", key, attempt }
                );
            } else if (effect.type === "toast-error") {
                Toast.Error(I18n.T("requestFailed"), effect.message);
            }
        }
    }

    // Only the routed session can have a visible pill. Starting a fetch or a retry is not
    // a visual change. A new objective, status, reason or set of enabled menu actions is.
    function shown() {
        const target = state.target;
        if (target == null) {
            return [null, null, false];
        }
        const goal = machine.goal(state, target.key);
        if (goal == null) {
            return [null, null, false];
        }
        return [target.key, goal, machine.busy(state, target.key)];
    }

    function dispatch(event) {
        if (disposed) {
            return;
        }
        const [previous, oldGoal, oldBusy] = shown();
        const effects = machine.step(state, event);
        const [key, goal, busy] = shown();
        hasGoal = goal != null;
        const moved =
            goal != null &&
            oldGoal != null &&
            (goal.status !== oldGoal.status ||
                goal.objective !== oldGoal.objective ||
                goal.reason !== oldGoal.reason);
        if (key !== previous || oldBusy !== busy || moved) {
            changed.Fire();
        }
        run(effects);
    }

    // The goal attaches to the routed session and its folder, again when either changes (including
    // `session.moved` directory updates, which `Sessions.RoutedChanged` tracks). Other session
    // fields (title, cost, messages) leave the goal as it is without triggering a session sweep.
    function attach(session) {
        if (session && session.id !== "") {
            const server = currentServer();
            const key = machine.sessionKey(server, session.id);
            // The machine keeps an attach to its own target as it is (`machine.step`).
            const t = state.target;
            if (t && t.key === key && t.directory === session.directory) {
                return;
            }
            dispatch({
                type: "attach",
                server,
                session: session.id,
                directory: session.directory,
                now: nowSeconds(),
            });
        } else if (state.target != null || state.pace.kind !== "idle") {
            dispatch({ type: "detach" });
        }
    }
    Sessions.RoutedChanged.Connect(attach);
    if (Server.Connected != null) {
        Server.Connected.Connect((up) => {
            const server = readServer();
            const routed = Sessions.Routed();
            dispatch({
                type: "server.connected",
                up: Boolean(up),
                server,
                now: nowSeconds(),
                routedSession: routed && routed.id !== "" ? routed.id : null,
                routedDirectory: routed && routed.id !== "" ? routed.directory : null,
            });
            if (up) {
                attach(routed);
            }
        });
    }
    attach(Sessions.Routed());

    Server.OnEvent("rpc.opencode.goal.changed").Connect((event) => {
        const srv = typeof event.serverId === "string" ? event.serverId : readServer();
        const payload = event.data;
        const data =
            payload !== null && typeof payload === "object" && payload.sessionID == null
                ? payload.data
                : payload;
        if (data === null || typeof data !== "object" || typeof data.sessionID !== "string" || data.sessionID === "") {
            dispatch({ type: "invalidate", server: srv, key: null, now: nowSeconds() });
            return;
        }
        const key = machine.sessionKey(srv, data.sessionID);
        if (data.goal === null) {
            dispatch({ type: "changed", key, goal: null });
            return;
        }
        const parsed = machine.parse(data.goal);
        if (parsed !== null) {
            dispatch({ type: "changed", key, goal: parsed });
            return;
        }
        dispatch({ type: "invalidate", server: srv, key, now: nowSeconds() });
    });

    ctx.AddComposerPill({
        id: "goal",
        show(props) {
            if (!hasGoal || !props.sessionId || state.target.session !== props.sessionId) {
                return null;
            }
            const goal = machine.goal(state, keyFor(props.sessionId));
            if (goal == null) {
                return null;
            }
            const view = VIEWS[goal.status];
            return { label: I18n.T(view.label), icon: view.icon, tone: view.tone };
        },
        // The popover is all the plugin's (`renderer.tsx`, `goal.css`): the objective, then,
        // once the goal has a reason, a hairline and the colored status over the reason, then
        // Pause or Resume beside a red Clear, or only Dismiss once the goal is reached, each
        // waiting while one runs.
        renderMenu(view, props) {
            const sid = props.sessionId;
            const server = readServer();
            const skey = machine.sessionKey(server, sid);
            return view.Memo(`goal-menu-${sid}`, `${changed.Version()}:${I18n.Locale().id}:${server}`, () => {
                const goal = machine.goal(state, skey);
                if (goal == null) {
                    return null;
                }
                const busy = machine.busy(state, skey);
                function button(action, labelKey, variant) {
                    const btnProps = {
                        key: `goal-${labelKey}`,
                        text: I18n.T(labelKey),
                        size: "small",
                        disabled: busy,
                        onPress: () => {
                            Popover.Close();
                            dispatch({ type: "command", key: skey, session: sid, action });
                        },
                    };
                    if (variant != null) {
                        btnProps.variant = variant;
                    }
                    return ui.button(btnProps);
                }
                const actions = [];
                if (goal.status === "active") {
                    actions.push(button("pause", "pause"));
                } else if (goal.status === "paused") {
                    actions.push(button("resume", "resume"));
                }
                // A reached goal has nothing left to stop, so clearing it only dismisses the pill.
                if (goal.status === "complete") {
                    actions.push(button("clear", "dismiss"));
                } else {
                    actions.push(button("clear", "clear", "danger"));
                }
                const children = [
                    ui.col({ key: "goal-objective", w: "full", maxH: 160, scrollY: true }, [
                        ui.text(goal.objective, BODY, { selectable: true }),
                    ]),
                ];
                // Until the goal has a reason, the status is the pill's alone.
                const reason = goal.reason;
                if (reason) {
                    const look = VIEWS[goal.status];
                    children.push(
                        ui.col({ key: "goal-divider", w: POPOVER_INNER, h: 0.5, ml: -INSET, fill: "border-base" })
                    );
                    children.push(
                        ui.col({ key: "goal-why", w: "full" }, [
                            ui.text(I18n.T(look.status), STATUS, { key: "goal-status", color: look.color }),
                            // Bound the reason vertically like the objective so long reviewer verdicts
                            // never push the Dismiss / Clear action row out of the popover.
                            ui.col({ key: "goal-reason-scroll", w: "full", maxH: 160, scrollY: true }, [
                                ui.text(reason, BODY, { key: "goal-reason", selectable: true }),
                            ]),
                        ])
                    );
                }
                children.push(ui.row({ key: "goal-actions", w: "full", gap: 8, wrap: true, pt: 4 }, actions));
                return ui.col({ key: "goal-panel", w: "full", gap: 8, pt: 4, px: INSET - 4, pb: 8 }, children);
            });
        },
    });

    ctx.AddCommand({
        id: "clear",
        title: I18n.T("clearCommand"),
        description: I18n.T("clearDescription"),
        keywords: "goal clear dismiss reached remove",
        section: "session",
        requiresSession: true,
        hidden: () => {
            if (!hasGoal) {
                return true;
            }
            const session = Sessions.Routed();
            return session == null || machine.goal(state, keyFor(session.id)) == null;
        },
        enabled: () => {
            if (!hasGoal) {
                return false;
            }
            const session = Sessions.Routed();
            if (session == null) {
                return false;
            }
            const skey = keyFor(session.id);
            return machine.goal(state, skey) != null && !machine.busy(state, skey);
        },
        run: () => {
            if (!hasGoal) {
                return false;
            }
            const session = Sessions.Routed();
            if (session == null) {
                return false;
            }
            const skey = keyFor(session.id);
            if (machine.goal(state, skey) == null) {
                return false;
            }
            Popover.Close();
            dispatch({ type: "command", key: skey, session: session.id, action: "clear" });
            return null;
        },
    });
});
