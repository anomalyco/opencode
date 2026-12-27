// Session details' Automations list: the automations the routed session made or prompts, soonest
// first, each opening the Automations page on it, then All automations. Read from the server's
// `/api/experimental/automation` when the card opens, like the other lists.

const ui = require("@opencode/ui");

const automations = {};

const PATH = "/api/experimental/automation";
const RANK = { active: 0, paused: 1, done: 2 };
const FONT = Object.freeze({ size: 13, weight: "regular", lineHeight: 16 });
const NAME = Object.freeze({ ...FONT, color: "text-chrome", truncate: true, grow: 1, shrink: true, minW: 0, dir: "auto" });
const NOTE = Object.freeze({ ...FONT, color: "text-faint", noWrap: true, ml: 8 });
const ICON = Object.freeze({ size: 16, color: "icon-weak" });
const ROW = Object.freeze({
    role: "button",
    w: "full",
    minH: 28,
    pl: 12,
    pr: 12,
    py: 4,
    gap: 8,
    align: "center",
    radius: 4,
    hover: "surface-hover",
    hoverTransition: "instant",
});
const LIST = Object.freeze({ w: "full", px: 2, shrink: true, minH: 0, scrollY: true });
const PANE = Object.freeze({ role: "group", w: "full", maxH: 480 });
const RULE = Object.freeze({ w: "full", mx: -2, my: 2 });
const RULE_LINE = Object.freeze({ w: "full", h: 1, fill: "border-weak" });

let cache = { generation: -1, json: null, session: null, items: [] };

function tied(a, session) {
    if (a.sessionID === session) {
        return true;
    }
    const action = a.action;
    return action != null && action.type === "prompt" && action.to != null && action.to.session === session;
}

function compare(a, b) {
    const ra = RANK[a.status] ?? 3;
    const rb = RANK[b.status] ?? 3;
    if (ra !== rb) {
        return ra - rb;
    }
    if (a.status === "active") {
        const na = typeof a.nextDueAt === "number" ? a.nextDueAt : Infinity;
        const nb = typeof b.nextDueAt === "number" ? b.nextDueAt : Infinity;
        if (na !== nb) {
            return na < nb ? -1 : 1;
        }
    }
    const ua = (a.time && a.time.updated) || 0;
    const ub = (b.time && b.time.updated) || 0;
    return ub - ua;
}

// The session's automations, soonest first; empty until the server answers.
automations.read = function (env, session) {
    const res = env.Server.Resource(PATH, env.state.opens);
    if (res.status !== "ready" && res.status !== "loading") {
        return [];
    }
    if (res.json == null) {
        return cache.session === session ? cache.items : [];
    }
    if (cache.generation === res.generation && cache.json === res.json && cache.session === session) {
        return cache.items;
    }
    const list = Array.isArray(res.json) ? res.json : Array.isArray(res.json.data) ? res.json.data : [];
    const items = list
        .filter((a) => a != null && typeof a.id === "string" && typeof a.name === "string" && tied(a, session))
        .sort(compare);
    cache = { generation: res.generation, json: res.json, session, items };
    return items;
};

// When an active automation runs next, in a few words.
function next(env, a) {
    if (a.status !== "active" || typeof a.nextDueAt !== "number") {
        return null;
    }
    const minutes = Math.round((a.nextDueAt - Date.now()) / 60000);
    if (minutes < 1) {
        return env.I18n.T("automations.next.now");
    }
    if (minutes < 60) {
        return env.I18n.T("automations.next.minutes", { count: minutes });
    }
    const hours = Math.round(minutes / 60);
    if (hours < 24) {
        return env.I18n.T("automations.next.hours", { count: hours });
    }
    return env.I18n.T("automations.next.days", { count: Math.round(hours / 24) });
}

function open(env, id, flyout) {
    if (flyout) {
        env.Popover.Close();
    }
    env.Commands.Run("automations.open", id);
}

function rows(env, items, flyout, minH) {
    const out = items.map((a, i) => {
        const note = next(env, a);
        const children = [ui.icon("clock", ICON), ui.text(a.name, NAME)];
        if (note != null) {
            children.push(ui.text(note, NOTE));
        }
        return ui.row(
            ROW,
            { key: `details-automation-${a.id}`, label: a.name, minH, mt: i === 0 ? null : 2, onPress: () => open(env, a.id, flyout) },
            children
        );
    });
    out.push(ui.col(RULE, { key: "details-automations-rule" }, [ui.box(RULE_LINE)]));
    const all = env.I18n.T("automations.all");
    out.push(
        ui.row(ROW, { key: "details-automations-all", label: all, minH, onPress: () => open(env, "", flyout) }, [
            ui.text(all, NAME),
        ])
    );
    return out;
}

// The list beside the card.
automations.pane = function (env, session) {
    const items = automations.read(env, session);
    return ui.col(PANE, { key: "details-pane-automations", label: env.I18n.T("automations") }, [
        ui.col(LIST, rows(env, items, true, 28)),
    ]);
};

// The list as a view of the narrow window's drawer.
automations.drawer = function (env, session, dark) {
    const items = automations.read(env, session);
    return ui.col(
        {
            key: "details-drawer-automations",
            role: "group",
            label: env.I18n.T("automations"),
            w: "full",
            pad: 2,
            gap: 2,
            radius: 6,
            fill: dark ? "surface-1" : "bg-base",
            shadow: "raised",
        },
        rows(env, items, false, 44)
    );
};

module.exports = automations;