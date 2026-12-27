// Desktop's built-in SSH plugin (`packages/gui-plugins/src/ssh`), the window half
// (`renderer.tsx`, `state.ts`): each host's row in Settings › Servers, Add SSH server
// (`server.add` and the palette), Connect and Authenticate (`server.row`), and the dialog its
// prompts show in. The app half (`app.js`) runs the connections and answers through the `ssh`
// contract.

const plugin = require("@opencode/plugin");
let _dialog = null;
function getDialog() {
    return _dialog || (_dialog = require("./dialog.js"));
}
let _row = null;
function getRow() {
    return _row || (_row = require("./row.js"));
}
let _cover = null;
function getCover() {
    return _cover || (_cover = require("./cover.js"));
}
let _command = null;
function getCommand() {
    return _command || (_command = require("./command.js"));
}

function sshId(key) {
    if (typeof key !== "string") {
        return null;
    }
    const m = key.match(/^ssh:(.+)$/);
    return m ? m[1] : null;
}

module.exports = plugin.defineWindow((ctx) => {
    const I18n = ctx.GetService("I18n");
    const Toast = ctx.GetService("Toast");
    const Dialog = ctx.GetService("Dialog");
    const Menu = ctx.GetService("Menu");
    const System = ctx.GetService("System");
    const App = ctx.GetService("App");
    const Contracts = ctx.GetService("Contracts");
    const Layout = ctx.GetService("Layout");
    const live = Contracts.Use("ssh");
    const target = ctx.CreateEditor("");
    const name = ctx.CreateEditor("");
    const response = ctx.CreateEditor("");
    const rev = ctx.CreateSignal();

    function api() {
        if (live.State() !== "active") {
            return null;
        }
        return live.Get();
    }

    function item(id) {
        const a = api();
        if (!a) {
            return null;
        }
        for (const s of a.servers) {
            if (s.config.id === id) {
                return s;
            }
        }
        return null;
    }

    // This window's own attempts (Desktop's `window-machine.ts`): which servers it started, the
    // prompt it answered last, and an attempt whose prompts should open the dialog.
    const started = {};
    const answered = {};
    let prompting = null;

    function request(kind, payload) {
        const a = api();
        if (!a) {
            Toast.Error(I18n.T("common.requestFailed"), I18n.T("error.unavailable"));
            return false;
        }
        a.request(kind, payload);
        return true;
    }

    const env = {
        I18n,
        Menu,
        menuTrigger: true,
        target,
        name,
        response,
        item,
        version: () => `${live.Generation()}|${rev.Version()}`,
    };

    // An attempt this window started connects: its row's button spins.
    env.pending = (id) => {
        const it = item(id);
        return started[id] != null && it !== null && it.stage === "connecting" && it.attempt === started[id];
    };

    function start(config) {
        if (request("start", { id: config.id, target: config.target, name: config.name })) {
            const it = item(config.id);
            if (it && it.attempt != null) {
                started[config.id] = it.attempt;
            } else {
                delete started[config.id];
            }
            delete answered[config.id];
        }
        rev.Fire();
    }

    // The dialog's controller: one dialog at a time.
    const controller = { state: null, openProject: false };
    env.dialog = controller;

    controller.snapshot = () => {
        const s = controller.state;
        const id = s ? s.id : "";
        const it = item(id);
        const mine = started[id] != null && it !== null && it.attempt === started[id];
        return {
            item: it,
            submitting: false,
            error: mine && it.stage === "failed",
            answeredPrompt: answered[id] ?? null,
            activeAttempt: mine && (it.stage === "connecting" || it.stage === "authentication"),
        };
    };

    function dispatch(event) {
        if (!controller.state) {
            return;
        }
        const before = controller.state;
        const [nextState, effects] = getDialog().transition(before, event);
        controller.state = nextState;
        if (
            (before.challenge && nextState.challenge && before.challenge.prompt.id !== nextState.challenge.prompt.id) ||
            (!before.challenge && nextState.challenge)
        ) {
            response.SetText("");
        }
        for (const effect of effects) {
            if (effect.type === "connect") {
                start(effect.config);
            } else if (effect.type === "respond") {
                answered[nextState.id] = effect.prompt;
                request("respond", { id: nextState.id, prompt: effect.prompt, value: effect.value });
            } else if (effect.type === "cancel") {
                const id = effect.id || nextState.id;
                delete started[id];
                delete answered[id];
                request("cancel", { id });
            } else if (effect.type === "complete") {
                // A ready server joins the app's registry of servers; no window switches to it.
                // Opened from the palette, the dialog then asks for a folder on it (`onOpenProject`).
                const it = item(nextState.id);
                const open = controller.openProject;
                Dialog.Close();
                controller.state = null;
                controller.openProject = false;
                if (open && it) {
                    Layout.OpenProject(`ssh:${nextState.id}`, I18n.T("project", { host: getCommand().name(it.config) }));
                }
            }
        }
        rev.Fire();
    }

    controller.submit = () => {
        const rawTarget = target.Text();
        dispatch({ type: "target.changed", value: rawTarget });
        dispatch({ type: "name.changed", value: name.Text() });
        let resolvedId = null;
        const s = controller.state;
        if (s && s.mode === "add") {
            const a = api();
            const list = a && Array.isArray(a.forgotten) ? a.forgotten : [];
            const key = getCommand().targetKey(rawTarget);
            if (key.length > 0) {
                for (let i = list.length - 1; i >= 0; i -= 1) {
                    const f = list[i];
                    const fKey =
                        f && (f.targetKey || (typeof f.target === "string" ? getCommand().targetKey(f.target) : ""));
                    if (fKey === key) {
                        const it = item(f.id);
                        if (it === null || (!it.saved && f.id === s.id)) {
                            resolvedId = f.id;
                            break;
                        }
                    }
                }
            }
        }
        dispatch({ type: "submitted", snapshot: controller.snapshot(), resolvedId });
    };

    controller.respond = () => {
        if (controller.state && controller.state.challenge) {
            dispatch({
                type: "response.changed",
                prompt: controller.state.challenge.prompt.id,
                value: response.Text(),
            });
        }
        dispatch({ type: "responded", snapshot: controller.snapshot() });
    };

    function openDialog(config, promptOnly, openProject) {
        const id = config ? config.id : System.RandomId();
        controller.openProject = openProject === true;
        target.SetText(config ? config.target : "");
        name.SetText(config ? config.name : "");
        response.SetText("");
        controller.state = getDialog().create(id, config, promptOnly);
        Dialog.Open("connect");
        dispatch({ type: "synced", snapshot: controller.snapshot() });
    }

    env.close = () => {
        dispatch({ type: "disposed" });
        controller.state = null;
        Dialog.Close();
    };

    // Connect or Authenticate: a new attempt this window answers; its prompts open the dialog.
    env.connect = (id) => {
        const it = item(id);
        if (!it) {
            return;
        }
        prompting = id;
        start(it.config);
    };

    // The cover's sign-in offer (`selectSshCanOffer`, `cover.offered` in `window-machine.ts`):
    // the server waits for a sign-in nobody answers (no prompt of an attempt in any window), no
    // dialog shows, the app half answers, and its cover hasn't offered it on this visit.
    const offered = {};

    env.canOffer = (id, visit, dialogShows) => {
        const it = item(id);
        return (
            api() !== null &&
            !dialogShows &&
            it !== null &&
            it.stage === "authentication" &&
            it.prompt == null &&
            offered[id] !== visit
        );
    };

    // Spends the offer for this visit and starts the attempt the Authenticate button would,
    // after the render that asked.
    env.offer = (id, visit) => {
        offered[id] = visit;
        task.delay(0, () => {
            if (!Dialog.IsOpen("connect")) {
                env.connect(id);
            }
        });
    };

    env.forget = (id) => {
        request("forget", { id });
    };

    // The app half's state moved: the dialog follows its server, and a row's attempt that asks
    // something opens one of its own (`dialog.next`).
    live.Changed.Connect(() => {
        if (controller.state && Dialog.IsOpen("connect")) {
            dispatch({ type: "synced", snapshot: controller.snapshot() });
        } else if (prompting !== null) {
            const it = item(prompting);
            if (it && it.prompt) {
                const config = it.config;
                prompting = null;
                openDialog(config, true);
            } else if (!(it && it.stage === "connecting")) {
                prompting = null;
            }
        }
        rev.Fire();
    });
    target.Changed.Connect((text) => {
        dispatch({ type: "target.changed", value: text });
    });
    name.Changed.Connect((text) => {
        dispatch({ type: "name.changed", value: text });
    });
    response.Changed.Connect((text) => {
        const s = controller.state;
        if (s && s.challenge) {
            dispatch({ type: "response.changed", prompt: s.challenge.prompt.id, value: text });
        }
    });
    target.Submitted.Connect(() => {
        controller.submit();
    });
    name.Submitted.Connect(() => {
        controller.submit();
    });
    response.Submitted.Connect(() => {
        controller.respond();
    });

    // `entry.connect` (Home's Authenticate, a signed-out tab's Sign in): a new attempt this
    // window answers, done once the host is ready, or failed.
    async function connectAndWait(id) {
        env.connect(id);
        const deadline = System.Now() + 120000;
        while (System.Now() < deadline) {
            const it = item(id);
            if (!it || it.stage === "failed") {
                return false;
            }
            if (it.stage === "ready") {
                return true;
            }
            await task.wait(0.25);
        }
        return false;
    }

    const Servers = ctx.GetService("Servers");
    const updates = new Set();
    function remote(key) {
        if (App.Channel !== "local" && App.Channel !== "dev") return null;
        if (!/^https?:\/\//.test(key) && sshId(key) === null) return null;
        return Servers.List().find((s) => s.key === key && !s.isLocal && s.state === "ready");
    }
    env.canUpdate = (key) => !!remote(key) && !updates.has(key);
    env.update = (key) => {
        const server = remote(key);
        if (!server || updates.has(key)) return;
        updates.add(key);
        task.spawn(async () => {
            try {
                await require("./update")(ctx, server);
            } finally {
                updates.delete(key);
            }
        });
    };

    ctx.AddMenuItem({
        menu: "server.row",
        id: "update",
        title: I18n.T("menu.update"),
        when: (key) => !!remote(key),
        enabled: (key) => !updates.has(key),
        run: env.update,
    });

    ctx.AddServerSource({
        id: "ssh",
        title: I18n.T("label"),
        order: 2,
        row: (v, props) => getRow().render(env, v, props),
        cover: (v, props) => getCover().render(env, v, props),
        connect: connectAndWait,
        reconnect: (id) => {
            const a = api();
            if (a) {
                a.request("resolve", { id });
            }
        },
        remove: (id) => {
            env.forget(id);
        },
    });

    ctx.AddMenuItem({
        menu: "server.add",
        id: "add",
        title: I18n.T("add"),
        order: 1,
        run: () => {
            openDialog(null, false);
        },
    });

    ctx.AddCommand({
        id: "add",
        title: I18n.T("add"),
        group: I18n.T("command.category.server"),
        keywords: "server ssh remote host",
        run: () => {
            openDialog(null, false, true);
        },
    });

    ctx.AddMenuItem({
        menu: "server.row",
        id: "connect",
        title: I18n.T("connect"),
        order: 1,
        when: (key) => {
            const id = sshId(key);
            const it = id !== null ? item(id) : null;
            return it !== null && it.stage !== "ready" && it.stage !== "authentication";
        },
        enabled: (key) => {
            const id = sshId(key);
            return !env.pending(id !== null ? id : "");
        },
        run: (key) => {
            const id = sshId(key);
            if (id !== null) {
                env.connect(id);
            }
        },
    });

    ctx.AddMenuItem({
        menu: "server.row",
        id: "authenticate",
        title: I18n.T("authenticate"),
        order: 1,
        when: (key) => {
            const id = sshId(key);
            const it = id !== null ? item(id) : null;
            return it !== null && it.stage === "authentication";
        },
        enabled: (key) => {
            const id = sshId(key);
            return !env.pending(id !== null ? id : "");
        },
        run: (key) => {
            const id = sshId(key);
            if (id !== null) {
                env.connect(id);
            }
        },
    });

    ctx.AddDialog({
        id: "connect",
        title: I18n.T("add"),
        render: (v) =>
            v.Memo("dialog", `${env.version()}|${target.Version()}|${name.Version()}|${response.Version()}`, () =>
                getDialog().render(env, v)
            ),
        onDismiss: () => {
            dispatch({ type: "disposed" });
            controller.state = null;
        },
    });
});
