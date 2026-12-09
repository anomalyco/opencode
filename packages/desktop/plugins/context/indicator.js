// `SessionContextUsage` (indicator.tsx): the session header's button (its context ring, its token
// count and, when anything costs, its spend), which opens the Context tab; in a narrow header
// only the ring, which opens the usage menu; and the ring that leads the tab's title.

const ui = require("@opencode/ui");

const indicator = {};

indicator.usage = function (env, s) {
    const u = s.usage;
    const total = u ? u.input + u.output + u.reasoning + u.cacheRead + u.cacheWrite : 0;
    let percent = null;
    if (u && s.usageProviderId && s.usageModelId) {
        const limit = env.Models.Get(s.usageProviderId, s.usageModelId).contextLimit;
        if (limit != null && limit > 0) {
            percent = Math.round((total / limit) * 100);
        }
    }
    // Spend anywhere in the family shows the cost, even on a free model; an unknown model too,
    // except OpenCode Go at zero spend (`indicator.tsx`).
    let provider = s.providerId;
    let model = s.modelId;
    if (model == null || model === "") {
        provider = s.usageProviderId;
        model = s.usageModelId;
    }
    let showCost = s.cost > 0;
    if (!showCost) {
        if (provider === "opencode-go") {
            showCost = false;
        } else if (model == null || model === "") {
            showCost = true;
        } else {
            const info = env.Models.Get(provider || "", model);
            showCost = info.modelName == null || info.paid === true;
        }
    }
    return { total, percent, cost: s.cost, showCost };
};

// The ring at `percent`: Desktop's ProgressCircle, the header's look or the tab's.
function ring(percent, indicatorLook) {
    if (indicatorLook) {
        return ui.progressCircle({
            appearance: "indicator",
            size: 16,
            strokeWidth: 2,
            percentage: percent,
            overlay: "surface-press",
        });
    }
    return ui.progressCircle({ appearance: "compact", size: 16, percentage: percent });
}

function themeKey(env) {
    return `${env.Theme.Current().id}:${env.Theme.IsDark()}`;
}

// The `session.header` slot: the usage button, or in a narrow header the ring alone.
indicator.header = function (env, view, props) {
    const sid = props.sessionId || "";
    const session = env.Sessions.Get(sid);
    if (session == null || session.id === "") {
        return null;
    }
    const usage = indicator.usage(env, session);
    const open = env.Popover.IsOpen("usage");
    const compact = props.compact === true;
    // ⌘⇧K › Composer chrome › Ring and cost: dot (today), airy, hairline, wide or pill.
    const spacing = env.Diagnostics.Get("chrome.usage") || "dot";
    const version = `${usage.total}:${usage.percent}:${usage.cost}:${usage.showCost}:${compact}:${open}:${spacing}:${themeKey(env)}`;
    return view.Memo(`header-${sid}`, version, () => {
        function button(label, children, onPress, pressed, spaced) {
            return ui.row(
                {
                    key: "context-usage",
                    role: "button",
                    h: 28,
                    px: 6,
                    // The tuned spacings set each gap themselves; wide breathes 6 past the button.
                    gap: spaced ? 0 : 8,
                    mr: spaced === "wide" ? 6 : 0,
                    align: "center",
                    radius: 6,
                    hover: "surface-hover",
                    press: "surface-press",
                    hoverTransition: "instant",
                    fill: pressed ? "surface-press" : null,
                    label,
                    help: label,
                    onPress,
                },
                children
            );
        }
        const circle = ring(usage.percent ?? 0, false);
        if (compact) {
            const label = env.I18n.T("usage.view");
            // The memo keys its root, so the button's own key sits a level down.
            return ui.row({}, [
                button(
                    label,
                    [circle],
                    () => {
                        env.Popover.Toggle({
                            id: "usage",
                            anchorKey: "context-usage",
                            side: "bottom",
                            align: "end",
                            gap: 4,
                        });
                    },
                    open
                ),
            ]);
        }
        function figure(key, words, value, extra) {
            return ui.metric(
                Object.assign(
                    {
                        key,
                        value,
                        text: words,
                        // The count sits in a `button-v2`, which sets figures at one width (`button.css:21`).
                        tabular: true,
                        size: 13,
                        weight: "regular",
                        lineHeight: 20,
                        tracking: -0.04,
                        color: "text-faint",
                    },
                    extra || {}
                )
            );
        }
        const tokens = env.I18n.Number(usage.total, { notation: "compact" });
        const cost = env.I18n.Number(usage.cost, { style: "currency" });
        const label = env.I18n.T("usage.toggle");
        const toggle = () => {
            env.Layout.TogglePanel("main");
        };
        const tuned = spacing !== "dot";
        // Tuned spacings set the count in `text-muted`, 5 after the ring (6 when wide).
        const children = [
            circle,
            figure(
                `ctx-${sid}`,
                tokens,
                usage.total,
                tuned ? { color: "text-muted", ml: spacing === "wide" ? 6 : 5 } : null
            ),
        ];
        if (usage.showCost) {
            const money = (extra) => figure(`cost-${sid}`, cost, Math.round(usage.cost * 100), extra);
            if (!tuned) {
                children.push(
                    ui.box({ w: 6, center: true }, [
                        ui.text("\u00b7", {
                            size: 13,
                            weight: "regular",
                            lineHeight: 20,
                            tracking: -0.04,
                            color: "text-faint",
                        }),
                    ]),
                    money()
                );
            } else if (spacing === "airy") {
                children.push(money({ ml: 10 }));
            } else if (spacing === "wide") {
                children.push(money({ ml: 12 }));
            } else if (spacing === "hairline") {
                children.push(ui.box({ w: 1, h: 12, mx: 8, fill: "border-base" }, []), money());
            } else {
                children.push(
                    ui.row(
                        {
                            h: 18,
                            px: 6,
                            ml: 8,
                            radius: 5,
                            fill: "surface-2",
                            border: "border-weak",
                            borderWidth: 0.5,
                            align: "center",
                        },
                        [money({ size: 12, lineHeight: 16, tracking: -0.02 })]
                    )
                );
            }
        }
        return ui.row({}, [button(label, children, toggle, false, tuned ? spacing : null)]);
    });
};

// The narrow header's usage menu: tokens, cost, context share, then View context usage.
indicator.menu = function (env, view, _props) {
    const session = env.Sessions.Routed();
    if (session == null) {
        return null;
    }
    const usage = indicator.usage(env, session);
    const font = { size: 13, weight: "regular", lineHeight: 16, tracking: -0.04 };
    function line(name, value) {
        return ui.row({ h: 28, px: 12, gap: 16, align: "center" }, [
            ui.text(name, {
                size: font.size,
                weight: font.weight,
                lineHeight: font.lineHeight,
                tracking: font.tracking,
                color: "text-muted",
                shrink: true,
            }),
            ui.spacer(),
            ui.text(value, {
                size: font.size,
                weight: font.weight,
                lineHeight: font.lineHeight,
                tracking: font.tracking,
                tabular: true,
                truncate: true,
                color: "text-chrome",
            }),
        ]);
    }
    const rows = [line(env.I18n.T("usage.tokens"), env.I18n.Number(usage.total))];
    if (usage.showCost) {
        rows.push(line(env.I18n.T("usage.cost"), env.I18n.Number(usage.cost, { style: "currency" })));
    }
    rows.push(line(env.I18n.T("usage.usage"), `${usage.percent ?? 0}%`));
    rows.push(ui.box({ w: "full", py: 2 }, [ui.box({ w: "full", h: 1, fill: "border-weak" })]));
    rows.push(
        ui.row(
            {
                key: "context-usage-view",
                role: "button",
                h: 28,
                pl: 12,
                pr: 6,
                align: "center",
                radius: 4,
                hover: "surface-hover",
                hoverTransition: "instant",
                onPress: () => {
                    env.Popover.Close();
                    env.Layout.OpenPanel("main");
                },
            },
            [
                ui.text(env.I18n.T("usage.view"), {
                    size: font.size,
                    weight: font.weight,
                    lineHeight: font.lineHeight,
                    tracking: font.tracking,
                    color: "text-chrome",
                }),
            ]
        )
    );
    return ui.col(
        {
            key: "context-usage-menu",
            role: "list",
            label: env.I18n.T("usage.view"),
            w: 200,
            pad: 2,
            radius: 6,
            fill: "surface-1",
            shadow: "floating",
        },
        rows
    );
};

// The Context tab's label: the ring in its indicator look, 8 from the title, which keeps the
// trigger's muted ink (`packages/gui-plugins/src/context/renderer.tsx:22-26`; `truncate` +
// `minW = 0` so the title shortens with an ellipsis in a narrow tab rather than overlapping
// the close button).
indicator.label = function (env, view, props) {
    const session = env.Sessions.Get(props.sessionId);
    const percent = session ? (indicator.usage(env, session).percent ?? 0) : 0;
    return view.Memo("tab-label", `${percent}:${themeKey(env)}`, () => {
        return ui.row({ shrink: true, minW: 0, gap: 8, align: "center" }, [
            ring(percent, true),
            ui.text(env.I18n.T("tab.title"), {
                size: 13,
                weight: "regular",
                lineHeight: 16,
                tracking: -0.04,
                tabular: true,
                color: "text-muted",
                truncate: true,
                shrink: true,
                minW: 0,
            }),
        ]);
    });
};

module.exports = indicator;
