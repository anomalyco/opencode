// Lazily loaded debug bar renderer (`bar.tsx`, inline): across the window's foot in the mono
// face, the close button, the latest turn's TIME and TPS, MEMLOG in debug builds, and at the far
// end the motion tools. Loaded only when the bar is visible and the window is not narrow.

const ui = require("@opencode/ui");

let _turn = null;
function getTurn() {
    return _turn || (_turn = require("./turn"));
}

const debugBar = {};

// The speed cell steps through the common slow-downs, then back to full speed.
function nextSpeed(speed) {
    for (const step of [0.5, 0.25, 1]) {
        if (step < speed - 1e-4) {
            return step;
        }
    }
    return 1;
}

// Shortens a session ID for the bar cell (`shortSessionID` in `debug/bar.tsx`).
function shortSessionID(id) {
    if (id == null || id === "") {
        return null;
    }
    if (id.length <= 12) {
        return id;
    }
    return id.slice(0, 8) + "\u2026" + id.slice(-4);
}

// The latest turn of the routed session, read again as its messages change. Paginates
// newest-first via `cursor.next` (omitting `order` on cursor pages per
// `packages/protocol/src/groups/message.ts:23-37`) until the turn boundary (`idle` marker or
// turn-opening prompt) is reached so long turns over 100 messages are not truncated.
const MAX_TURN_PAGES = 10;
function latest(Sessions, Server, sessionId) {
    if (sessionId == null || sessionId === "") {
        return null;
    }
    const session = Sessions.Get(sessionId);
    if (session == null) {
        return null;
    }
    let path = `/api/session/${sessionId}/message?limit=100&order=desc`;
    let pageVersion = session.version;
    const newest = [];
    let seenIdle = false;
    let hasLatest = false;
    let seenInputAfterLatest = false;
    let hitIdleBoundary = false;
    for (let page = 0; page < MAX_TURN_PAGES; page++) {
        const res = Server.Resource(path, pageVersion);
        const json = res.json;
        if (!json || typeof json !== "object" || !Array.isArray(json.data)) {
            break;
        }
        for (const m of json.data) {
            newest.push(m);
            if (m && typeof m === "object") {
                const ty = m.type;
                if (ty === "idle") {
                    if (hasLatest) {
                        hitIdleBoundary = true;
                    } else {
                        seenIdle = true;
                    }
                } else if (hasLatest && (ty === "user" || ty === "synthetic")) {
                    seenInputAfterLatest = true;
                } else if (!hasLatest && ty === "assistant") {
                    const finish = m.finish;
                    const ended =
                        typeof finish === "string" &&
                        finish !== "" &&
                        finish !== "tool-calls" &&
                        finish !== "unknown";
                    const retrying = m.retry != null && m.retry !== false && m.retry !== "";
                    const errored = m.error != null && m.error !== false && m.error !== "";
                    if (retrying || errored || ended) {
                        hasLatest = true;
                    }
                }
            }
        }
        const nextCursor =
            json.cursor &&
            typeof json.cursor === "object" &&
            typeof json.cursor.next === "string" &&
            json.cursor.next !== ""
                ? json.cursor.next
                : null;
        const reachedBoundary = hitIdleBoundary || (seenInputAfterLatest && !seenIdle);
        if (reachedBoundary || nextCursor == null) {
            break;
        }
        // Older pages rarely change; the newest page carries the session's version.
        path = `/api/session/${sessionId}/message?limit=100&cursor=${Server.EncodeUri(nextCursor)}`;
        pageVersion = 0;
    }
    if (newest.length === 0) {
        return null;
    }
    const messages = [];
    for (let i = newest.length - 1; i >= 0; i--) {
        messages.push(newest[i]);
    }
    return getTurn().latest(messages);
}

debugBar.render = function (env, v, props, closable) {
    const {
        I18n,
        Sessions,
        Server,
        System,
        Diagnostics,
        Toast,
        Theme,
        Layout,
        bar,
        memory,
        debugBuild,
        devTools,
        memoryLogActive,
        show,
        isFocused,
        runFocus,
    } = env;
    const dark = Theme.IsDark();
    const sid = props.sessionId != null && props.sessionId !== "" ? props.sessionId : null;
    const t = latest(Sessions, Server, sid) || { duration: null, tps: null };
    const logState = debugBuild ? Diagnostics.Get("memoryLog") : "off";
    const speed = debugBuild ? (Diagnostics.Get("speed") ?? 1) : 1;
    const slow = debugBuild && Diagnostics.Get("slow") === true;
    const knobs = debugBuild && Diagnostics.Get("knobs") === true;
    const direction = devTools ? (Diagnostics.Get("direction") ?? "ltr") : "ltr";
    const focused = devTools && isFocused();
    const version = [
        String(sid),
        String(t.duration),
        String(t.tps),
        String(closable),
        String(logState),
        String(speed),
        String(slow),
        String(knobs),
        direction,
        String(focused),
        String(dark),
        Theme.Current().id,
        I18n.Locale().id,
    ].join(":");
    return v.Memo("debug-bar", version, () => {
        // Desktop's mono ink: `#171717`, white at 93.6% in dark; names and dim values at 70%.
        const ink = ui.hex(dark ? "#ffffffef" : "#171717ff");
        const dim = ui.hex(dark ? "#ffffffa7" : "#171717b3");
        // `surface-raised-base`: a pressed cell, and any cell under the pointer.
        const raised = ui.hex(dark ? "#ffffff0f" : "#00000008");
        function name(words, mt) {
            return ui.text(words, {
                size: 10,
                weight: 900,
                lineHeight: 10,
                tracking: 0.4,
                mono: true,
                color: dim,
                noWrap: true,
                mt,
                dir: "ltr",
            });
        }
        // A reading (`Cell`): its name and value on one baseline; the 10 pt name sits 1.4
        // lower than the 12 pt value line so their baselines meet.
        function cell(key, label, tip, value, isDim) {
            return ui.col({ key, help: tip, helpSide: "top", minH: 20, px: 6, pt: 3, pb: 5 }, [
                ui.row({ gap: 6 }, [
                    name(label, 1.4),
                    ui.text(value.toUpperCase(), {
                        size: 11,
                        weight: "bold",
                        lineHeight: 12,
                        mono: true,
                        tabular: true,
                        color: isDim ? dim : ink,
                        noWrap: true,
                        dir: "ltr",
                    }),
                ]),
            ]);
        }
        // A switch (`ToggleCell`): pressed while on, as a cell under the pointer.
        function toggle(key, label, tip, value, active, onPress) {
            return ui.col(
                {
                    key,
                    role: "button",
                    label: `${label}: ${value}`,
                    help: tip,
                    helpSide: "top",
                    minH: 20,
                    px: 6,
                    pt: 3.5,
                    pb: 5.5,
                    radius: 4,
                    hover: raised,
                    hoverTransition: "instant",
                    fill: active ? raised : null,
                    onPress,
                },
                [
                    ui.row({ gap: 6 }, [
                        name(label, 0.9),
                        ui.text(value.toUpperCase(), {
                            size: 11,
                            weight: "bold",
                            lineHeight: 11,
                            mono: true,
                            color: ink,
                            noWrap: true,
                            dir: "ltr",
                        }),
                    ]),
                ]
            );
        }
        // A copyable reading (`CopyCell` in `debug/bar.tsx`): preserves exact value casing
        // while enabled; disabled renders uppercased and dimmed like `n/a`.
        function copyCell(key, label, tip, value, onPress) {
            const enabled = onPress != null;
            return ui.col(
                {
                    key,
                    role: "button",
                    label: `${label}: ${value}`,
                    help: tip,
                    helpSide: "top",
                    disabled: !enabled,
                    minH: 20,
                    px: 6,
                    pt: 3,
                    pb: 5,
                    radius: 4,
                    hover: enabled ? raised : null,
                    hoverTransition: "instant",
                    onPress,
                },
                [
                    ui.row({ gap: 6 }, [
                        name(label, 1.4),
                        ui.text(enabled ? value : value.toUpperCase(), {
                            size: 11,
                            weight: "bold",
                            lineHeight: 12,
                            mono: true,
                            tabular: true,
                            color: enabled ? ink : dim,
                            noWrap: true,
                            dir: "ltr",
                        }),
                    ]),
                ]
            );
        }
        const na = I18n.T("na");
        const cells = [];
        if (closable) {
            cells.push(
                ui.row(
                    {
                        key: "debug-bar-close",
                        role: "button",
                        label: I18n.T("close.label"),
                        help: I18n.T("close.tip"),
                        helpSide: "top",
                        w: 20,
                        h: 20,
                        radius: 4,
                        center: true,
                        hover: "surface-hover",
                        press: "surface-press",
                        onPress: () => {
                            show(false);
                        },
                    },
                    [ui.icon("close", { size: 16, color: "icon-weak" })]
                )
            );
        }
        const sessionTip = sid != null ? I18n.T("session.tip", { id: sid }) : I18n.T("session.none");
        const copySession =
            sid != null
                ? () => {
                      const id = sid;
                      System.CopyText(id);
                      Toast.Show({ variant: "success", title: I18n.T("common.copied"), description: id });
                  }
                : null;
        cells.push(
            copyCell(
                "debug-bar-session",
                I18n.T("session.label"),
                sessionTip,
                shortSessionID(sid) ?? na,
                copySession
            )
        );
        cells.push(
            cell(
                "debug-bar-time",
                I18n.T("duration.label"),
                I18n.T("duration.tip"),
                t.duration ?? na,
                t.duration == null
            )
        );
        const tps = t.tps != null ? t.tps.toFixed(1) : null;
        cells.push(
            cell("debug-bar-tps", I18n.T("tps.label"), I18n.T("tps.tip"), tps ?? na, tps == null)
        );
        // The dev server's layout tools: the layout direction and forced focus styles.
        if (devTools) {
            const rtl = direction === "rtl";
            cells.push(
                toggle(
                    "debug-bar-direction",
                    I18n.T("direction.label"),
                    I18n.T("direction.tip"),
                    I18n.T(`direction.${direction}`),
                    rtl,
                    () => {
                        Diagnostics.Set("direction", rtl ? "ltr" : "rtl");
                    }
                )
            );
            cells.push(
                toggle(
                    "debug-bar-focus",
                    I18n.T("focus.label"),
                    I18n.T("focus.tip"),
                    I18n.T(focused ? "focus.on" : "focus.off"),
                    focused,
                    () => {
                        runFocus({ type: "toggle" });
                    }
                )
            );
        }
        if (debugBuild) {
            const env = logState === "env";
            const value = env
                ? I18n.T("memory.env")
                : I18n.T(logState === "on" ? "focus.on" : "focus.off");
            cells.push(
                toggle(
                    "debug-bar-memlog",
                    I18n.T("memory.label"),
                    I18n.T(env ? "memory.tipEnv" : "memory.tip"),
                    value,
                    memoryLogActive(logState),
                    () => {
                        // The environment's choice lasts for the launch.
                        if (env) {
                            return;
                        }
                        const on = logState !== "on";
                        memory.Set(on);
                        Diagnostics.Set("memoryLog", on);
                    }
                )
            );
            // A link cell: its name alone.
            function link(key, label, tip, onPress) {
                return ui.row(
                    {
                        key,
                        role: "link",
                        label,
                        help: tip,
                        helpSide: "top",
                        minH: 20,
                        px: 6,
                        pt: 4,
                        pb: 6,
                        radius: 4,
                        hover: raised,
                        hoverTransition: "instant",
                        onPress,
                    },
                    [name(label, 0)]
                );
            }
            const motion = [
                link(
                    "debug-bar-console",
                    I18n.T("console.label"),
                    I18n.T("console.tip"),
                    () => {
                        Layout.OpenPanel("console");
                    }
                ),
                link(
                    "debug-bar-components",
                    I18n.T("lab.label"),
                    I18n.T("lab.tip"),
                    () => {
                        Diagnostics.Set("components", true);
                    }
                ),
                // Plex Mono draws an x between figures as a multiplication sign.
                toggle(
                    "debug-bar-speed",
                    I18n.T("speed.label"),
                    I18n.T("speed.tip"),
                    `${speed.toFixed(2)}\u00d7`,
                    Math.abs(speed - 1) > 1e-4,
                    () => {
                        Diagnostics.Set("speed", nextSpeed(speed));
                    }
                ),
                toggle(
                    "debug-bar-slow",
                    I18n.T("slow.label"),
                    I18n.T("slow.tip"),
                    I18n.T(slow ? "focus.on" : "focus.off"),
                    slow,
                    () => {
                        Diagnostics.Set("slow", !slow);
                    }
                ),
                toggle(
                    "debug-bar-knobs",
                    I18n.T("motion.label"),
                    I18n.T("motion.tip"),
                    I18n.T(knobs ? "focus.on" : "focus.off"),
                    knobs,
                    () => {
                        const b = bar.Get();
                        bar.Set({ visible: b.visible, motion: !knobs });
                        Diagnostics.Set("knobs", !knobs);
                    }
                ),
            ];
            cells.push(ui.spacer());
            cells.push(ui.row({ key: "debug-bar-motion", gap: 9, align: "center" }, motion));
        }
        return ui.col(
            {
                key: "debug-bar",
                role: "group",
                label: I18n.T("providerAriaLabel"),
                w: "full",
                mt: -6,
                px: 12,
                py: 4,
                clip: true,
            },
            [ui.row({ key: "debug-bar-cells", w: "full", gap: 9, align: "center" }, cells)]
        );
    });
};

module.exports = debugBar;
