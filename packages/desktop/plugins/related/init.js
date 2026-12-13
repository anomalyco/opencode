// Experimental: links between a session and the independent sessions it started with
// `opencode.session.create`. They aren't subagents, so the header's trail never shows them: the
// server records the starting session as the new one's `originID`. The header shows "From <title>"
// on a session another started, and "N started here" on one that started others, which opens
// their list.

const plugin = require("@opencode/plugin");
const ui = require("@opencode/ui");

// The newest this many of a session's started sessions are listed.
const LIMIT = 50;
const CHIP = Object.freeze({ size: 12, weight: "regular", lineHeight: 16, color: "text-muted", noWrap: true, truncate: true, shrink: true, dir: "auto" });
const ROW_TITLE = Object.freeze({ size: 13, weight: "regular", lineHeight: 20, color: "text-chrome", truncate: true, shrink: true, dir: "auto" });
const ROW_DETAIL = Object.freeze({ size: 12, weight: "regular", lineHeight: 16, color: "text-faint", noWrap: true, dir: "auto" });

module.exports = plugin.defineWindow((ctx) => {
    const I18n = ctx.GetService("I18n");
    const Sessions = ctx.GetService("Sessions");
    const Server = ctx.GetService("Server");
    const Popover = ctx.GetService("Popover");
    const Tabs = ctx.GetService("Tabs");
    const changed = ctx.CreateSignal();
    // Bumped as a session that names an origin is created, so the started lists read again.
    let created = 0;

    Server.OnEvent("session.created").Connect((event) => {
        if (event && event.data && typeof event.data.originID === "string" && event.data.originID !== "") {
            created++;
            changed.Fire();
        }
    });

    function session(id) {
        const res = Server.Resource(`/api/session/${Server.EncodeUri(id)}`, 0);
        return res.json && typeof res.json === "object" ? res.json.data : undefined;
    }

    function started(id) {
        const res = Server.Resource(`/api/session?originID=${Server.EncodeUri(id)}&limit=${LIMIT}`, created);
        const data = res.json && typeof res.json === "object" ? res.json.data : undefined;
        return Array.isArray(data) ? data : [];
    }

    function titleOf(info) {
        const live = Sessions.Get(info.id);
        const title = live && live.title ? live.title : info.title;
        return typeof title === "string" && title.trim() !== "" ? title : I18n.T("untitled");
    }

    function open(id) {
        Popover.Close();
        Tabs.Open({ sessionId: id });
    }

    function chip(key, iconName, words, help, onPress) {
        return ui.row(
            { key, role: "button", label: words, help, h: 24, px: 6, gap: 4, radius: 6, align: "center", hover: "surface-hover", press: "surface-press", shrink: true, minW: 0, maxW: 220, onPress },
            [ui.icon(iconName, { size: 14, color: "icon-weak" }), ui.text(words, CHIP)],
        );
    }

    ctx.AddSlot({
        id: "chips",
        at: "session.header",
        order: 5,
        render: (view, props) => {
            const id = props.sessionId;
            const live = id ? Sessions.Get(id) : null;
            // A subagent's family is already the header's trail.
            if (!live || live.parentId) {
                return null;
            }
            const self = session(id);
            const origin = self && self.originID ? session(self.originID) : undefined;
            const children = started(id);
            if (origin === undefined && children.length === 0) {
                return null;
            }
            const version = [id, origin ? titleOf(origin) : "", children.length, props.compact, I18n.Locale().id].join(":");
            return view.Memo("related-chips", version, () => {
                const nodes = [];
                if (origin !== undefined) {
                    const words = props.compact ? "" : I18n.T("from", { title: titleOf(origin) });
                    nodes.push(chip("related-origin", "origin", words, I18n.T("fromHelp"), view.Handler(() => open(origin.id))));
                }
                if (children.length > 0) {
                    const words = props.compact ? String(children.length) : I18n.T("spawned", { count: children.length });
                    nodes.push(
                        chip("related-spawned", "spawned", words, I18n.T("spawnedHelp"), view.Handler(() => {
                            Popover.Toggle({ id: "started", anchorKey: "related-spawned", triggerKey: "related-spawned", side: "bottom", align: "end", gap: 4, data: { sessionId: id } });
                        })),
                    );
                }
                return ui.row({ key: "related", gap: 4, align: "center", shrink: true, minW: 0 }, nodes);
            });
        },
    });

    ctx.AddPopover({
        id: "started",
        title: I18n.T("title"),
        width: 320,
        render: (view, props) => {
            const id = props.data && props.data.sessionId;
            if (!id) {
                return null;
            }
            const children = started(id);
            const rows = children.map((info) => {
                const live = Sessions.Get(info.id);
                const busy = live ? live.busy : false;
                return ui.row(
                    { key: `started-${info.id}`, role: "button", label: titleOf(info), h: 32, px: 8, gap: 8, radius: 6, align: "center", hover: "surface-hover", press: "surface-press", w: "full", onPress: view.Handler(() => open(info.id)) },
                    [
                        busy ? ui.loader({ size: 14 }) : ui.icon("spawned", { size: 14, color: "icon-weak" }),
                        ui.text(titleOf(info), ROW_TITLE),
                        ui.spacer(),
                        busy ? ui.text(I18n.T("busy"), ROW_DETAIL) : null,
                    ],
                );
            });
            const header = ui.row({ h: 28, px: 8, align: "center" }, [ui.text(I18n.T("title"), { ...ROW_DETAIL, size: 13 })]);
            const footer = children.length >= LIMIT ? ui.row({ h: 24, px: 8, align: "center" }, [ui.text(I18n.T("more", { count: LIMIT }), ROW_DETAIL)]) : null;
            // The host's floating card (`context/indicator.js`), scrolling past ten rows or so.
            return ui.col(
                { key: "started-list", role: "list", label: I18n.T("title"), w: 320, pad: 4, gap: 2, maxH: 400, scrollY: true, radius: 8, fill: "surface-1", shadow: "floating" },
                [header, ...rows, footer],
            );
        },
    });
});
