// Add WSL server, drawn (Desktop's `dialog.tsx`, `dialog.css`): the installed distros to pick
// from with each one's status, Check again, Need another distro? opening the catalog of distros
// to install, and the setup card when WSL itself isn't there, each in the host's dialog frame (480,
// as tall as its content). Desktop's `.settings-wsl-dialog` and `.settings-wsl-not-installed-dialog`
// rules never match (the class lands on the dialog's content, not its root), so neither changes
// the frame or the header and footer padding.

const ui = require("@opencode/ui");

const view = {};

// `text-13-regular` with Desktop's -0.04 tracking.
const BODY = Object.freeze({ size: 13, weight: "regular", lineHeight: 16, tracking: -0.04, color: "text-chrome" });

function t(env, text) {
    return env.I18n.T(text.key, text.params);
}

// WSL isn't installed (the error names it, or there's none), rather than broken.
function missing(err) {
    if (!err) {
        return true;
    }
    const e = err.toLowerCase();
    return (
        e.includes("wsl is not installed") ||
        e.includes("not been installed") ||
        e.includes("wsl --install") ||
        e.includes("wsl.exe --install")
    );
}

// What the host's frame holds.
function container(children) {
    return ui.col({ key: "wsl-dialog", w: "full" }, children);
}

function loading() {
    return container([ui.row({ w: "full", px: 24, py: 48, center: true }, [ui.loader({ size: 16 })])]);
}

// `[data-slot="dialog-footer"]`: its buttons at its end, 8 apart, 16 in.
function footer(buttons) {
    return ui.row({ w: "full", gap: 8, pad: 16 }, [ui.spacer(), ...buttons]);
}

function radioRow(v, key, label, description, tone, checked, disabled, rule, minH, pick) {
    const rowProps = {
        key,
        w: "full",
        minH,
        pt: 14,
        pr: 14,
        pb: 14,
        pl: 16,
        role: "radio",
        label,
    };
    if (!disabled) {
        rowProps.onPress = v.Handler(pick);
    }
    const radioProps = {
        text: label,
        description,
        checked,
        disabled,
        lineHeight: 16,
        grow: 1,
    };
    if (tone !== null && tone !== undefined) {
        radioProps.tone = tone;
    }
    const r = ui.row(rowProps, [ui.radio(radioProps)]);
    if (rule) {
        return ui.col({ w: "full" }, [r, ui.box({ w: "full", h: 0.5, fill: "border-base" })]);
    }
    return r;
}

function header(title) {
    return ui.col({ w: "full" }, [
        ui.row({ w: "full", pad: 16, align: "center" }, [
            ui.text(title, { size: 13, weight: "medium", lineHeight: 16, tracking: -0.04, color: "text-chrome" }),
        ]),
        ui.box({ w: "full", h: 0.5, fill: "border-strong" }),
    ]);
}

// "Need another distro?": opens the catalog.
function catalogCard(env, v, m) {
    const cardProps = {
        key: "wsl-catalog-card",
        role: "button",
        label: env.I18n.T("onboarding.needAnotherDistro"),
        w: "full",
        minH: 64,
        pt: 14,
        pr: 14,
        pb: 16,
        pl: 16,
        gap: 12,
        radius: 8,
        border: "border-base",
        borderWidth: 0.5,
        opacity: m.busy ? 0.5 : 1,
    };
    if (!m.busy) {
        cardProps.onPress = v.Handler(() => {
            env.controller.dispatch({
                type: "catalog.opened",
                defaultTarget: m.installable.length > 0 ? m.installable[0].name : null,
                busy: m.busy,
            });
        });
    }
    return ui.row(cardProps, [
        ui.icon("download", { size: 16, color: "icon-base" }),
        ui.col({ grow: 1, shrink: true, minW: 0, gap: 6 }, [
            ui.text(env.I18n.T("onboarding.needAnotherDistro"), BODY),
            // 12 tall in Desktop's CSS, but its button lays the line out 14 tall.
            ui.text(env.I18n.T("onboarding.needAnotherDistroHint"), {
                size: 12,
                weight: "regular",
                lineHeight: 14,
                tracking: 0.05,
                color: "text-muted",
            }),
        ]),
        ui.icon("chevron", { size: 16, color: "icon-weak" }),
    ]);
}

function mainView(env, v, m) {
    const c = env.controller;
    const checkAgain = ui.button({
        key: "wsl-check-again",
        text: env.I18n.T("onboarding.checkAgain"),
        variant: "ghost-muted",
        size: "small",
        disabled: m.busy,
        onPress: v.Handler(() => {
            c.dispatch({ type: "distros.refresh.requested", busy: c.model().busy });
        }),
    });
    const section = ui.row({ w: "full", h: 24, pl: 9, gap: 12, align: "center", justify: "between" }, [
        ui.text(env.I18n.T("onboarding.installedDistros"), BODY),
        checkAgain,
    ]);
    const rows = [];
    if (m.addable.length === 0) {
        const words =
            m.visibleInstalled.length > 0
                ? env.I18n.T("onboarding.allDistrosAdded")
                : env.I18n.T("onboarding.noDistros");
        rows.push(ui.text(words, { size: 13, weight: "regular", lineHeight: 18.2, color: "text-muted", pad: 16 }));
    } else {
        for (let i = 0; i < m.addable.length; i += 1) {
            const d = m.addable[i];
            const status = m.statuses[d.name];
            const disabled = d.version === 1 || m.busy;
            const tone = status && status.tone !== "muted" ? status.tone : null;
            const name = d.name;
            rows.push(
                radioRow(
                    v,
                    `wsl-distro-${name}`,
                    name,
                    status ? t(env, status.label) : "",
                    tone,
                    m.selected === name,
                    disabled,
                    i < m.addable.length - 1,
                    62,
                    () => {
                        c.dispatch({ type: "distro.selected", distro: name });
                    }
                )
            );
        }
    }
    const list = ui.col(
        {
            key: "wsl-distro-list",
            w: "full",
            maxH: 220,
            radius: 8,
            fill: "bg-base",
            shadow: "raised",
            scrollY: true,
            clip: true,
        },
        rows
    );
    const bodyChildren = [section, list];
    if (m.installable.length > 0) {
        bodyChildren.push(catalogCard(env, v, m));
    }
    const pb = m.primary;
    const primaryProps = {
        key: "wsl-primary",
        text: t(env, pb.label),
        variant: pb.variant === "contrast" ? "contrast" : "neutral",
        loading: pb.loading,
        disabled: !pb.loading && pb.disabled,
        onPress: v.Handler(() => {
            const now = c.model();
            const button = now.primary;
            c.dispatch({
                type: "primary.requested",
                distro: now.selected,
                action:
                    button.action === "install-opencode"
                        ? "install-opencode"
                        : button.action === "add"
                          ? "add"
                          : null,
                disabled: button.disabled || button.loading,
            });
        }),
    };
    if (pb.width !== null && pb.width !== undefined) {
        primaryProps.w = pb.width;
    }
    const primary = ui.button(primaryProps);
    const cancel = ui.button({
        key: "wsl-cancel",
        text: env.I18n.T("common.cancel"),
        variant: "neutral",
        disabled: m.adding,
        onPress: v.Handler(() => {
            env.close();
        }),
    });
    return [
        header(env.I18n.T("server.add")),
        ui.col({ w: "full", pt: 16, px: 16, pb: 1, gap: 16 }, bodyChildren),
        footer([cancel, primary]),
    ];
}

function catalogView(env, v, m) {
    const c = env.controller;
    const field = ui.field({
        key: "wsl-catalog-search",
        editor: env.search,
        placeholder: env.I18n.T("onboarding.searchDistros"),
        size: "large",
        disabled: m.busy,
        w: "full",
    });
    const rows = [];
    for (let i = 0; i < m.filtered.length; i += 1) {
        const d = m.filtered[i];
        const name = d.name;
        rows.push(
            radioRow(
                v,
                `wsl-catalog-${name}`,
                d.label,
                "",
                null,
                m.catalogTarget === name,
                m.busy,
                i < m.filtered.length - 1,
                48,
                () => {
                    c.dispatch({ type: "catalog.target.changed", distro: name });
                }
            )
        );
    }
    const list = ui.col(
        {
            key: "wsl-catalog-list",
            w: "full",
            maxH: 220,
            radius: 8,
            border: "border-strong",
            borderWidth: 0.5,
            scrollY: true,
            clip: true,
        },
        rows
    );
    const cancel = ui.button({
        key: "wsl-catalog-cancel",
        text: env.I18n.T("common.cancel"),
        variant: "neutral",
        disabled: m.busy,
        onPress: v.Handler(() => {
            c.dispatch({ type: "catalog.closed", busy: c.model().busy });
        }),
    });
    const installing = m.installingCatalog;
    const install = ui.button({
        key: "wsl-catalog-install",
        text: env.I18n.T("onboarding.installDistro"),
        variant: installing ? "neutral" : "contrast",
        loading: installing,
        disabled: !installing && (m.busy || m.catalogTarget == null),
        w: 99,
        onPress: v.Handler(() => {
            const now = c.model();
            c.dispatch({ type: "catalog.install.requested", distro: now.catalogTarget, busy: now.busy });
        }),
    });
    return [
        header(env.I18n.T("onboarding.installDistro")),
        ui.col({ w: "full", pt: 16, px: 16, pb: 1, gap: 12 }, [field, list]),
        footer([cancel, install]),
    ];
}

// `DialogWslSetup`: WSL not installed, unavailable, or waiting on a restart.
function setupCard(env, v, state, err, isInstallable, busy) {
    let title;
    let description;
    if (state === "pendingRestart") {
        title = env.I18n.T("onboarding.restartRequired");
        description = env.I18n.T("onboarding.windowsRestartRequired");
    } else if (isInstallable) {
        title = env.I18n.T("onboarding.wslNotInstalled.title");
        description = env.I18n.T("onboarding.wslNotInstalled.description");
    } else {
        title = env.I18n.T("onboarding.wslUnavailable.title");
        description = env.I18n.T("onboarding.wslUnavailable.description");
    }
    const message = [
        // dialog.tsx fills it #DBDBDB in either theme.
        ui.icon("warning", { size: 24, color: ui.hex("#DBDBDB") }),
        ui.text(title, {
            size: 15,
            weight: "medium",
            lineHeight: 20,
            tracking: -0.13,
            tabular: true,
            color: "text-chrome",
        }),
        ui.text(description, {
            size: 13,
            weight: "regular",
            lineHeight: 20,
            tracking: -0.04,
            tabular: true,
            maxW: 300,
            wrap: true,
            color: "text-muted",
            textAlign: "center",
        }),
    ];
    if (!isInstallable && err) {
        message.push(
            ui.text(err, {
                size: 12,
                weight: "regular",
                lineHeight: 18,
                tracking: -0.04,
                tabular: true,
                maxW: 360,
                wrap: true,
                mt: 4,
                color: "text-faint",
                textAlign: "center",
            })
        );
    }
    const content = [ui.col({ w: "full", gap: 8, align: "center" }, message)];
    if (state === "unavailable" && isInstallable) {
        content.push(
            ui.button({
                key: "wsl-install",
                text: env.I18n.T("onboarding.installWsl"),
                variant: "neutral",
                disabled: busy,
                onPress: v.Handler(() => {
                    env.controller.dispatch({ type: "wsl.install.requested", busy: env.controller.model().busy });
                }),
            })
        );
    }
    if (state !== "unavailable") {
        content.push(
            ui.button({
                key: "wsl-close",
                text: env.I18n.T("common.close"),
                variant: "neutral",
                onPress: v.Handler(() => {
                    env.close();
                }),
            })
        );
    }
    return container([ui.col({ key: "wsl-setup", w: "full", py: 56, gap: 24, align: "center" }, content)]);
}

view.dialog = function dialog(env, v) {
    const c = env.controller;
    const m = c.model();
    if (m.runtimeState === "checking" || m.runtimeState === "loading") {
        return loading();
    }
    if (m.runtimeState !== "ready") {
        const api = env.api();
        const err = api && api.state.runtime ? api.state.runtime.error : env.I18n.T("error.unavailable");
        return setupCard(env, v, m.runtimeState, err, missing(err), m.busy);
    }
    return container(m.view === "main" ? mainView(env, v, m) : catalogView(env, v, m));
};

module.exports = view;
