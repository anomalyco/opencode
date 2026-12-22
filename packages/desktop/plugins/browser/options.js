// Browser '...' options popover and nested "More tools" submenu matching upstream
// `packages/gui-plugins/src/browser/panel.tsx:1214-1323` (`live-browser-menu-dark.png`,
// `live-browser-more-tools-dark.png`).

const ui = require("@opencode/ui");

const options = {};

const ROW_TEXT = Object.freeze({ size: 13, weight: "regular", lineHeight: 16, tracking: -0.04, noWrap: true });
const HINT_TEXT = Object.freeze({ size: 11, weight: "regular", lineHeight: 16, color: "text-faint", wrap: true });

function menuItem(view, key, label, enabled, press, commandId, fitWidth) {
    const textExtra = fitWidth
        ? { color: enabled ? "text-chrome" : "text-faint" }
        : { color: enabled ? "text-chrome" : "text-faint", grow: 1, shrink: true, minW: 0, truncate: true };
    const children = [
        ui.text(label, ROW_TEXT, textExtra),
    ];
    if (commandId) {
        children.push(ui.keybind({ command: commandId }));
    }
    return ui.row({
        key,
        role: "button",
        label,
        w: fitWidth ? undefined : "full",
        justify: fitWidth ? "between" : undefined,
        h: 28,
        pl: 12,
        pr: 6,
        gap: 8,
        radius: 4,
        align: "center",
        hover: enabled ? "surface-hover" : undefined,
        press: enabled ? "surface-press" : undefined,
        hoverTransition: "instant",
        opacity: enabled ? undefined : 0.5,
        onPress: enabled ? () => {
            press();
        } : undefined,
    }, children);
}

function menuHint(text) {
    return ui.row({ w: "full", px: 12, pb: 6 }, [
        // Let the hint shrink to the row so `wrap` breaks it inside the menu instead of overflowing.
        ui.text(text, HINT_TEXT, { w: "full", minW: 0, shrink: true }),
    ]);
}

function separator() {
    return ui.col({ w: "full", h: 1, my: 2, fill: "border-weak" });
}

// Renders the top-level 220 pt '...' options popover (`menu.css`, `panel.tsx:1255-1346`).
options.renderMain = function (cb, view, d) {
    const hasUrl = d.url !== "";
    const zoomed = hasUrl && Math.abs(d.zoom - 1) > 0.001;
    const pct = cb.I18n.T("zoom.percent", { percent: Math.floor(d.zoom * 100 + 0.5) });
    const items = [];

    if (d.canFind) {
        items.push(menuItem(view, "browser-menu-find", cb.I18n.T("find.open"), d.inspectable, () => {
            cb.act("find.open", d.tabId);
        }, "browser.find"));
    }

    // Inline Zoom row (`Menu.ItemRow`, `menu.css:168-181`): "Zoom" on left, `-` / `100%` / `+` on right.
    items.push(ui.row({ key: "browser-menu-zoom", w: "full", h: 28, pl: 12, pr: 6, gap: 2, align: "center" }, [
        ui.text(cb.I18n.T("zoom.label"), ROW_TEXT, { color: "text-chrome", grow: 1, shrink: true, minW: 0 }),
        ui.row({
            key: "browser-menu-zoom-out",
            role: "button",
            label: cb.I18n.T("zoom.out"),
            w: 20,
            h: 20,
            radius: 4,
            center: true,
            hover: hasUrl ? "surface-hover" : undefined,
            press: hasUrl ? "surface-press" : undefined,
            hoverTransition: "instant",
            opacity: hasUrl ? undefined : 0.5,
            onPress: hasUrl ? () => {
                cb.act("zoom", d.tabId, "out");
            } : undefined,
        }, [
            ui.icon("minus", { size: 14, color: "icon-weak" }),
        ]),
        ui.row({
            key: "browser-menu-zoom-reset",
            role: "button",
            label: cb.I18n.T("zoom.reset"),
            h: 20,
            px: 3,
            radius: 4,
            center: true,
            hover: zoomed ? "surface-hover" : undefined,
            press: zoomed ? "surface-press" : undefined,
            hoverTransition: "instant",
            onPress: zoomed ? () => {
                cb.act("zoom", d.tabId, "reset");
            } : undefined,
        }, [
            ui.text(pct, { size: 12, weight: "regular", lineHeight: 16, tabular: true, noWrap: true, color: zoomed ? "text-chrome" : "text-muted" }),
        ]),
        ui.row({
            key: "browser-menu-zoom-in",
            role: "button",
            label: cb.I18n.T("zoom.in"),
            w: 20,
            h: 20,
            radius: 4,
            center: true,
            hover: hasUrl ? "surface-hover" : undefined,
            press: hasUrl ? "surface-press" : undefined,
            hoverTransition: "instant",
            opacity: hasUrl ? undefined : 0.5,
            onPress: hasUrl ? () => {
                cb.act("zoom", d.tabId, "in");
            } : undefined,
        }, [
            ui.icon("plus", { size: 14, color: "icon-weak" }),
        ]),
    ]));

    const canCopy = hasUrl && !d.serverFile;
    items.push(menuItem(view, "browser-menu-copy", cb.I18n.T("link.copy"), canCopy, () => {
        cb.act("link.copy", d.tabId);
    }));
    if (d.serverFile) {
        items.push(menuHint(cb.I18n.T("menu.privateAddress")));
    }

    const canAdd = hasUrl && !d.suspended && !d.failed;
    items.push(menuItem(view, "browser-menu-add-page", cb.I18n.T("page.add"), canAdd, () => {
        cb.act("page", d.tabId);
    }));

    if (d.canViewSource) {
        items.push(menuItem(view, "browser-menu-view-source", cb.I18n.T("preview.source"), true, () => {
            cb.act("view.source", d.tabId);
        }));
    }

    items.push(separator());
    items.push(ui.flyoutRow({
        key: "browser-menu-more",
        text: cb.I18n.T("menu.more"),
        popover: "more-tools",
        side: "left",
        props: d,
    }));
    items.push(separator());
    items.push(menuItem(view, "browser-menu-settings", cb.I18n.T("settings.open"), true, () => {
        cb.act("settings", d.tabId);
    }));

    return ui.col({
        key: "browser-options-menu",
        role: "list",
        label: cb.I18n.T("options"),
        w: 220,
        pad: 2,
        radius: 6,
        fill: "surface-1",
        shadow: "floating",
    }, items);
};

// Renders the nested "More tools" submenu (`panel.tsx:1298`: `w-max min-w-[220px]`).
options.renderMore = function (cb, view, d) {
    const hasUrl = d.url !== "";
    // The comment tool has its button in the bar; the device toolbar's toggle lives here (`panel.tsx` More tools).
    const items = [];
    if (d.canToggleToolbar) {
        items.push(menuItem(view, "browser-more-toolbar", cb.I18n.T("command.toggleToolbar"), d.inspectable, () => {
            cb.act("device", d.tabId);
        }, "browser.toggleToolbar", true));
    }
    items.push(menuItem(view, "browser-more-external", cb.I18n.T("menu.openPage"), d.canOpenExternal, () => {
        cb.act("external", d.tabId);
    }, null, true));
    if (!d.canOpenExternal) {
        items.push(menuHint(cb.I18n.T("menu.pageUnavailable")));
    }
    if (d.canRevealFile) {
        items.push(menuItem(view, "browser-more-reveal", cb.I18n.T("external.reveal"), true, () => {
            cb.act("reveal", d.tabId);
        }, null, true));
    }
    if (d.canHardReload) {
        items.push(menuItem(view, "browser-more-hard-reload", cb.I18n.T("menu.hardReload"), hasUrl, () => {
            cb.act("hard.reload", d.tabId);
        }, "browser.hardReload", true));
    }
    items.push(menuItem(view, "browser-more-clear-history", cb.I18n.T("history.clear"), d.canClearHistory, () => {
        cb.act("history.clear", d.tabId);
    }, null, true));

    return ui.col({
        key: "browser-more-tools-menu",
        role: "list",
        label: cb.I18n.T("menu.more"),
        minW: 220,
        mt: 2,
        mr: 2,
        pad: 2,
        radius: 6,
        fill: "surface-1",
        shadow: "floating",
    }, items);
};

module.exports = options;
