// Desktop's built-in Pairing plugin (`packages/gui-plugins/src/pairing`), the window half
// (`renderer.tsx`, `page.tsx`): Settings > Pairing (Pair a device, Remote access, Keep screen
// active) and the Pair device command. Pair a device turns remote access on, waits for this
// machine's server to advertise its tunnel, then shows a code from it (`POST /api/pair`) as a QR
// code and a link, replaced as it expires. Remote access and the display setting go through the
// app half (`app.js`) and its `pairing` contract; codes come from the local server itself.

const plugin = require("@opencode/plugin");
const ui = require("@opencode/ui");
const machine = require("@self/machine");
const copy = require("@self/copy");

// `text-13-regular` as the page's alerts draw it.
const ALERT = {
    size: 13,
    weight: "regular",
    lineHeight: 20,
    color: "status-danger",
    role: "alert",
    wrap: true,
};
const ALERT_CENTER = {
    size: 13,
    weight: "regular",
    lineHeight: 20,
    color: "status-danger",
    role: "alert",
    wrap: true,
    textAlign: "center",
};

// The origin of the HTTPS address among the server's URLs: it listens over plain HTTP, so that
// one is its remote access tunnel.
function remoteAddress(urls) {
    if (!Array.isArray(urls)) {
        return null;
    }
    for (const url of urls) {
        if (typeof url === "string") {
            const m = url.match(/^https:\/\/([^/?#]+)/);
            if (m) {
                return `https://${m[1]}`;
            }
        }
    }
    return null;
}

// Validates a user-typed pairing address (`packages/gui-plugins/src/pairing/remote.ts::parseAddress`,
// `opencode#67733`): HTTPS only, no username/password/query/fragment, trailing slashes stripped.
// Empty string returns `{ address: null }` (return to remote access); invalid returns `null`.
function parseAddress(value) {
    const trimmed = typeof value === "string" ? value.trim() : "";
    if (trimmed === "") {
        return { address: null };
    }
    if (/[\s?#]/.test(trimmed)) {
        return null;
    }
    const m = trimmed.match(/^https:\/\/([^/]+)(\/.*)?$/i);
    if (!m) {
        return null;
    }
    const authority = m[1];
    const path = m[2] || "";
    if (!authority || authority.includes("@")) {
        return null;
    }
    let host = "";
    let port = "";
    if (authority.startsWith("[")) {
        const end = authority.indexOf("]");
        if (end <= 1) {
            return null;
        }
        host = authority.slice(0, end + 1).toLowerCase();
        const rest = authority.slice(end + 1);
        if (rest !== "") {
            if (!/^:\d+$/.test(rest)) {
                return null;
            }
            const num = Number(rest.slice(1));
            if (num < 1 || num > 65535) {
                return null;
            }
            port = num === 443 ? "" : `:${num}`;
        }
    } else {
        const idx = authority.lastIndexOf(":");
        let rawHost = authority;
        if (idx !== -1) {
            const rawPort = authority.slice(idx + 1);
            if (!/^\d+$/.test(rawPort)) {
                return null;
            }
            const num = Number(rawPort);
            if (num < 1 || num > 65535) {
                return null;
            }
            rawHost = authority.slice(0, idx);
            port = num === 443 ? "" : `:${num}`;
        }
        if (!rawHost || /[^a-zA-Z0-9.-]/.test(rawHost) || rawHost.startsWith(".") || rawHost.endsWith(".") || rawHost.includes("..")) {
            return null;
        }
        host = rawHost.toLowerCase();
    }
    const cleanPath = path.replace(/\/+$/, "");
    return { address: `https://${host}${port}${cleanPath}` };
}

function countdown(seconds) {
    return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;
}

module.exports = plugin.defineWindow((ctx) => {
    const I18n = ctx.GetService("I18n");
    const Dialog = ctx.GetService("Dialog");
    const Layout = ctx.GetService("Layout");
    const Server = ctx.GetService("Server");
    const System = ctx.GetService("System");
    const Store = ctx.GetService("Store");
    const Qr = ctx.GetService("Qr");
    const Contracts = ctx.GetService("Contracts");
    const live = Contracts.Use("pairing");
    const rev = ctx.CreateSignal();
    // Persists the custom HTTPS pairing address across sessions (`index.ts:8-9`, `opencode#67733`).
    const addressStore = Store.Value("address", { url: null });
    const addressEditor = ctx.CreateEditor("");
    let editing = false;
    let invalid = false;
    let lastKind = "";

    function savedAddress() {
        const v = addressStore.Get();
        return v && typeof v.url === "string" && v.url.length > 0 ? v.url : null;
    }

    addressEditor.Changed.Connect(() => {
        if (invalid) {
            invalid = false;
        }
        rev.Fire();
    });

    function api() {
        if (live.State() !== "active") {
            return null;
        }
        return live.Get();
    }

    // The page's state, made when the page first draws, as Desktop's page mounts.
    let state = null;
    let copyState = copy.create();
    // Each attempt's timer, and the app half call it waits on with the event its answer makes.
    const timers = {};
    const calls = {};
    let copyTimer = null;
    let ticker = null;
    let tickerGen = 0;
    let main = "";

    function cancel(handle) {
        if (handle != null) {
            try {
                task.cancel(handle);
            } catch {
                // Already finished or currently running.
            }
        }
    }

    function collect() {
        const a = api();
        if (!a) {
            return;
        }
        for (const attempt of Object.keys(calls)) {
            const c = calls[attempt];
            if (!c) continue;
            const result = a.results[String(c.call)];
            if (result) {
                delete calls[attempt];
                dispatch(c.answer(result));
            }
        }
    }

    // Asks the app half; `answer` turns its result into the machine's event. A missing app half
    // answers as a failure at once.
    function ask(attempt, kind, payload, answer) {
        const a = api();
        if (!a) {
            dispatch(answer({ error: I18n.T("common.requestFailed") }));
            return;
        }
        calls[attempt] = { call: a.request(kind, payload), answer };
        collect();
    }

    function timer(attempt, seconds, event) {
        timers[attempt] = task.delay(seconds, () => {
            delete timers[attempt];
            delete calls[attempt];
            dispatch(event);
        });
    }

    // The host's answer when the app has no server of its own: pairing can't work at all, so the
    // dialog says so instead of polling for a tunnel.
    const NO_LOCAL_SERVER = "This app has no local server";

    async function serverRequest(method, path) {
        const answer = await Server.RequestAsync(method, path);
        if (answer && !answer.ok && answer.error === NO_LOCAL_SERVER) {
            return [null, true];
        }
        if (!answer || !answer.ok || !answer.json || typeof answer.json !== "object") {
            return [null, false];
        }
        const json = answer.json;
        return [json.data && typeof json.data === "object" ? json.data : json, false];
    }

    function run(effect) {
        const t = effect.type;
        const attempt = effect.attempt;
        if (t === "abort") {
            cancel(timers[attempt]);
            delete timers[attempt];
            delete calls[attempt];
        } else if (t === "open-dialog") {
            Dialog.Open("pair");
        } else if (t === "store-address") {
            addressStore.Set({ url: effect.address ?? null });
        } else if (t === "wait") {
            timer(attempt, effect.delay, { type: "wait.ended", kind: effect.kind, attempt });
        } else if (t === "read-remote") {
            timer(attempt, effect.timeout, { type: "read.done", attempt });
            ask(attempt, "remote", null, (r) => ({
                type: "read.done",
                attempt,
                enabled: r.error ? null : r.value === true,
            }));
        } else if (t === "set-remote") {
            timer(attempt, effect.timeout, { type: "change.done", attempt, ok: false });
            ask(
                attempt,
                "setRemote",
                { enabled: effect.enabled, restart: effect.restart },
                (r) => ({
                    type: "change.done",
                    attempt,
                    ok: r.error == null,
                })
            );
        } else if (t === "read-screen") {
            const a = api();
            dispatch({
                type: "screen.read.done",
                attempt,
                enabled: a ? a.screenActive === true : null,
            });
        } else if (t === "set-screen") {
            timer(attempt, effect.timeout, { type: "screen.change.done", attempt, ok: false });
            ask(attempt, "setScreen", { enabled: effect.enabled }, (r) => ({
                type: "screen.change.done",
                attempt,
                ok: r.error == null,
            }));
        } else if (t === "poll-tunnel") {
            timer(attempt, effect.timeout, { type: "tunnel.missing", attempt });
            task.spawn(async () => {
                const [info, noServer] = await serverRequest("GET", "local:/api/info");
                const tunnel = info ? remoteAddress(info.urls) : null;
                if (timers[attempt] && noServer) {
                    dispatch({ type: "server.changed", available: false });
                } else if (timers[attempt]) {
                    dispatch(
                        tunnel
                            ? { type: "tunnel.found", attempt, tunnel }
                            : { type: "tunnel.missing", attempt }
                    );
                }
            });
        } else if (t === "fetch-code") {
            timer(attempt, effect.timeout, { type: "code.failed", attempt });
            task.spawn(async () => {
                const [pairing, noServer] = await serverRequest("POST", "local:/api/pair");
                if (!timers[attempt]) {
                    return;
                }
                if (noServer) {
                    dispatch({ type: "server.changed", available: false });
                    return;
                }
                if (pairing && typeof pairing.code === "string") {
                    dispatch({
                        type: "code.loaded",
                        attempt,
                        code: pairing.code,
                        expiresIn: typeof pairing.expires_in === "number" ? pairing.expires_in : 300,
                        now: System.Now(),
                    });
                } else {
                    dispatch({ type: "code.failed", attempt });
                }
            });
        }
    }

    // The countdown is the dialog's only clock: it ticks while a code shows.
    function clock() {
        const ready = state != null && state.dialog.status === "ready";
        if (ready && ticker == null) {
            tickerGen += 1;
            const gen = tickerGen;
            ticker = task.spawn(async () => {
                while (true) {
                    await task.wait(1);
                    if (gen !== tickerGen) {
                        return;
                    }
                    dispatch({ type: "tick", now: System.Now() });
                }
            });
        } else if (!ready && ticker != null) {
            tickerGen += 1;
            const h = ticker;
            ticker = null;
            cancel(h);
        }
    }

    const queue = [];
    let draining = false;
    function dispatch(event) {
        // A press can land before the deferred first draw made the state.
        if (!state) {
            ensure();
        }
        queue.push(event);
        if (draining) {
            return;
        }
        draining = true;
        while (queue.length > 0) {
            for (const effect of machine.step(state, queue.shift())) {
                run(effect);
            }
        }
        draining = false;
        clock();
        rev.Fire();
    }

    function dispatchCopy(event) {
        const [nextState, effects] = copy.transition(copyState, event);
        copyState = nextState;
        for (const effect of effects) {
            if (effect.type === "cancel-timer") {
                cancel(copyTimer);
                copyTimer = null;
            } else if (effect.type === "schedule-feedback") {
                const attempt = effect.attempt;
                copyTimer = task.delay(effect.delay, () => {
                    copyTimer = null;
                    dispatchCopy({ type: "feedback.ended", attempt });
                });
            } else if (effect.type === "write") {
                const attempt = effect.attempt;
                const url = effect.url;
                task.spawn(() => {
                    let ok = false;
                    try {
                        System.CopyText(url);
                        ok = true;
                    } catch {
                        ok = false;
                    }
                    dispatchCopy({ type: ok ? "copy.succeeded" : "copy.failed", attempt });
                });
            }
        }
        rev.Fire();
    }

    // Follows the app half through its generations, and its pending and inactive states.
    function follow() {
        const status = live.State();
        const key = status === "active" ? `active:${live.Generation()}` : status;
        if (key === main || !state) {
            return;
        }
        // A new value from the same app half (an answer landing) is no new generation.
        if (status === "active" && main.startsWith("active:")) {
            return;
        }
        main = key;
        dispatch({ type: "main.changed", active: status === "active", pending: status === "pending" });
    }

    function ensure() {
        if (state) {
            return;
        }
        state = machine.create(true, savedAddress());
        follow();
        rev.Fire();
    }

    live.Changed.Connect(() => {
        follow();
        collect();
        rev.Fire();
    });

    function version() {
        return `${live.Generation()}|${rev.Version()}|${addressEditor.Version()}`;
    }

    function pairRow(v, disabled) {
        return ui.settingsRow(
            { id: "pairing", title: I18n.T("pair.title"), description: I18n.T("pair.description") },
            ui.button({
                key: "settings-pair-device",
                text: I18n.T("pair.open"),
                variant: "neutral",
                disabled,
                onPress: v.Handler(() => {
                    dispatch({ type: "dialog.opened" });
                }),
            })
        );
    }

    function page(v) {
        // The page's state starts on its first draw, which already shows it as the app half's
        // first answers leave it: remote access reading, the display setting known.
        let s = state;
        if (!s) {
            task.delay(0, ensure);
            const starting = machine.create(true);
            if (live.State() === "active") {
                starting.remote = { status: "loading", attempt: 0, waiting: false, failures: 0 };
                // The app half answers the display setting at once.
                starting.screen = { status: "ready", enabled: api().screenActive === true };
            }
            s = starting;
        }
        const view = machine.page(s);
        const rows = [pairRow(v, view.pairDisabled)];
        if (view.mainActive) {
            rows.push(
                ui.settingsRow(
                    {
                        id: "settings-remote-access",
                        title: I18n.T("remote.title"),
                        description: I18n.T("remote.description"),
                    },
                    ui.switch({
                        key: "remote-access-switch",
                        label: I18n.T("remote.title"),
                        checked: view.remoteChecked,
                        disabled: view.remoteDisabled,
                        onChange: v.Handler((event) => {
                            dispatch({ type: "toggled", enabled: event.checked === true });
                        }),
                    })
                )
            );
            rows.push(
                ui.settingsRow(
                    {
                        id: "settings-keep-screen-active",
                        title: I18n.T("screenActive.title"),
                        description: I18n.T("screenActive.description"),
                    },
                    ui.switch({
                        key: "keep-screen-active-switch",
                        label: I18n.T("screenActive.title"),
                        checked: view.screenChecked,
                        disabled: view.screenDisabled,
                        onChange: v.Handler((event) => {
                            dispatch({ type: "screen.toggled", enabled: event.checked === true });
                        }),
                    })
                )
            );
        }
        const section = [ui.settingsList({ key: "pairing-list" }, rows)];
        if (view.remoteError) {
            section.push(ui.text(I18n.T("remote.error"), ALERT));
        }
        if (view.screenError) {
            section.push(
                ui.row({ gap: 8, align: "center", wrap: true }, [
                    ui.text(I18n.T("screenActive.error"), ALERT),
                    ui.button({
                        key: "pairing-screen-retry",
                        text: I18n.T("retry"),
                        variant: "ghost",
                        size: "small",
                        onPress: v.Handler(() => {
                            dispatch({ type: "screen.retry" });
                        }),
                    }),
                ])
            );
        }
        if (view.unavailable) {
            section.push(ui.text(I18n.T("pair.unavailable"), ALERT));
        }
        return ui.col({ key: "pairing-section", w: "full", gap: 16 }, section);
    }

    // The code's frame, which also holds the setup's progress and its failure, so the dialog keeps
    // its size: the content width, square.
    function frame(props, children) {
        const p = {
            key: "pairing-qr-frame",
            w: "full",
            h: 368,
            radius: 6,
            fill: "surface-1",
            pad: 24,
            gap: 8,
            center: true,
            ...props,
        };
        return ui.col(p, children);
    }

    function close() {
        editing = false;
        invalid = false;
        Dialog.Close();
        dispatch({ type: "dialog.closed" });
        dispatchCopy({ type: "reset" });
    }

    function openEditor() {
        addressEditor.SetText((state && state.address) || "");
        invalid = false;
        editing = true;
        addressEditor.Focus();
        rev.Fire();
    }

    function saveAddress() {
        const parsed = parseAddress(addressEditor.Text());
        if (!parsed) {
            invalid = true;
            rev.Fire();
            return;
        }
        editing = false;
        invalid = false;
        dispatchCopy({ type: "reset" });
        dispatch({ type: "address.saved", address: parsed.address });
    }

    function dialogBody(v) {
        const s = state;
        if (!s) {
            return null;
        }
        const d = s.dialog;
        const kind =
            d.status === "code" || d.status === "turning-on" || d.status === "tunnel"
                ? d.status === "code"
                    ? "loading"
                    : "setup"
                : d.status;
        // Another phase of the dialog, such as Try again setting up remote access, leaves the editor.
        if (kind !== lastKind) {
            lastKind = kind;
            editing = false;
            invalid = false;
        }
        function refreshBtn(disabled) {
            return ui.button({
                key: "pairing-refresh",
                text: I18n.T("refresh"),
                variant: "ghost",
                disabled,
                onPress: v.Handler(() => {
                    dispatchCopy({ type: "reset" });
                    dispatch({ type: "code.refresh" });
                }),
            });
        }
        function addressEditorView() {
            const items = [
                ui.field({
                    key: "pairing-address-input",
                    editor: addressEditor,
                    w: "full",
                    dir: "ltr",
                    size: "large",
                    label: I18n.T("address.label"),
                    placeholder: I18n.T("address.placeholder"),
                    invalid,
                    onSubmit: v.Handler(saveAddress),
                }),
            ];
            if (invalid) {
                items.push(
                    ui.text(I18n.T("address.invalid"), {
                        key: "pairing-address-error",
                        size: 12,
                        weight: "regular",
                        lineHeight: 16,
                        color: "status-danger",
                        role: "alert",
                        wrap: true,
                    })
                );
            }
            items.push(
                ui.row({ w: "full", gap: 8, align: "center" }, [
                    ui.spacer(),
                    ui.button({
                        key: "pairing-address-cancel",
                        text: I18n.T("common.cancel"),
                        variant: "ghost",
                        onPress: v.Handler(() => {
                            editing = false;
                            invalid = false;
                            rev.Fire();
                        }),
                    }),
                    ui.button({
                        key: "pairing-address-save",
                        text: I18n.T("address.save"),
                        variant: "neutral",
                        onPress: v.Handler(saveAddress),
                    }),
                ])
            );
            return ui.col({ key: "pairing-address-editor", w: "full", gap: 8 }, items);
        }
        const body = [];
        const url = d.status === "ready" ? d.url : null;
        const copyView = copy.view(copyState, url);
        if (d.status === "ready") {
            // The QR code carries the pairing address as `opencode pair --remote` / `--url` prints it,
            // {"code","urls"} JSON, which the app's scanner reads. Scanners expect dark modules on
            // a light quiet zone, so the code keeps black on white in every theme (`page.tsx`).
            const qr = Qr.Encode(JSON.stringify({ code: d.code, urls: [d.address] }));
            body.push(
                frame({ fill: "bg-base", role: "img", label: I18n.T("qr") }, [
                    ui.box({ w: 320, h: 320, fill: ui.hex("#ffffff") }, [
                        ui.icon(qr.icon, { size: 320, color: ui.hex("#000000") }),
                    ]),
                ])
            );
            if (editing) {
                body.push(addressEditorView());
            } else {
                body.push(
                    ui.row({ w: "full", gap: 8, align: "center", wrap: true }, [
                        // Desktop marks this countdown role="timer" (page.tsx), but Rune's bridge rejects that
                        // role until https://github.com/anomalyco/rune/pull/1089 is in the pin, and the dialog stopped
                        // drawing as a code arrived. Plain text until then: read, never announced as it ticks.
                        ui.text(I18n.T("expires", { time: countdown(machine.remaining(s, System.Now())) }), {
                            size: 12,
                            weight: "regular",
                            lineHeight: 16,
                            tabular: true,
                            color: "text-muted",
                        }),
                        ui.spacer(),
                        ui.row({ gap: 8, align: "center" }, [
                            ui.button({
                                key: "pairing-edit-address",
                                text: I18n.T("edit"),
                                variant: "ghost",
                                onPress: v.Handler(openEditor),
                            }),
                            refreshBtn(d.refreshing != null),
                            ui.button({
                                key: "pairing-copy-link",
                                text: I18n.T(copyView.label),
                                icon: copyView.icon,
                                variant: "neutral",
                                disabled: copyView.disabled,
                                onPress: v.Handler(() => {
                                    dispatchCopy({ type: "copy.requested", url: d.url });
                                }),
                            }),
                        ]),
                    ])
                );
            }
        } else if (d.status === "code" || d.status === "turning-on" || d.status === "tunnel") {
            const inner = [ui.loader({ size: 20 })];
            if (d.status !== "code") {
                inner.push(
                    ui.text(I18n.T("setup.title"), {
                        size: 13,
                        weight: "medium",
                        lineHeight: 16,
                        color: "text-chrome",
                        textAlign: "center",
                        wrap: true,
                    })
                );
                inner.push(
                    ui.text(I18n.T("setup.description"), {
                        size: 12,
                        weight: "regular",
                        lineHeight: 16,
                        color: "text-muted",
                        textAlign: "center",
                        wrap: true,
                    })
                );
            }
            body.push(frame({ role: "status" }, inner));
        } else if (d.status === "failed") {
            body.push(
                frame({ gap: 12 }, [
                    ui.text(I18n.T("setup.error"), ALERT_CENTER),
                    // Remote access failed, so an address that already reaches this computer is the other way to pair.
                    ui.row({ gap: 8, align: "center", wrap: true }, [
                        ui.button({
                            key: "pairing-use-address",
                            text: I18n.T("address.use"),
                            variant: "ghost",
                            disabled: editing,
                            onPress: v.Handler(openEditor),
                        }),
                        ui.button({
                            key: "pairing-retry",
                            text: I18n.T("retry"),
                            variant: "neutral",
                            onPress: v.Handler(() => {
                                dispatch({ type: "retry" });
                            }),
                        }),
                    ]),
                ])
            );
            if (editing) {
                body.push(addressEditorView());
            }
        } else if (d.status === "code-error") {
            // A failed code fetch hides the link, so the way to try again stays next to the error.
            body.push(
                ui.col({ w: "full", gap: 4, align: "center" }, [
                    ui.text(I18n.T("error"), ALERT_CENTER),
                    refreshBtn(false),
                ])
            );
        } else {
            body.push(frame({ gap: 12 }, [ui.text(I18n.T("pair.unavailable"), ALERT_CENTER)]));
        }
        if (copyView.error) {
            body.push(ui.text(I18n.T("copy.error"), ALERT));
        }
        return ui.col({ key: "pairing-dialog", w: "full" }, [
            ui.row({ key: "pairing-dialog-header", w: "full", pad: 16 }, [
                ui.col({ grow: 1, shrink: true, minW: 0, gap: 4 }, [
                    ui.text(I18n.T("pair.title"), {
                        size: 15,
                        weight: "medium",
                        lineHeight: 20,
                        tracking: -0.13,
                        color: "text-chrome",
                    }),
                    ui.text(I18n.T("dialog.description"), {
                        size: 13,
                        weight: "regular",
                        lineHeight: 20,
                        tracking: -0.04,
                        color: "text-muted",
                        wrap: true,
                    }),
                ]),
                ui.box(
                    {
                        key: "pairing-dialog-close",
                        role: "button",
                        label: I18n.T("common.close"),
                        w: 20,
                        h: 20,
                        mt: -2,
                        mr: -2,
                        radius: 4,
                        center: true,
                        hover: "surface-hover",
                        onPress: v.Handler(close),
                    },
                    [ui.icon("dialog-close", { size: 16, color: "icon-weak" })]
                ),
            ]),
            ui.col({ key: "pairing-dialog-body", w: "full", gap: 16, px: 16, pb: 16 }, body),
        ]);
    }

    ctx.AddSettingsPage({
        id: "pairing",
        icon: "pair",
        title: I18n.T("title"),
        description: I18n.T("description"),
        entries: [
            { id: "pairing", title: I18n.T("title"), keywords: "pair device qr phone remote" },
            {
                id: "settings-remote-access",
                title: I18n.T("remote.title"),
                description: I18n.T("remote.description"),
                keywords: "internet tunnel opentunnel",
            },
            {
                id: "settings-keep-screen-active",
                title: I18n.T("screenActive.title"),
                description: I18n.T("screenActive.description"),
                keywords: "display sleep awake local",
            },
        ],
        render: (v) => v.Memo("page", version(), () => page(v)),
    });

    ctx.AddDialog({
        id: "pair",
        title: I18n.T("pair.title"),
        size: "normal",
        render: (v) => v.Memo("dialog", version(), () => dialogBody(v)),
        onDismiss: () => {
            editing = false;
            invalid = false;
            dispatch({ type: "dialog.closed" });
            dispatchCopy({ type: "reset" });
        },
    });

    ctx.AddCommand({
        id: "open",
        title: I18n.T("command.title"),
        group: I18n.T("command.category.server"),
        run: () => {
            Layout.OpenSettings("pairing");
        },
    });
});
