// A location's MCP servers as Session details drives them (`server-panel.tsx`'s MCP controller):
// connects, disconnects and sign-ins through `machine.mcp`, the error dialog the MCP rows open
// (`McpErrorDialog`), and the sign-in dialog that also takes the redirect URL pasted from the
// browser (`McpSignInDialog`, driven by `signin`).

const ui = require("@opencode/ui");
const machine = require("./machine");
let _signin = null;
function getSignin() {
    return _signin || (_signin = require("./signin.js"));
}

const mcp = {};

function find(list, name) {
    for (const item of list) {
        if (item.name === name) {
            return item;
        }
    }
    return null;
}

mcp.state = function (env, directory) {
    let state = env.states[directory];
    if (state == null) {
        state = machine.mcpInitial();
        env.states[directory] = state;
    }
    return state;
};

// Steps `directory`'s MCP machine with `event` and runs what it asks for.
mcp.dispatch = function (env, directory, event) {
    if (
        (event.type === "toggle.requested" || event.type === "error.opened") &&
        env.isRouteSettled != null &&
        !env.isRouteSettled()
    ) {
        return;
    }
    const [state, effects] = machine.mcp(mcp.state(env, directory), event);
    env.states[directory] = state;
    for (const effect of effects) {
        if (effect.type === "run-toggle") {
            runToggle(env, directory, effect);
        } else if (effect.type === "open-external") {
            env.System.OpenExternal(effect.url);
        } else if (effect.type === "open-sign-in") {
            startSignIn(env, directory, effect.name, effect.signIn);
        } else if (effect.type === "open-dialog") {
            // One dialog at a time: a sign-in on show ends as its dialog closes.
            if (env.signIn.current) {
                mcp.signInDismissed(env);
            }
            env.Dialog.Open("mcp-error", { attempt: effect.attempt, name: effect.name, directory });
        } else if (effect.type === "close-dialog") {
            if (env.Dialog.IsOpen("mcp-error")) {
                env.Dialog.Close();
            }
        } else if (effect.type === "toast-failed") {
            env.Toast.Error(env.I18n.T("requestFailed"), effect.message);
        } else if (effect.type === "toast-timed-out") {
            env.Toast.Error(env.I18n.T("requestFailed"), env.I18n.T("mcp.timedOut", { name: effect.name }));
        }
    }
    env.redraw();
};

// `run-toggle`: connects or disconnects the server, or starts its browser sign-in when it needs
// one, then reads the list again, all within the attempt's timeout.
function runToggle(env, directory, effect) {
    const name = effect.name;
    const attempt = effect.attempt;
    const enabled = effect.enabled;
    const loc = env.location(directory);
    task.delay(effect.timeout, () => {
        mcp.dispatch(env, directory, { type: "toggle.timed-out", name, attempt });
    });
    task.spawn(async () => {
        function failed(error) {
            mcp.dispatch(env, directory, {
                type: "toggle.failed",
                name,
                attempt,
                error: error || "",
                server: false,
            });
        }
        if (!env.Server.CanWrite()) {
            return failed(env.I18n.T("readOnly"));
        }
        const res = await env.Server.RequestAsync("GET", "/api/mcp" + loc);
        if (!res.ok) {
            return failed(res.error);
        }
        const found = find(env.servers(res.json), name);
        if (found == null) {
            mcp.dispatch(env, directory, { type: "toggle.succeeded", name, attempt });
            return;
        }
        const verb = !enabled ? "disconnect" : found.status !== "needs_auth" ? "connect" : null;
        if (verb) {
            const done = await env.Server.RequestAsync(
                "POST",
                `/api/experimental/mcp/${env.Server.EncodeUri(name)}/${verb}${loc}`
            );
            if (!done.ok) {
                return failed(done.error);
            }
        }
        env.invalidate();
        const listed = await env.Server.RequestAsync("GET", "/api/mcp" + loc);
        if (!listed.ok) {
            return failed(listed.error);
        }
        const current = find(env.servers(listed.json), name);
        const integration = current ? current.integrationID : null;
        if (enabled && current && current.status === "needs_auth" && integration) {
            const id = env.Server.EncodeUri(integration);
            const info = await env.Server.RequestAsync("GET", `/api/integration/${id}${loc}`);
            if (!info.ok) {
                return failed(info.error);
            }
            const data =
                info.json && typeof info.json === "object" && info.json.data && typeof info.json.data === "object"
                    ? info.json.data
                    : {};
            let method = null;
            const methods = Array.isArray(data.methods) ? data.methods : [];
            for (const m of methods) {
                if (
                    m &&
                    typeof m === "object" &&
                    m.type === "oauth" &&
                    (!Array.isArray(m.form) || m.form.length === 0)
                ) {
                    method = m;
                    break;
                }
            }
            if (method == null) {
                return failed(env.I18n.T("mcp.interactiveAuth", { name }));
            }
            const started = await env.Server.RequestAsync(
                "POST",
                `/api/integration/${id}/connect/oauth${loc}`,
                { methodID: method.id }
            );
            if (!started.ok) {
                return failed(started.error);
            }
            const a =
                started.json &&
                typeof started.json === "object" &&
                started.json.data &&
                typeof started.json.data === "object"
                    ? started.json.data
                    : started.json || {};
            const time = a.time && typeof a.time === "object" ? a.time : {};
            mcp.dispatch(env, directory, {
                type: "toggle.authorizing",
                name,
                attempt,
                url: a.url || "",
                signIn: a.paste
                    ? {
                          integrationID: integration,
                          attemptID: a.attemptID || "",
                          url: a.url || "",
                          lifetime: (time.expires ?? 0) - (time.created ?? 0),
                      }
                    : null,
            });
        }
        // A successful answer can still leave the connection failed.
        if (current && current.status === "failed") {
            mcp.dispatch(env, directory, {
                type: "toggle.failed",
                name,
                attempt,
                error: current.error || "",
                server: true,
            });
            return;
        }
        mcp.dispatch(env, directory, { type: "toggle.succeeded", name, attempt });
    });
}

// The sign-in's own requests, under `/api/integration/<id>/connect/oauth/<attempt>`.
function attemptPath(env, s, tail) {
    const id = env.Server.EncodeUri(s.integrationID);
    const attempt = env.Server.EncodeUri(s.attemptID);
    return `/api/integration/${id}/connect/oauth/${attempt}${tail}${env.location(s.directory)}`;
}

function cancelHandle(t) {
    if (t != null) {
        try {
            task.cancel(t);
        } catch {
            // Already settled.
        }
    }
}

// `polled`'s outcome from a status answer (`McpSignInAttemptStatus`).
function outcomeOf(res) {
    if (!res.ok) {
        return { status: "unreachable", message: res.error || "" };
    }
    const d =
        res.json && typeof res.json === "object" && res.json.data && typeof res.json.data === "object"
            ? res.json.data
            : res.json || {};
    if (d.status === "complete") {
        return { status: "complete" };
    } else if (d.status === "expired") {
        return { status: "expired" };
    } else if (d.status === "failed") {
        return { status: "failed", message: d.message || "" };
    }
    return { status: "pending" };
}

// Steps the sign-in on show with `event` and runs what it asks for.
mcp.signInStep = function (env, event) {
    const s = env.signIn.current;
    if (s == null) {
        return;
    }
    const [state, effects] = getSignin().step(s.state, event);
    s.state = state;
    runSignIn(env, s, effects);
    env.redraw();
};

// `createMcpSignIn`'s driver: the machine decides when each request and timer starts and stops.
function runSignIn(env, s, effects) {
    for (const effect of effects) {
        if (effect.type === "deadline.start") {
            cancelHandle(s.deadline);
            s.deadline = task.delay(effect.delay / 1000, () => {
                mcp.signInStep(env, { type: "waiting.timed-out" });
            });
        } else if (effect.type === "deadline.clear") {
            cancelHandle(s.deadline);
            s.deadline = null;
        } else if (effect.type === "poll") {
            cancelHandle(s.poll);
            const pollAttempt = effect.pollAttempt;
            s.poll = task.delay(effect.delay, () => {
                s.poll = task.spawn(async () => {
                    const outcome = outcomeOf(await env.Server.RequestAsync("GET", attemptPath(env, s, "")));
                    mcp.signInStep(env, { type: "polled", pollAttempt, outcome });
                });
            });
        } else if (effect.type === "poll.abort") {
            cancelHandle(s.poll);
            s.poll = null;
        } else if (effect.type === "submit") {
            cancelHandle(s.submit);
            const submitAttempt = effect.submitAttempt;
            const code = effect.code;
            s.submit = task.spawn(async () => {
                const res = await env.Server.RequestAsync("POST", attemptPath(env, s, "/complete"), { code });
                if (res.ok) {
                    mcp.signInStep(env, { type: "submit.succeeded", submitAttempt });
                } else {
                    mcp.signInStep(env, {
                        type: "submit.failed",
                        submitAttempt,
                        message: res.error || "",
                    });
                }
            });
        } else if (effect.type === "submit.abort") {
            cancelHandle(s.submit);
            s.submit = null;
        } else if (effect.type === "sync") {
            cancelHandle(s.sync);
            const syncAttempt = effect.syncAttempt;
            s.sync = task.delay(effect.timeout, () => {
                mcp.signInStep(env, { type: "sync.timed-out", syncAttempt });
            });
            task.spawn(async () => {
                env.invalidate();
                const res = await env.Server.RequestAsync("GET", "/api/mcp" + env.location(s.directory));
                if (res.ok) {
                    mcp.signInStep(env, { type: "sync.succeeded", syncAttempt });
                } else {
                    mcp.signInStep(env, {
                        type: "sync.failed",
                        syncAttempt,
                        message: res.error || "",
                    });
                }
            });
        } else if (effect.type === "sync.clear") {
            cancelHandle(s.sync);
            s.sync = null;
        } else if (effect.type === "refresh") {
            env.invalidate();
        } else if (effect.type === "open-external") {
            env.System.OpenExternal(effect.url);
        } else if (effect.type === "cancel") {
            task.spawn(async () => {
                await env.Server.RequestAsync("DELETE", attemptPath(env, s, ""));
            });
        } else if (effect.type === "close") {
            if (env.signIn.current === s) {
                env.signIn.current = null;
                env.Dialog.Close();
            }
        }
    }
}

// The sign-in dialog closed (Esc, outside it, its close button, or another dialog in its place):
// an attempt still waiting ends.
mcp.signInDismissed = function (env) {
    mcp.signInStep(env, { type: "disposed" });
    env.signIn.current = null;
};

// `open-sign-in`: the dialog takes over from any sign-in on show, focuses its field and starts
// the attempt's deadline and its first status poll (`startMcpSignIn`).
function startSignIn(env, directory, name, s) {
    mcp.signInDismissed(env);
    const [state, effects] = getSignin().start(s.url, s.lifetime);
    const current = {
        name,
        directory,
        integrationID: s.integrationID,
        attemptID: s.attemptID,
        state,
        deadline: null,
        poll: null,
        submit: null,
        sync: null,
    };
    env.signIn.current = current;
    env.editor.SetText("");
    env.Dialog.Open("mcp-sign-in", {});
    env.editor.Focus();
    runSignIn(env, current, effects);
}

// Text 13 on 20 at 440, tracking -0.04 (the dialogs' body copy).
function body(words, color) {
    return ui.text(words, {
        size: 13,
        weight: "regular",
        lineHeight: 20,
        tracking: -0.04,
        color: color || "text-muted",
        wrap: true,
        w: "full",
    });
}

// `McpSignInDialog`: what to do, how it stands, Open browser or Retry, and the redirect URL's
// field with Continue while the server waits.
mcp.renderSignIn = function (env, view) {
    const s = env.signIn.current;
    if (s == null) {
        return null;
    }
    const I18n = env.I18n;
    const v = getSignin().view(s.state);
    const children = [body(I18n.T("mcp.signIn.description", { name: s.name }))];
    const failure = v.failure;
    if (failure) {
        const words =
            failure.type === "auth-expired"
                ? I18n.T("mcp.signIn.failed", { error: I18n.T("mcp.signIn.expired") })
                : failure.type === "auth-failed"
                  ? I18n.T("mcp.signIn.failed", { error: failure.message })
                  : failure.type === "sync-failed"
                    ? I18n.T("mcp.signIn.syncFailed", { name: s.name, error: failure.message })
                    : I18n.T("mcp.timedOut", { name: s.name });
        children.push(
            ui.col({ key: "mcp-sign-in-failure", role: "alert", w: "full" }, [body(words, "status-danger")])
        );
    } else {
        children.push(
            ui.row({ key: "mcp-sign-in-waiting", gap: 8, align: "center" }, [
                ui.loader({ size: 16 }),
                ui.text(I18n.T("mcp.signIn.waiting"), {
                    size: 13,
                    weight: "regular",
                    lineHeight: 20,
                    tracking: -0.04,
                    color: "text-muted",
                }),
            ])
        );
    }
    if (v.showOpenBrowser || v.canRetry) {
        const actions = [];
        if (v.showOpenBrowser) {
            actions.push(
                ui.button({
                    key: "mcp-sign-in-open-browser",
                    text: I18n.T("mcp.signIn.openBrowser"),
                    icon: "arrow-up-right",
                    variant: "neutral",
                    onPress: () => {
                        mcp.signInStep(env, { type: "browser.open" });
                    },
                })
            );
        }
        if (v.canRetry) {
            actions.push(
                ui.button({
                    key: "mcp-sign-in-retry",
                    text: I18n.T("tryAgain"),
                    variant: "neutral",
                    onPress: () => {
                        mcp.signInStep(env, { type: "retry.requested" });
                    },
                })
            );
        }
        children.push(ui.row({ key: "mcp-sign-in-actions", gap: 8, align: "center" }, actions));
    }
    if (v.showForm) {
        const entry = v.entryError;
        const entryText =
            entry == null
                ? null
                : entry.type === "rejected"
                  ? entry.message
                  : I18n.T("mcp.signIn.paste.required");
        const form = [
            ui.col({ w: "full", gap: 8 }, [
                ui.text(I18n.T("mcp.signIn.paste.label"), {
                    size: 13,
                    weight: "medium",
                    lineHeight: 16,
                    tracking: -0.04,
                    color: "text-chrome",
                }),
                ui.field({
                    key: "mcp-sign-in-field",
                    editor: env.editor,
                    w: "full",
                    placeholder: I18n.T("mcp.signIn.paste.placeholder"),
                    invalid: entryText != null,
                    readOnly: v.locked,
                    label: I18n.T("mcp.signIn.paste.label"),
                }),
            ]),
        ];
        if (entryText) {
            form.push(
                ui.text(entryText, {
                    key: "mcp-sign-in-error",
                    role: "alert",
                    size: 12,
                    weight: "regular",
                    lineHeight: 16,
                    color: "status-danger",
                    wrap: true,
                    w: "full",
                    mt: -16,
                })
            );
        }
        form.push(
            ui.row({}, [
                ui.button({
                    key: "mcp-sign-in-continue",
                    text: I18n.T("continue"),
                    variant: "contrast",
                    disabled: v.locked,
                    onPress: () => {
                        mcp.signInStep(env, { type: "paste.submitted" });
                    },
                }),
            ])
        );
        children.push(ui.col({ key: "mcp-sign-in-form", w: "full", gap: 20 }, form));
    }
    // `Dialog`'s 480 by 368 frame.
    return ui.col({ key: "mcp-sign-in", w: "full", h: 368 }, [
        ui.dialogHeader({ title: I18n.T("mcp.signIn.open", { name: s.name }) }),
        ui.col({ key: "mcp-sign-in-body", w: "full", px: 12, pb: 12, gap: 20 }, children),
    ]);
};

// `McpErrorDialog`: the server's name and "Connection failed", the error in a scrolling,
// selectable block, and Copy details, Disable and Retry under it (`ErrorDetails`).
mcp.renderError = function (env, view, data, status) {
    if (!data || typeof data !== "object") {
        return null;
    }
    const directory = data.directory;
    const attempt = data.attempt;
    const current = machine.mcpDialog(
        mcp.state(env, directory),
        attempt,
        status ? status.status : null
    );
    if (current == null) {
        return null;
    }
    const I18n = env.I18n;
    const name = current.name;
    const error = current.error;
    function toggle(enabled) {
        mcp.dispatch(env, directory, {
            type: "toggle.requested",
            name,
            enabled,
            status: status ? status.status : null,
        });
    }
    // `Dialog`'s 480 by 368 frame: the error scrolls within it.
    return ui.col({ key: "session-mcp-error", w: "full", h: 368 }, [
        ui.dialogHeader({ title: name, description: I18n.T("mcp.error.status") }),
        ui.col({ key: "session-mcp-error-body", w: "full", grow: 1, minH: 0 }, [
            ui.col(
                { key: "error-details", w: "full", grow: 1, minH: 0, gap: 12, px: 16, pb: 16 },
                [
                    ui.col(
                        {
                            key: "error-details-text",
                            w: "full",
                            grow: 1,
                            minH: 0,
                            scrollY: true,
                            py: 8,
                            px: 12,
                            radius: 6,
                            fill: "surface-3",
                        },
                        [
                            ui.text(error, {
                                size: 12,
                                lineHeight: 18,
                                mono: true,
                                color: "text-chrome",
                                wrap: true,
                                selectable: true,
                                w: "full",
                            }),
                        ]
                    ),
                    ui.row({ key: "error-details-actions", w: "full", gap: 8 }, [
                        ui.button({
                            key: "error-details-copy",
                            text: I18n.T(current.copied ? "copied" : "mcp.error.copy"),
                            icon: current.copied ? "check" : "copy",
                            variant: "ghost-muted",
                            onPress: () => {
                                env.System.CopyText(I18n.T("mcp.error.details", { name, error }));
                                mcp.dispatch(env, directory, { type: "error.copied", attempt, error });
                            },
                        }),
                        ui.spacer(),
                        ui.button({
                            key: "error-details-disable",
                            text: I18n.T("mcp.error.disable"),
                            variant: "ghost",
                            disabled: current.busy,
                            onPress: () => {
                                toggle(false);
                            },
                        }),
                        ui.button({
                            key: "error-details-retry",
                            text: I18n.T("tryAgain"),
                            variant: "neutral",
                            disabled: current.busy,
                            onPress: () => {
                                toggle(true);
                            },
                        }),
                    ]),
                ]
            ),
        ]),
    ]);
};

module.exports = mcp;
