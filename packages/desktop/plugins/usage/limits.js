// The usage limits the server reports (`GET /api/experimental/usage/limits`, Desktop's
// `UsageLimits.Info`), and what the Usage dialog makes of them (`usage/limits.ts`): budgets
// ordered by what stops the member first, their notes, the callout, the action and the footer.

const limits = {};

function parseMeter(m) {
    if (!m || typeof m !== "object") {
        return null;
    }
    if (
        typeof m.percent !== "number" ||
        typeof m.limited !== "boolean" ||
        typeof m.resetsAt !== "number"
    ) {
        return null;
    }
    return {
        percent: m.percent,
        limited: m.limited,
        resetsAt: Math.floor(m.resetsAt),
    };
}

function parseStrings(v) {
    const out = [];
    if (!Array.isArray(v)) {
        return out;
    }
    for (const item of v) {
        if (typeof item === "string") {
            out.push(item);
        }
    }
    return out;
}

// Parses the `data` payload of `/api/experimental/usage/limits`; null for anything else.
limits.parseInfo = function (raw) {
    if (!raw || typeof raw !== "object") {
        return null;
    }
    const v = raw.workspace == null && raw.data && typeof raw.data === "object" ? raw.data : raw;
    const w = v.workspace;
    if (w != null && (typeof w !== "object" || typeof w.usageURL !== "string")) {
        return null;
    }
    if (!Array.isArray(v.budgets)) {
        return null;
    }

    let go = null;
    if (v.go && typeof v.go === "object") {
        const rolling = parseMeter(v.go.rolling);
        const weekly = parseMeter(v.go.weekly);
        const monthly = parseMeter(v.go.monthly);
        if (rolling && weekly && monthly) {
            go = { rolling, weekly, monthly };
        }
    }

    let free = null;
    if (
        v.free &&
        typeof v.free === "object" &&
        typeof v.free.used === "number" &&
        Number.isInteger(v.free.used) &&
        v.free.used >= 0 &&
        typeof v.free.resetsAt === "number"
    ) {
        free = { used: v.free.used, resetsAt: Math.floor(v.free.resetsAt) };
    }

    const budgets = [];
    for (const b of v.budgets) {
        if (
            b &&
            typeof b === "object" &&
            typeof b.id === "string" &&
            typeof b.limit === "number" &&
            typeof b.spent === "number" &&
            typeof b.resetsAt === "number"
        ) {
            const models = [];
            if (Array.isArray(b.models)) {
                for (const m of b.models) {
                    if (
                        m &&
                        typeof m === "object" &&
                        typeof m.providerID === "string" &&
                        typeof m.modelID === "string" &&
                        typeof m.name === "string"
                    ) {
                        models.push({
                            provider: m.providerID,
                            model: m.modelID,
                            name: m.name,
                            spent: typeof m.spent === "number" ? m.spent : null,
                        });
                    }
                }
            }
            budgets.push({
                id: b.id,
                limit: b.limit,
                spent: b.spent,
                eachMember: b.scope === "each",
                perModel: b.per === "model",
                coversAll: b.coverage === "all",
                models,
                vendors: parseStrings(b.vendors),
                inputPriceAtLeast: typeof b.inputPriceAtLeast === "number" ? b.inputPriceAtLeast : null,
                picked: b.picked === true,
                shared: b.shared === true,
                resetsAt: Math.floor(b.resetsAt),
            });
        }
    }

    return {
        workspace:
            w != null
                ? {
                      name: typeof w.name === "string" ? w.name : null,
                      usageUrl: w.usageURL,
                  }
                : null,
        go,
        budgets,
        free,
    };
};

// Whether an HTTP 2xx server response explicitly returned `null` or `{"data": null}` (signed out).
limits.isSignedOutResponse = function (res) {
    if (!res.ok) {
        return false;
    }
    const text = (res.text || "").trim();
    if (text === "null") {
        return true;
    }
    if (res.json && typeof res.json === "object" && res.json.workspace == null && res.json.data == null) {
        return /"data"\s*:\s*null/.test(text);
    }
    return false;
};

function budgetSpend(b, model) {
    let matchedModel = null;
    let matchedEntry = null;
    if (b.perModel && model != null) {
        for (const e of b.models) {
            if (e.provider === model.provider && e.model === model.model) {
                matchedModel = model;
                matchedEntry = e;
                break;
            }
        }
    }
    const spent = matchedEntry != null && matchedEntry.spent != null ? matchedEntry.spent : b.spent;
    return {
        current: matchedModel != null ? matchedModel.name : null,
        spent,
        reached: spent >= b.limit,
        left: Math.max(0, b.limit - spent),
    };
}

function budgetLabel(b) {
    const each = b.perModel;
    if (b.coversAll) {
        return { kind: "all" };
    }
    if (b.vendors.length > 0) {
        return { kind: "vendors", vendors: b.vendors, each, price: b.inputPriceAtLeast };
    }
    if (b.inputPriceAtLeast != null) {
        return { kind: "price", price: b.inputPriceAtLeast, each };
    }
    if (b.picked) {
        const names = b.models.map((m) => m.name);
        return { kind: "models", names, each };
    }
    return { kind: "each" };
}

function budgetAction(b) {
    if (!b.perModel) {
        return { kind: "other-models", vendors: b.vendors };
    }
    const room = [];
    for (let index = 0; index < b.models.length; index++) {
        const m = b.models[index];
        const left = Math.max(0, b.limit - (m.spent ?? 0));
        if (left > 0) {
            room.push({ index, name: m.name, left });
        }
    }
    room.sort((a, c) => {
        if (a.left !== c.left) {
            return c.left - a.left;
        }
        return a.index - c.index;
    });
    const top = room[0];
    return {
        kind: "other-models-each",
        vendors: b.vendors,
        limit: b.limit,
        suggestion: top ? { name: top.name, left: top.left } : null,
    };
}

// `modelUsage` (anomalyco/opencode#64409): the tightest applicable budget wins.
limits.modelLeft = function (info, provider, model, served) {
    let best = null;
    for (const b of info.budgets) {
        let spent = null;
        if (b.coversAll) {
            if (served) {
                spent = b.spent;
            }
        } else {
            for (const e of b.models) {
                if (e.provider === provider && e.model === model) {
                    spent = b.perModel ? (e.spent ?? 0) : b.spent;
                    break;
                }
            }
        }
        if (spent != null) {
            const left = Math.max(0, b.limit - spent);
            if (best == null || left < best) {
                best = left;
            }
        }
    }
    return best;
};

// `usageView`: what the dialog shows for `info`; `credits` marks a workspace out of credits.
limits.view = function (info, model, credits) {
    const ranked = [];
    for (let index = 0; index < info.budgets.length; index++) {
        const b = info.budgets[index];
        ranked.push({ index, budget: b, spend: budgetSpend(b, model) });
    }
    // Stable ascending sort by remaining budget (`total_cmp` in Rust).
    ranked.sort((a, b) => {
        if (a.spend.left !== b.spend.left) {
            return a.spend.left - b.spend.left;
        }
        return a.index - b.index;
    });

    let blocking = null;
    let anyReached = false;
    let reachedModels = null;
    for (const entry of ranked) {
        if (entry.spend.reached) {
            anyReached = true;
            if (blocking == null && entry.budget.coversAll) {
                blocking = entry.budget;
            }
            if (reachedModels == null && !entry.budget.coversAll) {
                reachedModels = entry.budget;
            }
        }
    }

    let callout = null;
    if (credits) {
        callout = { kind: "credits" };
    } else if (blocking != null) {
        if (blocking.shared) {
            callout = { kind: "workspace", resetsAt: blocking.resetsAt };
        } else {
            callout = { kind: "personal", resetsAt: blocking.resetsAt };
        }
    }

    let resetsAt = 0;
    for (let i = 0; i < info.budgets.length; i++) {
        const b = info.budgets[i];
        if (i === 0 || b.resetsAt < resetsAt) {
            resetsAt = b.resetsAt;
        }
    }

    const count = ranked.length;
    const rows = [];
    for (let idx = 0; idx < ranked.length; idx++) {
        const entry = ranked[idx];
        const b = entry.budget;
        const s = entry.spend;
        const notes = [];
        if (idx === 0 && callout == null && !anyReached && count > 1) {
            notes.push({ kind: "runs-out-first" });
        }
        if (s.reached && b.coversAll) {
            notes.push({ kind: "includes-web-search" });
        }
        // A budget per model names the model it paused instead.
        if (s.reached && !b.coversAll && !b.perModel) {
            notes.push({ kind: "paused" });
        }
        if (!s.reached && blocking != null) {
            notes.push({ kind: "paused-by", shared: blocking.shared });
        }
        if (s.current != null) {
            notes.push({ kind: "current-model", name: s.current });
        }
        const sharing = b.eachMember ? "you" : b.shared ? "everyone" : "group";
        rows.push({
            label: budgetLabel(b),
            limit: b.limit,
            perModel: b.perModel,
            sharing,
            notes,
            reached: s.reached,
            spent: s.spent,
            left: s.left,
            fill: b.limit > 0 ? Math.min(1, s.spent / b.limit) : 1,
        });
    }

    const goRows = info.go != null ? limits.goRows(info.go) : null;

    let footer;
    if (info.workspace == null) {
        footer = info.free != null ? { kind: "free-reset", at: info.free.resetsAt } : { kind: "none" };
    } else if (info.budgets.length === 0) {
        footer = { kind: "credits-only" };
    } else if (credits) {
        footer = { kind: "budgets-reset", at: resetsAt };
    } else {
        footer = { kind: "resets", at: resetsAt };
    }

    return {
        workspace: info.workspace ? info.workspace.name : null,
        detailsUrl: info.workspace ? info.workspace.usageUrl : null,
        free: info.free,
        callout,
        go: goRows,
        budgets: rows,
        dimmed: callout != null,
        action: callout == null && reachedModels != null ? budgetAction(reachedModels) : null,
        footer,
    };
};

// `goRows` (`packages/app/src/usage/limits.ts`, `opencode#66849`): shortest window first.
limits.goRows = function (go) {
    return [
        { window: "rolling", meter: go.rolling },
        { window: "weekly", meter: go.weekly },
        { window: "monthly", meter: go.monthly },
    ];
};

// `goMeter` (`packages/app/src/usage/limits.ts`, `opencode#66849`): highest window percent, or
// the latest reset among rate-limited windows.
limits.goMeter = function (go) {
    const rows = limits.goRows(go);
    let latestReset = null;
    let maxPercent = 0;
    for (const row of rows) {
        if (row.meter.limited) {
            if (latestReset == null || row.meter.resetsAt > latestReset) {
                latestReset = row.meter.resetsAt;
            }
        }
        if (row.meter.percent > maxPercent) {
            maxPercent = row.meter.percent;
        }
    }
    if (latestReset != null) {
        return { kind: "limited", resetsAt: latestReset };
    }
    return { kind: "used", percent: maxPercent };
};

// `format.money` (`packages/app/src/usage/format.ts`, `opencode#66845`): US dollars in the
// locale's currency pattern, cents always or (`auto`) only off a whole amount; a sliver
// below a cent reads `<$0.01` rather than `$0.00`.
limits.money = function (I18n, value, auto) {
    if (value > 0 && value < 0.01) {
        return (
            "<" +
            I18n.Number(0.01, { style: "currency", currency: "USD", maxFraction: 2, localePattern: true })
        );
    }
    const whole = auto && value % 1 === 0;
    return I18n.Number(value, {
        style: "currency",
        currency: "USD",
        maxFraction: whole ? 0 : 2,
        localePattern: true,
    });
};

module.exports = limits;
