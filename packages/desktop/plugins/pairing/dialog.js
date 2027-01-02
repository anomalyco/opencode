// Lazily loaded Pair a device dialog (QR code, links, pairing code, countdown, address editor,
// paired/cancelled states, and retry states). Deferred until the user opens the Pair a device dialog.

const ui = require("@opencode/ui");

// `text-13-regular` as the page's alerts draw it.
const ALERT = Object.freeze({
    size: 13,
    weight: "regular",
    lineHeight: 20,
    color: "status-danger",
    role: "alert",
    wrap: true,
});
const ALERT_CENTER = Object.freeze({
    size: 13,
    weight: "regular",
    lineHeight: 20,
    color: "status-danger",
    role: "alert",
    wrap: true,
    textAlign: "center",
});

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

function render(v, ctrl) {
    const s = ctrl.getState();
    if (!s) {
        return null;
    }
    const { I18n, Dialog, System, Qr, rev, addressEditor } = ctrl;
    const uiState = ctrl.ui;
    const machine = ctrl.getMachine();

    function close() {
        uiState.editing = false;
        uiState.invalid = false;
        Dialog.Close();
        ctrl.dispatch({ type: "dialog.closed" });
        ctrl.dispatchCopy({ type: "reset" });
        ctrl.dispatchWordsCopy({ type: "reset" });
    }

    function openEditor() {
        const state = ctrl.getState();
        addressEditor.SetText((state && state.address) || "");
        uiState.invalid = false;
        uiState.editing = true;
        addressEditor.Focus();
        rev.Fire();
    }

    function saveAddress() {
        if (ctrl.closeIfDismissed()) {
            return;
        }
        const parsed = parseAddress(addressEditor.Text());
        if (!parsed) {
            uiState.invalid = true;
            rev.Fire();
            return;
        }
        uiState.editing = false;
        uiState.invalid = false;
        ctrl.dispatchCopy({ type: "reset" });
        ctrl.dispatchWordsCopy({ type: "reset" });
        ctrl.dispatch({ type: "address.saved", address: parsed.address });
    }

    const d = s.dialog;
    if (d.status !== "closed") {
        ctrl.markDialogSeenOpen();
    }
    const loading = d.status === "code" || d.status === "waiting" || d.status === "restarting";
    const setup = d.status === "turning-on" || d.status === "tunnel";
    const kind = loading ? "loading" : setup ? "setup" : d.status;
    // Another phase of the dialog, such as Try again setting up remote access, leaves the editor.
    if (kind !== uiState.lastKind) {
        uiState.lastKind = kind;
        uiState.editing = false;
        uiState.invalid = false;
    }
    function refreshBtn(disabled, variant) {
        return ui.button({
            key: "pairing-refresh",
            text: I18n.T("refresh"),
            variant: variant || "ghost",
            disabled,
            onPress: () => {
                if (ctrl.closeIfDismissed()) {
                    return;
                }
                ctrl.dispatchCopy({ type: "reset" });
                ctrl.dispatchWordsCopy({ type: "reset" });
                ctrl.dispatch({ type: "code.refresh" });
            },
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
                invalid: uiState.invalid,
                onSubmit: saveAddress,
            }),
        ];
        if (uiState.invalid) {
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
                    onPress: () => {
                        uiState.editing = false;
                        uiState.invalid = false;
                        rev.Fire();
                    },
                }),
                ui.button({
                    key: "pairing-address-save",
                    text: I18n.T("address.save"),
                    variant: "neutral",
                    onPress: saveAddress,
                }),
            ])
        );
        return ui.col({ key: "pairing-address-editor", w: "full", gap: 8 }, items);
    }
    const body = [];
    const url = d.status === "ready" ? d.url : null;
    const code = d.status === "ready" ? d.code : null;
    const copyView = ctrl.copyView(url);
    const wordsCopyView = ctrl.wordsCopyView(code);
    if (d.status === "ready") {
        if (d.p2p === true) {
            // CLI layout: links (tunnel first, LAN, then loopback), QR code (reachable URLs if any,
            // else loopback), pairing code prominently below the QR with copy button, and inline note
            // when only loopback URLs exist.
            const orderedUrls = Array.isArray(d.urls) ? d.urls : d.address ? [d.address] : [];
            const links = Array.isArray(d.links) && d.links.length > 0 ? d.links : d.url ? [d.url] : [];
            const qrTargets = machine.qrUrls(orderedUrls);
            const qrPayload = {
                code: d.code,
                urls: qrTargets.length > 0 ? qrTargets : d.address ? [d.address] : [],
            };
            if (d.hostname) {
                qrPayload.name = d.hostname;
            }
            const relays = Array.isArray(d.relays)
                ? d.relays.map((r) => (typeof r === "string" ? r.trim() : "")).filter((r) => r.length > 0)
                : [];
            if (
                relays.length > 0 &&
                !(relays.length === 1 && relays[0].replace(/\/+$/, "") === "wss://p2p.anoma.ly/ws")
            ) {
                qrPayload.relays = relays;
            }
            if (links.length > 0) {
                body.push(
                    ui.col(
                        {
                            key: "pairing-links",
                            w: "full",
                            radius: 6,
                            fill: "surface-1",
                            px: 12,
                            py: 8,
                            gap: 4,
                        },
                        links.map((link, idx) =>
                            ui.text(link, {
                                key: `pairing-link-${idx}`,
                                size: 12,
                                weight: "regular",
                                lineHeight: 16,
                                color: idx === 0 ? "text-chrome" : "text-muted",
                                mono: true,
                                selectable: true,
                                wrap: true,
                            })
                        )
                    )
                );
            }
            const qr = Qr.Encode(JSON.stringify(qrPayload));
            body.push(
                frame({ h: 280, fill: "bg-base", role: "img", label: I18n.T("qr") }, [
                    ui.box({ w: 240, h: 240, fill: ui.hex("#ffffff") }, [
                        ui.icon(qr.icon, { size: 240, color: ui.hex("#000000") }),
                    ]),
                ])
            );
            // Prominent pairing code below the QR with a dedicated Copy button.
            body.push(
                ui.row(
                    {
                        key: "pairing-words-box",
                        w: "full",
                        radius: 6,
                        fill: "surface-1",
                        px: 12,
                        py: 10,
                        gap: 8,
                        align: "center",
                    },
                    [
                        ui.text(d.code, {
                            key: "pairing-words-text",
                            grow: 1,
                            shrink: true,
                            minW: 0,
                            size: 15,
                            weight: "medium",
                            lineHeight: 20,
                            color: "text-chrome",
                            mono: true,
                            selectable: true,
                            wrap: true,
                        }),
                        ui.button({
                            key: "pairing-copy-words",
                            text: I18n.T(wordsCopyView.label),
                            icon: wordsCopyView.icon,
                            variant: "neutral",
                            size: "small",
                            disabled: wordsCopyView.disabled,
                            onPress: () => {
                                ctrl.dispatchWordsCopy({ type: "copy.requested", url: d.code });
                            },
                        }),
                    ]
                )
            );
            if (machine.isLoopbackOnly(orderedUrls)) {
                body.push(
                    ui.text(I18n.T("loopback.note"), {
                        key: "pairing-loopback-note",
                        size: 12,
                        weight: "regular",
                        lineHeight: 16,
                        color: "text-muted",
                        wrap: true,
                    })
                );
            }
        } else {
            // Flag-off legacy layout: unchanged.
            const qr = Qr.Encode(JSON.stringify({ code: d.code, urls: [d.address] }));
            body.push(
                frame({ fill: "bg-base", role: "img", label: I18n.T("qr") }, [
                    ui.box({ w: 320, h: 320, fill: ui.hex("#ffffff") }, [
                        ui.icon(qr.icon, { size: 320, color: ui.hex("#000000") }),
                    ]),
                ])
            );
        }
        if (uiState.editing) {
            body.push(addressEditorView());
        } else {
            body.push(
                ui.row({ w: "full", gap: 8, align: "center", wrap: true }, [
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
                            onPress: openEditor,
                        }),
                        refreshBtn(d.refreshing != null),
                        ui.button({
                            key: "pairing-copy-link",
                            text: I18n.T(copyView.label),
                            icon: copyView.icon,
                            variant: "neutral",
                            disabled: copyView.disabled,
                            onPress: () => {
                                ctrl.dispatchCopy({ type: "copy.requested", url: d.url });
                            },
                        }),
                    ]),
                ])
            );
        }
    } else if (d.status === "paired") {
        const pairedName = ctrl.deviceDisplayName(d.device);
        body.push(
            frame({ role: "status", gap: 12 }, [
                ui.text(I18n.T("paired.title", { name: pairedName }), {
                    key: "pairing-paired-title",
                    size: 15,
                    weight: "medium",
                    lineHeight: 20,
                    color: "text-chrome",
                    textAlign: "center",
                    wrap: true,
                }),
                ui.row({ gap: 8, align: "center" }, [
                    ui.button({
                        key: "pairing-pair-another",
                        text: I18n.T("paired.another"),
                        variant: "ghost",
                        onPress: () => {
                            if (ctrl.closeIfDismissed()) {
                                return;
                            }
                            ctrl.dispatch({ type: "code.refresh" });
                        },
                    }),
                    ui.button({
                        key: "pairing-done",
                        text: I18n.T("paired.done"),
                        variant: "neutral",
                        onPress: close,
                    }),
                ]),
            ])
        );
    } else if (d.status === "cancelled") {
        const cancelledMsg =
            d.reason === "guess_limit" ? I18n.T("cancelled.guessLimit") : I18n.T("cancelled.generic");
        body.push(
            frame({ role: "alert", gap: 12 }, [
                ui.text(cancelledMsg, { ...ALERT_CENTER, key: "pairing-cancelled-message" }),
                refreshBtn(false, "neutral"),
            ])
        );
    } else if (loading || setup) {
        const inner = [ui.loader({ size: 20 })];
        if (setup) {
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
                        disabled: uiState.editing,
                        onPress: openEditor,
                    }),
                    ui.button({
                        key: "pairing-retry",
                        text: I18n.T("retry"),
                        variant: "neutral",
                        onPress: () => {
                            if (ctrl.closeIfDismissed()) {
                                return;
                            }
                            ctrl.dispatch({ type: "retry" });
                        },
                    }),
                ]),
            ])
        );
        if (uiState.editing) {
            body.push(addressEditorView());
        }
    } else if (d.status === "code-error") {
        // A failed code fetch hides the link, so the way to try again stays next to the error.
        // Surface the server's message (such as a 403 policy denial) when available.
        body.push(
            ui.col({ w: "full", gap: 4, align: "center" }, [
                ui.text(d.message || I18n.T("error"), { ...ALERT_CENTER, key: "pairing-code-error" }),
                refreshBtn(false),
            ])
        );
    } else {
        body.push(frame({ gap: 12 }, [ui.text(I18n.T("pair.unavailable"), ALERT_CENTER)]));
    }
    if (copyView.error || wordsCopyView.error) {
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
                    onPress: close,
                },
                [ui.icon("dialog-close", { size: 16, color: "icon-weak" })]
            ),
        ]),
        ui.col({ key: "pairing-dialog-body", w: "full", gap: 16, px: 16, pb: 16 }, body),
    ]);
}

module.exports = { render, parseAddress };