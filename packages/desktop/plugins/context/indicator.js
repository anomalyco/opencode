// `SessionContextUsage` (indicator.tsx): the narrow header's usage popover menu and the ring
// that leads the Context tab's title. The session header button itself is rendered natively by
// the desktop shell and wakes this plugin on click.

const ui = require("@opencode/ui");

const indicator = {};

function usageStats(env, s, unmeasured) {
    const u = s.usage;
    const total = u ? u.input + u.output + u.reasoning + u.cacheRead + u.cacheWrite : unmeasured ? null : 0;
    let percent = null;
    let modelInfo = null;
    if (u && s.usageProviderId && s.usageModelId) {
        modelInfo = env.Models.Get(s.usageProviderId, s.usageModelId);
        const limit = modelInfo.contextLimit;
        if (limit != null && limit > 0) {
            percent = Math.round((total / limit) * 100);
        }
    }
    return { total, percent, modelInfo };
}

indicator.usage = function (env, s, unmeasured) {
    const stats = usageStats(env, s, unmeasured);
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
            const resolvedProvider = provider || "";
            const info =
                stats.modelInfo !== null && resolvedProvider === s.usageProviderId && model === s.usageModelId
                    ? stats.modelInfo
                    : env.Models.Get(resolvedProvider, model);
            showCost = info.modelName == null || info.paid === true;
        }
    }
    return { total: stats.total, percent: stats.percent, cost: s.cost, showCost };
};

// The Context tab label's ring at `percent`: Desktop's ProgressCircle in its indicator look.
function ring(percent) {
    return ui.progressCircle({
        appearance: "indicator",
        size: 16,
        strokeWidth: 2,
        percentage: percent,
        overlay: "surface-press",
    });
}

function themeKey(env) {
    const theme = env.Theme.Current();
    return `${theme.id}:${theme.scheme}`;
}

// The narrow header's usage menu: tokens, cost, context share, then View context usage.
indicator.menu = function (env, view, props) {
    const session = env.Sessions.Routed();
    if (session == null) {
        return null;
    }
    const unmeasured = props != null && props.data != null && props.data.unmeasured === true;
    const usage = indicator.usage(env, session, unmeasured);
    const font = { size: 13, weight: "regular", lineHeight: 16, tracking: -0.04 };
    function line(name, value) {
        return ui.row({ w: "full", h: 28, px: 12, gap: 16, align: "center", justify: "between" }, [
            ui.text(name, {
                size: font.size,
                weight: font.weight,
                lineHeight: font.lineHeight,
                tracking: font.tracking,
                color: "text-muted",
                truncate: true,
                shrink: true,
                minW: 0,
            }),
            ui.text(value, {
                size: font.size,
                weight: font.weight,
                lineHeight: font.lineHeight,
                tracking: font.tracking,
                tabular: true,
                noWrap: true,
                shrink: false,
                color: "text-chrome",
            }),
        ]);
    }
    const rows = [line(env.I18n.T("usage.tokens"), usage.total != null ? env.I18n.Number(usage.total) : "\u2014")];
    if (usage.showCost) {
        rows.push(line(env.I18n.T("usage.cost"), env.I18n.Number(usage.cost, { style: "currency" })));
    }
    rows.push(line(env.I18n.T("usage.usage"), usage.total != null ? `${usage.percent ?? 0}%` : "\u2014"));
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
    const session = props.sessionId ? env.Sessions.Get(props.sessionId) : null;
    const percent = session ? (usageStats(env, session, false).percent ?? 0) : 0;
    const localeId = env.I18n.Locale().id;
    return view.Memo("tab-label", `${percent}:${themeKey(env)}:${localeId}`, () => {
        return ui.row({ shrink: true, minW: 0, gap: 8, align: "center" }, [
            ring(percent),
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
