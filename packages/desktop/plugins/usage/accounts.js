// The same amounts drive the provider header and its rows in View usage.
const limits = require("./limits");

function amount(I18n, a) {
    if (a.kind === "percent") {
        return { percent: a.percent, label: I18n.T("usage.go.used", { percent: Math.round(a.percent) }) };
    }
    const money = a.kind === "money";
    const used = money ? a.spent : a.used;
    const format = (n) => money ? limits.money(I18n, n, true) : `${I18n.Number(n)} ${a.unit}`;
    if (a.limit == null) {
        return { percent: null, label: format(used) };
    }
    return {
        percent: a.limit > 0 ? Math.min(100, 100 * used / a.limit) : 100,
        label: I18n.T("usage.budget.spentOf", { spent: format(used), limit: format(a.limit) }),
    };
}

function meters(I18n, accounts) {
    const best = new Map();
    for (const account of accounts) {
        for (const limit of account.limits) {
            // A cap on one model must never mark the whole provider as blocked.
            if (limit.models != null) continue;
            const value = amount(I18n, limit.amount);
            if (value.percent == null) continue;
            for (const providerId of limit.providers || account.providers) {
                const prev = best.get(providerId);
                if (prev && (prev.critical !== limit.limited ? prev.critical : prev.percent >= value.percent)) continue;
                best.set(providerId, {
                    providerId,
                    label: `${limit.name} · ${value.label}`,
                    critical: limit.limited,
                    percent: value.percent,
                });
            }
        }
    }
    return Array.from(best.values());
}

module.exports = { amount, meters };