// Lazily loaded Settings > Pairing page view. Deferred until the user opens Settings > Pairing.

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

const ROW_TITLE = Object.freeze({
    size: 13,
    weight: "medium",
    lineHeight: 20,
    color: "text-chrome",
});

const ROW_SUBLINE = Object.freeze({
    size: 12,
    weight: "regular",
    lineHeight: 16,
    color: "text-muted",
    wrap: true,
});

function formatRelativeTime(I18n, timestampMs, nowMs) {
    if (typeof timestampMs !== "number" || !Number.isFinite(timestampMs) || timestampMs <= 0) {
        return null;
    }
    const diffSec = Math.max(0, Math.floor((nowMs - timestampMs) / 1000));
    if (diffSec < 60) {
        return I18n.T("devices.justNow");
    }
    const diffMin = Math.floor(diffSec / 60);
    if (diffMin < 60) {
        return I18n.T("devices.minutesAgo", { count: diffMin });
    }
    const diffHr = Math.floor(diffMin / 60);
    if (diffHr < 24) {
        return I18n.T("devices.hoursAgo", { count: diffHr });
    }
    const diffDays = Math.floor(diffHr / 24);
    if (diffDays < 30) {
        return I18n.T("devices.daysAgo", { count: diffDays });
    }
    if (typeof I18n.Date === "function") {
        return I18n.Date(timestampMs, "monthDay");
    }
    return I18n.T("devices.daysAgo", { count: diffDays });
}

function hasCapability(device, cap) {
    return Array.isArray(device && device.capabilities) && device.capabilities.includes(cap);
}

function roleBadge(I18n, device) {
    if (device.legacy === true) {
        return ui.badge({ text: I18n.T("devices.role.legacy"), variant: "subtle" });
    }
    const hasClient = hasCapability(device, "client");
    const hasWorker = hasCapability(device, "worker");
    if (hasClient && hasWorker) {
        return ui.badge({
            text: `${I18n.T("devices.role.client")} + ${I18n.T("devices.role.worker")}`,
            variant: "accent",
        });
    }
    if (hasWorker) {
        return ui.badge({ text: I18n.T("devices.role.worker"), variant: "accent" });
    }
    return ui.badge({ text: I18n.T("devices.role.client"), variant: "neutral" });
}

function statusBadge(I18n, device) {
    const st = device && device.status && typeof device.status === "object" ? device.status.type : null;
    if (!hasCapability(device, "worker")) {
        return null;
    }
    if (st === "online") {
        return ui.badge({ text: I18n.T("devices.status.online"), variant: "success" });
    }
    if (st === "incompatible") {
        return ui.badge({ text: I18n.T("devices.status.incompatible"), variant: "warning" });
    }
    if (st === "unpaired") {
        return ui.badge({ text: I18n.T("devices.status.unpaired"), variant: "subtle" });
    }
    if (st === "offline") {
        return ui.badge({ text: I18n.T("devices.status.offline"), variant: "subtle" });
    }
    return null;
}

function deviceMeta(I18n, device, nowMs) {
    const parts = [];
    if (typeof device.platform === "string" && device.platform.length > 0) {
        parts.push(device.platform);
    }
    const paired = formatRelativeTime(I18n, device.pairedAt, nowMs);
    if (paired) {
        parts.push(I18n.T("devices.pairedAt", { time: paired }));
    }
    const lastSeen = formatRelativeTime(I18n, device.lastSeen, nowMs);
    if (lastSeen) {
        parts.push(I18n.T("devices.lastSeen", { time: lastSeen }));
    }
    if (typeof device.runningProcesses === "number" && device.runningProcesses > 0) {
        parts.push(
            device.runningProcesses === 1
                ? I18n.T("devices.runningProcessesOne")
                : I18n.T("devices.runningProcesses", { count: device.runningProcesses })
        );
    }
    if ((device.legacy === true || !device.name) && typeof device.id === "string" && device.id.length > 0) {
        parts.push(device.id);
    }
    return parts.join(" · ");
}

function deviceRow(device, ctrl, nowMs) {
    const I18n = ctrl.I18n;
    const displayName = ctrl.deviceDisplayName(device);
    const removing = ctrl.devices.removing[device.id] === true;
    const titleLine = [
        ui.text(displayName, { ...ROW_TITLE, shrink: true, minW: 0 }),
        roleBadge(I18n, device),
    ];
    const stBadge = statusBadge(I18n, device);
    if (stBadge) {
        titleLine.push(stBadge);
    }
    if (device.current === true) {
        titleLine.push(ui.badge({ text: I18n.T("devices.thisDevice"), variant: "subtle" }));
    }
    const infoCol = [ui.row({ gap: 6, align: "center", wrap: true, minW: 0 }, titleLine)];
    const meta = deviceMeta(I18n, device, nowMs);
    if (meta) {
        infoCol.push(ui.text(meta, ROW_SUBLINE));
    }
    return ui.row(
        {
            key: `device-row-${device.id}`,
            w: "full",
            gap: 16,
            py: 14,
            align: "center",
        },
        [
            ui.col({ grow: 1, shrink: true, minW: 0, gap: 4 }, infoCol),
            ui.button({
                key: `device-remove-${device.id}`,
                text: removing ? I18n.T("devices.removing") : I18n.T("devices.remove"),
                variant: "ghost",
                size: "small",
                disabled: removing,
                onPress: () => {
                    ctrl.removeDevice(device);
                },
            }),
        ]
    );
}

function devicesSection(ctrl) {
    const I18n = ctrl.I18n;
    const ds = ctrl.devices;
    const nowMs = ctrl.System.Now();
    const rows = [];
    if (ds.status === "loading" && ds.items.length === 0) {
        rows.push(
            ui.row({ key: "settings-devices-loading", w: "full", py: 16, gap: 8, align: "center" }, [
                ui.loader({ size: 16 }),
                ui.text(I18n.T("devices.loading"), ROW_SUBLINE),
            ])
        );
    } else if (ds.status === "error" && ds.items.length === 0) {
        rows.push(
            ui.row({ key: "settings-devices-error", w: "full", py: 16, gap: 8, align: "center", wrap: true }, [
                ui.text(ds.error || I18n.T("devices.error"), ALERT),
                ui.spacer(),
                ui.button({
                    key: "devices-retry",
                    text: I18n.T("retry"),
                    variant: "ghost",
                    size: "small",
                    onPress: () => {
                        ctrl.refreshDevices();
                    },
                }),
            ])
        );
    } else if (ds.items.length === 0) {
        rows.push(
            ui.row({ key: "settings-devices-empty", w: "full", py: 16 }, [
                ui.text(I18n.T("devices.empty"), ROW_SUBLINE),
            ])
        );
    } else {
        for (const device of ds.items) {
            rows.push(deviceRow(device, ctrl, nowMs));
        }
    }
    const nodes = [
        ui.settingsList({ key: "settings-devices", title: I18n.T("devices.title") }, rows),
    ];
    if (ds.removeError) {
        nodes.push(ui.text(ds.removeError, { ...ALERT, key: "devices-remove-error" }));
    }
    return nodes;
}

function deprecationBanner(ctrl) {
    const I18n = ctrl.I18n;
    return ui.row({ key: "pairing-deprecated-banner", w: "full", gap: 2, align: "stretch" }, [
        ui.box({ w: 2, fill: "status-warning" }),
        ui.row(
            {
                grow: 1,
                shrink: true,
                minW: 0,
                gap: 12,
                pad: 12,
                align: "center",
                corners: [0, 6, 6, 0],
                fill: "status-warning-bg",
            },
            [
                ui.icon("warning", { size: 16, color: "status-warning" }),
                ui.col({ grow: 1, shrink: true, minW: 0, gap: 2 }, [
                    ui.text(I18n.T("deprecated.title"), ROW_TITLE),
                    ui.text(I18n.T("deprecated.description"), ROW_SUBLINE),
                ]),
                ui.button({
                    key: "pairing-open-link",
                    text: I18n.T("deprecated.openLink"),
                    variant: "neutral",
                    onPress: () => {
                        ctrl.openLink();
                    },
                }),
            ]
        ),
    ]);
}

function pairRow(v, disabled, ctrl) {
    const I18n = ctrl.I18n;
    return ui.settingsRow(
        { id: "pairing", title: I18n.T("pair.title"), description: I18n.T("pair.description") },
        ui.button({
            key: "settings-pair-device",
            text: I18n.T("pair.open"),
            variant: "neutral",
            disabled,
            onPress: () => {
                ctrl.closeIfOpen();
                ctrl.dispatch({ type: "dialog.opened" });
            },
        })
    );
}

function render(v, ctrl) {
    const I18n = ctrl.I18n;
    const live = ctrl.live;
    const machine = ctrl.getMachine();
    // The page's state starts on its first draw, which already shows it as the app half's
    // first answers leave it: remote access reading, the display setting known.
    let s = ctrl.getState();
    if (!s) {
        task.delay(0, ctrl.ensure);
        const starting = machine.create(true);
        if (live.State() === "active") {
            starting.remote = { status: "loading", attempt: 0, waiting: false, failures: 0 };
            // The app half answers the display setting at once.
            starting.screen = { status: "ready", enabled: ctrl.api().screenActive === true };
        }
        s = starting;
    }
    const view = machine.page(s);
    const rows = [pairRow(v, view.pairDisabled, ctrl)];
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
                    onChange: (event) => {
                        ctrl.dispatch({ type: "toggled", enabled: event.checked === true });
                    },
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
                    onChange: (event) => {
                        ctrl.dispatch({ type: "screen.toggled", enabled: event.checked === true });
                    },
                })
            )
        );
    }
    const section = view.devicesEnabled
        ? [deprecationBanner(ctrl), ui.settingsList({ key: "pairing-list" }, rows)]
        : [ui.settingsList({ key: "pairing-list" }, rows)];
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
                    onPress: () => {
                        ctrl.dispatch({ type: "screen.retry" });
                    },
                }),
            ])
        );
    }
    if (view.unavailable) {
        section.push(ui.text(I18n.T("pair.unavailable"), ALERT));
    }
    if (view.devicesEnabled) {
        for (const node of devicesSection(ctrl)) {
            section.push(node);
        }
    }
    return ui.col({ key: "pairing-section", w: "full", gap: 16 }, section);
}

module.exports = { render, formatRelativeTime, deviceMeta };