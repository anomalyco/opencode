// Add SSH server and Connect to <host> (Desktop's `dialog.tsx`, `dialog-machine.ts`): the target
// and an optional name, then each sign-in prompt the connect raises (a password, a key's
// passphrase, a host's fingerprint to trust), until the server is up. The dialog follows the app
// half's state for its server; closing it while its attempt runs cancels it.

const ui = require("@opencode/ui");
const command = require("./command");

const dialog = {};

// `idle` shows the form; `active` follows the attempt the dialog started (or, in prompt mode,
// the one it opened for), `prompted` once it showed a prompt; `completed` closes it on a ready
// server; `closed` is a dialog that went away.
dialog.create = function create(id, config, promptOnly) {
    const target = config ? config.target : "";
    const name = config ? config.name : "";
    if (promptOnly) {
        return { status: "active", id, freshId: id, mode: "prompt", target, name, prompted: true, challenge: null };
    }
    return {
        status: "idle",
        id,
        freshId: id,
        mode: config ? "connect" : "add",
        target,
        name,
        prompted: false,
        challenge: null,
    };
};

function stageOf(snapshot) {
    return snapshot.item ? snapshot.item.stage : null;
}

function diagnosticDetail(raw) {
    if (typeof raw !== "string") {
        return null;
    }
    const text = raw
        .replace(/OPENCODE_SSH_REGISTRATION_BEGIN[\s\S]*?OPENCODE_SSH_REGISTRATION_END/g, "")
        .replace(/OPENCODE_SSH_REGISTRATION_BEGIN[\s\S]*$/, "")
        .replace(/\r\n?/g, "\n")
        .trim();
    if (text.length === 0 || /^\{"exitCode":(?:-?\d+|null)\}$/.test(text)) {
        return null;
    }
    return text;
}

// A call is in flight, or the dialog's own attempt connects.
function isBusy(s, snapshot) {
    return (
        snapshot.submitting ||
        (s.status === "active" &&
            snapshot.activeAttempt &&
            !snapshot.error &&
            (stageOf(snapshot) || "connecting") === "connecting")
    );
}

function isWaiting(s, snapshot) {
    return (
        isBusy(s, snapshot) ||
        (s.status === "active" &&
            s.challenge !== null &&
            s.challenge !== undefined &&
            !snapshot.error &&
            snapshot.answeredPrompt === s.challenge.prompt.id)
    );
}

function patch(s, changes) {
    return { ...s, ...changes };
}

// One step (`transitionSshDialog`). Effects: `connect`, `respond`, `cancel`, `complete`.
dialog.transition = function transition(s, e) {
    if (s.status === "completed" || s.status === "closed") {
        return [s, []];
    }
    if (e.type === "disposed") {
        return [patch(s, { status: "closed" }), s.status === "active" ? [{ type: "cancel", id: s.id }] : []];
    }
    if (e.type === "target.changed") {
        return [s.target === e.value ? s : patch(s, { target: e.value }), []];
    }
    if (e.type === "name.changed") {
        return [s.name === e.value ? s : patch(s, { name: e.value }), []];
    }
    if (e.type === "submitted") {
        const nextId = s.mode === "add" ? e.resolvedId || s.freshId : s.id;
        const switching = s.status === "active" && s.id !== nextId;
        if (
            s.target.trim().length === 0 ||
            (s.status === "active" && s.challenge) ||
            (isBusy(s, e.snapshot) && (!switching || e.snapshot.submitting))
        ) {
            return [s, []];
        }
        const effects = [];
        if (switching) {
            effects.push({ type: "cancel", id: s.id });
        }
        // Each start forgets the prompts shown before it.
        const nextState = {
            status: "active",
            id: nextId,
            freshId: s.freshId,
            mode: s.mode,
            target: s.target,
            name: s.name,
            prompted: false,
            challenge: null,
        };
        effects.push({ type: "connect", config: { id: nextId, target: s.target, name: s.name } });
        return [nextState, effects];
    }
    if (s.status === "idle") {
        return [s, []];
    }
    const challenge = s.challenge;
    if (e.type === "response.changed") {
        if (!challenge || challenge.prompt.id !== e.prompt || challenge.response === e.value) {
            return [s, []];
        }
        return [patch(s, { challenge: { prompt: challenge.prompt, response: e.value } }), []];
    }
    if (e.type === "responded") {
        const item = e.snapshot.item;
        if (
            !challenge ||
            !item ||
            !item.prompt ||
            item.prompt.id !== challenge.prompt.id ||
            isWaiting(s, e.snapshot) ||
            (!challenge.prompt.confirm && challenge.response.length === 0)
        ) {
            return [s, []];
        }
        return [
            s,
            [
                {
                    type: "respond",
                    prompt: challenge.prompt.id,
                    value: challenge.prompt.confirm ? "yes" : challenge.response,
                },
            ],
        ];
    }
    // synced
    const snapshot = e.snapshot;
    if (!snapshot.submitting && stageOf(snapshot) === "ready") {
        return [patch(s, { status: "completed" }), [{ type: "complete" }]];
    }
    const prompt = snapshot.item ? snapshot.item.prompt : null;
    if (prompt) {
        if (challenge && challenge.prompt.id === prompt.id) {
            return [s, []];
        }
        return [patch(s, { prompted: true, challenge: { prompt, response: "" } }), []];
    }
    // The prompt this window answered stays, disabled, while the app half checks the answer;
    // any other goes once it clears it.
    if (
        !challenge ||
        (snapshot.answeredPrompt === challenge.prompt.id &&
            !snapshot.error &&
            (snapshot.submitting || stageOf(snapshot) === "connecting"))
    ) {
        return [s, []];
    }
    return [patch(s, { challenge: null }), []];
};

// What the dialog shows (`viewSshDialog`).
dialog.view = function view(s, snapshot) {
    const shown = s.status === "active" || s.status === "completed";
    const prompted = shown && s.prompted;
    const challenge = shown ? s.challenge : null;
    const settled = s.status === "completed" || s.status === "closed";
    const busy = isBusy(s, snapshot);
    const waiting = isWaiting(s, snapshot) || settled;
    // The attempt ended without a server or an error, as when the app half goes away as it starts.
    const lost =
        s.status === "active" &&
        !snapshot.submitting &&
        !snapshot.activeAttempt &&
        !snapshot.item &&
        !snapshot.error;
    let err = null;
    if (snapshot.error || lost) {
        err = "common.requestFailed";
    } else if (snapshot.item && snapshot.item.error) {
        err = `error.${snapshot.item.error}`;
    }
    const detail = err !== null && snapshot.item ? diagnosticDetail(snapshot.item.detail) : null;
    let primary;
    if (challenge) {
        primary = {
            action: "respond",
            disabled: waiting || (!challenge.prompt.confirm && challenge.response.length === 0),
            label: waiting ? "stage.connecting" : challenge.prompt.confirm ? "trust" : "continue",
        };
    } else {
        primary = {
            action: "submit",
            disabled: busy || s.target.trim().length === 0 || settled,
            label: busy ? "stage.connecting" : s.mode === "add" ? "form.add" : "connect",
        };
    }
    return {
        title: prompted || s.mode !== "add" ? "connectTo" : "add",
        showForm: s.mode !== "prompt" && (!prompted || (err !== null && challenge === null)),
        inputsDisabled: busy || challenge !== null || settled,
        prompt: challenge ? challenge.prompt : null,
        waiting,
        error: err,
        detail,
        primary,
    };
};

// The dialog's body inside the host's frame.
dialog.render = function render(env, v) {
    const c = env.dialog;
    if (!c.state) {
        return null;
    }
    const s = c.state;
    const snapshot = c.snapshot();
    const view = dialog.view(s, snapshot);
    const I18n = env.I18n;
    const targetText = env.target.Text();
    const host = command.name({
        target: view.title === "connectTo" && targetText.length === 0 && snapshot.item ? snapshot.item.config.target : targetText,
        name: env.name.Text(),
    });
    const title = view.title === "connectTo" ? I18n.T("connectTo", { host }) : I18n.T("add");
    const label = (text) => ui.text(text, { size: 13, weight: "medium", lineHeight: 16, color: "text-chrome" });
    const body = [];
    if (view.showForm) {
        body.push(
            ui.col({ w: "full", gap: 8 }, [
                label(I18n.T("target")),
                ui.field({
                    key: "ssh-target",
                    editor: env.target,
                    placeholder: I18n.T("placeholder"),
                    size: "large",
                    invalid: view.error !== null,
                    disabled: view.inputsDisabled,
                    w: "full",
                    dir: "ltr",
                }),
            ])
        );
        body.push(
            ui.col({ w: "full", gap: 8 }, [
                label(I18n.T("form.name")),
                ui.field({
                    key: "ssh-name",
                    editor: env.name,
                    placeholder: I18n.T("form.namePlaceholder"),
                    size: "large",
                    disabled: view.inputsDisabled,
                    w: "full",
                    dir: "auto",
                }),
            ])
        );
    }
    if (view.prompt) {
        const block = [
            ui.col({ key: "ssh-prompt", w: "full", maxH: 200, scrollY: true }, [
                ui.text(view.prompt.text, {
                    mono: true,
                    size: 12,
                    weight: "regular",
                    lineHeight: 16,
                    wrap: true,
                    selectable: true,
                    color: "text-chrome",
                    dir: "auto",
                }),
            ]),
        ];
        if (!view.prompt.confirm) {
            block.push(
                ui.field({
                    key: "ssh-response",
                    editor: env.response,
                    size: "large",
                    secure: true,
                    disabled: view.waiting,
                    w: "full",
                })
            );
        }
        body.push(ui.col({ w: "full", gap: 8 }, block));
    }
    if (view.error !== null) {
        const errorText = ui.text(I18n.T(view.error), {
            key: "ssh-error",
            size: 11,
            weight: "regular",
            lineHeight: 16,
            wrap: true,
            color: "status-danger",
            role: "status",
        });
        if (view.detail !== null) {
            body.push(
                ui.col({ w: "full", gap: 8 }, [
                    errorText,
                    ui.col(
                        {
                            key: "ssh-error-detail",
                            w: "full",
                            maxH: 120,
                            scrollY: true,
                            py: 8,
                            px: 12,
                            radius: 6,
                            fill: "surface-3",
                        },
                        [
                            ui.text(view.detail, {
                                mono: true,
                                size: 11,
                                weight: "regular",
                                lineHeight: 16,
                                wrap: true,
                                selectable: true,
                                color: "text-muted",
                                w: "full",
                                dir: "auto",
                            }),
                        ]
                    ),
                ])
            );
        } else {
            body.push(errorText);
        }
    }
    return ui.col({ key: "ssh-dialog", w: "full" }, [
        ui.row({ w: "full", pad: 16, align: "center" }, [
            ui.text(title, { size: 13, weight: "medium", lineHeight: 16, tracking: -0.04, color: "text-chrome" }),
        ]),
        // Divider occupies a full point between DialogHeader and DialogBody.
        ui.box({ w: "full", h: 1, opacity: 0.5, fill: "border-strong" }),
        ui.col({ w: "full", px: 16, pt: 16, pb: 8, gap: 24 }, body),
        ui.row({ w: "full", pad: 16, gap: 8 }, [
            ui.spacer(),
            ui.button({
                key: "ssh-cancel",
                text: I18n.T("common.cancel"),
                variant: "neutral",
                onPress: () => {
                    env.close();
                },
            }),
            ui.button({
                key: "ssh-primary",
                text: I18n.T(view.primary.label),
                variant: "contrast",
                disabled: view.primary.disabled,
                onPress: () => {
                    if (view.primary.action === "respond") {
                        c.respond();
                    } else {
                        c.submit();
                    }
                },
            }),
        ]),
    ]);
};

module.exports = dialog;
