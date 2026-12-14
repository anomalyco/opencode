// The Usage dialog view (`usage/dialog.tsx`, `usage/dialog.css`): Usage header, OpenCode Go
// windows and Console budgets in bordered panels with spend and track bars, danger callout when
// paid models are paused, model-switch action row, and footer with reset time and View details.

const ui = require("@opencode/ui");
const limits = require("./limits");

const accounts = require("./accounts");
const view = {};

// Typography matching Desktop's `usage/dialog.css`.
const LINE = Object.freeze({
    size: 13,
    weight: "regular",
    lineHeight: 16,
    tracking: -0.04,
});

const LINE_MED = Object.freeze({
    size: 13,
    weight: "medium",
    lineHeight: 16,
    tracking: -0.04,
});

const BODY = Object.freeze({
    size: 13,
    weight: "regular",
    lineHeight: 20,
    tracking: -0.04,
});

const BODY_MED = Object.freeze({
    size: 13,
    weight: "medium",
    lineHeight: 20,
    tracking: -0.04,
});

const BADGE_TEXT = Object.freeze({
    size: 11,
    weight: "medium",
    lineHeight: 12,
    tracking: 0.05,
    color: "text-muted",
});

const DOT_BOX = Object.freeze({ w: 3, h: 3, center: true });
const DOT = Object.freeze({ w: 1.125, h: 1.125, radius: 0.5625, fill: "icon-weak" });
const DIVIDER = Object.freeze({ w: "full", h: 0.5, fill: "border-base" });
const ITEM = Object.freeze({ w: "full", gap: 16, px: 16 });
const TRACK = Object.freeze({ w: "full", h: 8, radius: 2, fill: "surface-3", clip: true });

const money = limits.money;
view.money = money;

// `format.time`: `Nov 1 at 12:00 AM (GMT-7)`.
function formatTime(I18n, at) {
    return I18n.T("usage.time", {
        date: I18n.Date(at, "monthDay"),
        time: I18n.Date(at, "time"),
        zone: I18n.Date(at, "timeZone"),
    });
}

// `duration`: what's left until `untilMs`, at least a minute.
function formatDuration(I18n, untilMs, nowMs) {
    const minutes = Math.max(1, Math.floor((untilMs - nowMs) / 60000));
    if (minutes >= 1440) {
        return I18n.T("usage.duration.days", {
            days: Math.floor(minutes / 1440),
            hours: Math.floor((minutes % 1440) / 60),
        });
    }
    if (minutes >= 60) {
        return I18n.T("usage.duration.hours", {
            hours: Math.floor(minutes / 60),
            minutes: minutes % 60,
        });
    }
    return I18n.T("usage.duration.minutes", { minutes });
}

function roundInt(n) {
    if (n >= 0) {
        return Math.floor(n + 0.5);
    }
    return Math.ceil(n - 0.5);
}

function line(dir, words, style, color, extra) {
    const props = {
        ...style,
        ...(extra || {}),
        color,
        dir,
        truncate: true,
        shrink: true,
        minW: 0,
    };
    return ui.text(words, props);
}

// `Panel`: 8 pt corners, a 0.5 `border-base` edge on `bg-base`, 16 above and below.
function panel(gap, children) {
    return ui.frame(
        {
            w: "full",
            py: 16,
            gap,
            radius: 8,
            fill: "bg-base",
            border: "border-base",
            borderWidth: 0.5,
        },
        children
    );
}

function message(dir, title, body) {
    return panel(8, [
        ui.col({ w: "full", px: 16, gap: 4 }, [
            line(dir, title, LINE_MED, "text-chrome"),
            ui.text(body, { ...BODY, color: "text-muted", dir, wrap: true, w: "full" }),
        ]),
    ]);
}

// `Spend`: the status, a 1.125 pt dot, then the detail.
function spend(dir, status, detail, isReached) {
    const ink = isReached ? "status-danger-strong" : "text-chrome";
    return ui.row({ gap: 6, align: "center" }, [
        ui.text(status, {
            ...LINE_MED,
            tabular: true,
            truncate: true,
            shrink: true,
            minW: 0,
            color: ink,
            dir,
        }),
        ui.box(DOT_BOX, [ui.box(DOT)]),
        line(dir, detail, LINE, "text-muted"),
    ]);
}

// `Track`: an 8 pt bar on `surface-3`, filled to `fill` in `surface-inverse`, or the reached red.
function track(fill, isReached) {
    const f = Math.min(Math.max(fill, 0), 1);
    const ink = isReached ? "status-danger-strong" : "surface-inverse";
    return ui.row(TRACK, [
        ui.box({ h: 8, grow: f, fill: ink }),
        ui.spacer({ grow: 1 - f }),
    ]);
}

// `Section`: its muted label (and the workspace's badge) over its panel, 12 apart.
function section(dir, labelText, badge, dimmed, bodyNode) {
    const headChildren = [line(dir, labelText, LINE, "text-muted")];
    if (badge != null) {
        headChildren.push(
            ui.row({ h: 16, px: 4, radius: 2, align: "center", fill: "surface-3" }, [
                ui.text(badge, { ...BADGE_TEXT, dir }),
            ])
        );
    }
    const head = ui.row({ w: "full", gap: 8, pl: 16, pr: 20, align: "center" }, headChildren);
    return ui.col({ w: "full", gap: 12, opacity: dimmed ? 0.6 : null }, [
        head,
        ui.col({ w: "full", px: 12 }, [bodyNode]),
    ]);
}

function budgetLabelText(I18n, l) {
    if (l.kind === "all") {
        return I18n.T("usage.budget.all");
    } else if (l.kind === "each") {
        return I18n.T("usage.budget.each");
    } else if (l.kind === "vendors") {
        const vendors = I18n.List(l.vendors);
        if (l.price != null) {
            const price = money(I18n, l.price, true);
            return I18n.T(l.each ? "usage.budget.vendorsPriceEach" : "usage.budget.vendorsPrice", {
                vendors,
                price,
            });
        }
        return I18n.T(l.each ? "usage.budget.vendorsEach" : "usage.budget.vendors", {
            vendors,
        });
    } else if (l.kind === "price") {
        const price = money(I18n, l.price, true);
        return I18n.T(l.each ? "usage.budget.priceEach" : "usage.budget.price", { price });
    } else {
        const models =
            l.names.length > 2
                ? I18n.T("usage.budget.modelsMore", {
                      count: l.names.length - 2,
                      first: l.names[0],
                      second: l.names[1],
                  })
                : I18n.List(l.names);
        return l.each ? I18n.T("usage.budget.modelsEach", { models }) : models;
    }
}

function noteText(I18n, n, r) {
    if (n.kind === "runs-out-first") {
        return I18n.T("usage.note.runsOutFirst");
    } else if (n.kind === "paused") {
        return I18n.T("usage.note.paused", { label: budgetLabelText(I18n, r.label) });
    } else if (n.kind === "includes-web-search") {
        return I18n.T("usage.note.webSearch");
    } else if (n.kind === "paused-by") {
        return I18n.T(n.shared ? "usage.note.pausedByWorkspace" : "usage.note.pausedByBudget");
    } else {
        return I18n.T("usage.note.currentModel", { model: n.name });
    }
}

function scopeText(I18n, r, workspace) {
    const limit = money(I18n, r.limit, true);
    let key;
    if (r.sharing === "you") {
        key = r.perModel ? "usage.budget.youEach" : "usage.budget.you";
    } else if (r.sharing === "everyone") {
        key = r.perModel ? "usage.budget.everyoneEach" : "usage.budget.everyone";
    } else {
        key = r.perModel ? "usage.budget.groupEach" : "usage.budget.group";
    }
    const parts = [I18n.T(key, { limit, workspace })];
    for (const n of r.notes) {
        parts.push(noteText(I18n, n, r));
    }
    return parts.join(" \u00b7 ");
}

function budgetRow(I18n, dir, r, workspace) {
    let status;
    let detail;
    if (r.reached) {
        status = I18n.T("usage.budget.reached");
        detail = I18n.T("usage.budget.spentOf", {
            spent: money(I18n, r.spent, false),
            limit: money(I18n, r.limit, true),
        });
    } else {
        status = I18n.T("usage.budget.left", { amount: money(I18n, r.left, false) });
        detail = I18n.T("usage.budget.of", { limit: money(I18n, r.limit, true) });
    }
    return ui.col(ITEM, [
        ui.row({ w: "full", align: "start" }, [
            ui.col({ grow: 1, shrink: true, minW: 0, gap: 2 }, [
                line(dir, budgetLabelText(I18n, r.label), LINE_MED, "text-chrome"),
                ui.text(scopeText(I18n, r, workspace), {
                    ...LINE,
                    color: "text-muted",
                    dir,
                    wrap: true,
                    w: "full",
                }),
            ]),
            spend(dir, status, detail, r.reached),
        ]),
        track(r.fill, r.reached),
    ]);
}

function calloutNode(I18n, dir, c, workspace) {
    let title;
    let body;
    if (c.kind === "credits") {
        title = I18n.T("usage.callout.credits.title", { workspace });
        body = I18n.T("usage.callout.credits.body");
    } else if (c.kind === "workspace") {
        title = I18n.T("usage.callout.workspace.title");
        body = I18n.T("usage.callout.workspace.body", { workspace, time: formatTime(I18n, c.resetsAt) });
    } else {
        title = I18n.T("usage.callout.personal.title");
        body = I18n.T("usage.callout.personal.body", { workspace, time: formatTime(I18n, c.resetsAt) });
    }
    return ui.row({ key: "usage-callout", w: "full", px: 16, gap: 2, align: "stretch" }, [
        ui.box({ w: 2, fill: "status-danger" }),
        ui.col(
            {
                grow: 1,
                shrink: true,
                minW: 0,
                gap: 6,
                pad: 12,
                corners: [0, 6, 6, 0],
                fill: "status-danger-bg",
            },
            [
                line(dir, title, LINE_MED, "status-danger-strong"),
                ui.text(body, { ...BODY, color: "status-danger-strong", dir, wrap: true, w: "full" }),
            ]
        ),
    ]);
}

function actionRow(I18n, dir, a, onSwitch) {
    let title;
    let body;
    if (a.kind === "other-models") {
        title = I18n.T("usage.action.otherModels.title");
        body =
            a.vendors.length === 0
                ? I18n.T("usage.action.otherModels.body")
                : I18n.T("usage.action.otherModels.vendors", { vendors: I18n.List(a.vendors) });
    } else {
        const limit = money(I18n, a.limit, true);
        title =
            a.vendors.length === 0
                ? I18n.T("usage.action.each.title")
                : I18n.T("usage.action.each.titleVendors", { vendors: I18n.List(a.vendors) });
        if (a.suggestion != null) {
            body = I18n.T("usage.action.each.suggestion", {
                limit,
                model: a.suggestion.name,
                left: money(I18n, a.suggestion.left, false),
            });
        } else {
            body = I18n.T("usage.action.each.body", { limit });
        }
    }
    return ui.row({ key: "usage-action", w: "full", px: 16, gap: 16, align: "center" }, [
        ui.col({ grow: 1, shrink: true, minW: 0, gap: 4 }, [
            line(dir, title, LINE_MED, "text-chrome"),
            ui.text(body, { ...BODY, color: "text-muted", dir, wrap: true, w: "full" }),
        ]),
        ui.button({
            key: "usage-switch",
            text: I18n.T("usage.action.switch"),
            variant: "neutral",
            size: "normal",
            onPress: onSwitch,
        }),
    ]);
}

function footerRow(I18n, dir, v, onDetails) {
    let words;
    if (v.footer.kind === "credits-only") {
        const workspace = v.workspace || I18n.T("usage.workspace.fallback");
        words = I18n.T("usage.footer.creditsOnly", { workspace });
    } else if (v.footer.kind === "budgets-reset") {
        words = I18n.T("usage.footer.budgetsReset", { time: formatTime(I18n, v.footer.at) });
    } else {
        words = I18n.T("usage.footer.resets", { time: formatTime(I18n, v.footer.at) });
    }
    const detailsLabel = I18n.T("usage.footer.details");
    return ui.row({ key: "usage-footer", w: "full", pad: 16, gap: 8, align: "center" }, [
        ui.row({ grow: 1, shrink: true, minW: 0, h: 28, align: "center" }, [
            line(dir, words, LINE, "text-faint"),
        ]),
        ui.row(
            {
                key: "usage-details",
                role: "button",
                label: detailsLabel,
                h: 28,
                px: 11,
                radius: 6,
                center: true,
                hover: "surface-hover",
                press: "surface-press",
                onPress: onDetails,
            },
            [ui.text(detailsLabel, { ...BODY_MED, color: "text-muted", dir })]
        ),
    ]);
}

function contentNode(I18n, dir, v, nowMs, onSwitch) {
    const workspace = v.workspace || I18n.T("usage.workspace.fallback");
    const children = [];

    if (v.callout != null) {
        children.push(calloutNode(I18n, dir, v.callout, workspace));
    }

    if (v.go != null) {
        const goChildren = [];
        for (let k = 0; k < v.go.length; k++) {
            const g = v.go[k];
            if (k > 0) {
                goChildren.push(ui.box(DIVIDER));
            }
            const status = I18n.T("usage.go.used", { percent: roundInt(g.meter.percent) });
            const resets = I18n.T("usage.go.resetsIn", {
                duration: formatDuration(I18n, g.meter.resetsAt, nowMs),
            });
            const title =
                g.window === "rolling"
                    ? I18n.T("usage.go.rolling")
                    : g.window === "weekly"
                      ? I18n.T("usage.go.weekly")
                      : I18n.T("usage.go.monthly");
            goChildren.push(
                ui.col(ITEM, [
                    ui.row({ w: "full", align: "center" }, [
                        line(dir, title, LINE_MED, "text-chrome", { grow: 1 }),
                        spend(dir, status, resets, g.meter.limited),
                    ]),
                    track(g.meter.percent / 100, g.meter.limited),
                ])
            );
        }
        children.push(section(dir, I18n.T("usage.section.go"), null, false, panel(16, goChildren)));
    }

    let budgetsNode;
    if (v.budgets.length === 0) {
        budgetsNode = message(
            dir,
            I18n.T("usage.empty.title"),
            I18n.T("usage.empty.body", { workspace })
        );
    } else {
        const budgetChildren = [];
        for (let k = 0; k < v.budgets.length; k++) {
            const r = v.budgets[k];
            if (k > 0) {
                budgetChildren.push(ui.box(DIVIDER));
            }
            budgetChildren.push(budgetRow(I18n, dir, r, workspace));
        }
        if (v.action != null) {
            budgetChildren.push(actionRow(I18n, dir, v.action, onSwitch));
        }
        budgetsNode = panel(16, budgetChildren);
    }
    children.push(section(dir, I18n.T("usage.section.console"), v.workspace, v.dimmed, budgetsNode));

    return ui.col({ key: "usage-content", w: "full", gap: 16 }, children);
}

function accountNode(I18n, dir, account) {
    const children = [];
    if (account.balance != null) {
        children.push(line(dir, I18n.T("usage.budget.left", {
            amount: money(I18n, account.balance, false),
        }), LINE_MED, "text-chrome", { px: 16 }));
    }
    for (const limit of account.limits) {
        if (children.length) children.push(ui.box(DIVIDER));
        const value = accounts.amount(I18n, limit.amount);
        const detail = [];
        if (limit.resetsAt != null) {
            detail.push(I18n.T("usage.footer.resets", { time: formatTime(I18n, limit.resetsAt) }));
        }
        if (limit.sharedWith) detail.push(limit.sharedWith);
        if (limit.setBy) detail.push(limit.setBy);
        const parts = [
            ui.row({ w: "full", align: "center", gap: 8 }, [
                line(dir, limit.name, LINE_MED, "text-chrome", { grow: 1 }),
                line(dir, value.label, LINE_MED, limit.limited ? "status-danger-strong" : "text-chrome"),
            ]),
        ];
        if (value.percent != null) parts.push(track(value.percent / 100, limit.limited));
        if (detail.length) parts.push(line(dir, detail.join(" · "), LINE, "text-muted"));
        children.push(ui.col({ w: "full", gap: 8, px: 16 }, parts));
    }
    return section(dir, account.name, account.label, false, panel(12, children));
}

function fallbackNode(I18n, dir, load, onRetry) {
    if (load.status === "signed-out") {
        return ui.col({ key: "usage-state", w: "full", px: 12, pb: 12 }, [
            message(dir, I18n.T("usage.signedOut.title"), I18n.T("usage.signedOut.body")),
        ]);
    }
    let inner;
    if (load.status === "failed") {
        inner = ui.col({ gap: 12, align: "center" }, [
            ui.text(I18n.T("usage.error"), { ...LINE, color: "text-muted", dir }),
            ui.button({
                key: "usage-retry",
                text: I18n.T("usage.retry"),
                variant: "neutral",
                size: "normal",
                onPress: onRetry,
            }),
        ]);
    } else {
        inner = ui.col({}, [ui.loader({})]);
    }
    return ui.row({ key: "usage-state", w: "full", minH: 120, px: 16, pb: 16, center: true }, [inner]);
}

view.render = function (I18n, load, model, credits, nowMs, callbacks) {
    const dir = I18n.Direction();
    let body;
    let foot = null;
    if (load.status === "ready" || load.status === "refreshing") {
        const sections = [];
        const serves = (account) => model != null && account.providers.includes(model.provider);
        const providers = (load.info.accounts || []).slice().sort((a, b) => Number(serves(b)) - Number(serves(a)));
        for (const account of providers) sections.push(accountNode(I18n, dir, account));
        if (load.info.workspace) {
            const v = limits.view(load.info, model, credits);
            const consoleUsage = contentNode(I18n, dir, v, nowMs, callbacks.onSwitch);
            if (providers.length && serves(providers[0])) sections.push(consoleUsage);
            else sections.unshift(consoleUsage);
            foot = footerRow(I18n, dir, v, callbacks.onDetails);
        }
        body = ui.col({ w: "full", gap: 16, pb: foot ? 0 : 12 }, sections);
    } else {
        body = fallbackNode(I18n, dir, load, callbacks.onRetry);
    }

    return ui.col({ w: "full" }, [
        ui.dialogHeader({
            title: I18n.T("usage.title"),
            closeLabel: I18n.T("ui.common.close"),
            wrapTitle: false,
        }),
        ui.col({ key: "usage-body", w: "full", gap: 16 }, [body]),
        foot,
    ]);
};

module.exports = view;
