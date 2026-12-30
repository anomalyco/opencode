// The browser pane matching upstream `packages/gui-plugins/src/browser/panel.tsx` and `bar.css`:
// toolbar (Back, Forward, Reload/Stop, left-elided punycode address bar with Site info & zoom
// badge, Device toolbar toggle, '...' options menu), stacked bars (refusal notice with 500 ms
// activation delay, failure notice, Find in page bar, Device toolbar), and page / home /
// plain-language failure page.

const ui = require("@opencode/ui");
const address = require("./address");
const hostDisplay = require("./host_display");

let _failure = null;
function getFailure() {
    return _failure || (_failure = require("./failure.js"));
}
let _find = null;
function getFind() {
    return _find || (_find = require("./find.js"));
}
let _history = null;
function getHistory() {
    return _history || (_history = require("./history.js"));
}
let _refusal = null;
function getRefusal() {
    return _refusal || (_refusal = require("./refusal.js"));
}

const panel = {};

// The new tab page lists this many of the newest visits.
const RECENT = 5;
const EMPTY_VISITS = Object.freeze([]);

// `text-13-regular` at `--line-height-compact`, as bar.css sets the field and its rows.
const TEXT = Object.freeze({ size: 13, weight: "regular", lineHeight: 16, tracking: -0.04, noWrap: true });

function text(content, color, extra) {
    if (extra == null) {
        return ui.text(content, TEXT, { color });
    }
    const props = { color };
    for (const [k, v] of Object.entries(extra)) {
        if (v !== undefined && v !== null) {
            props[k] = v;
        }
    }
    return ui.text(content, TEXT, props);
}

// Desktop's `IconButton variant="ghost-muted" size="large"`: 28 square, 16 pt icon.
function large(view, key, icon, tip, enabled, press, extra) {
    const props = {
        key,
        icon,
        variant: "ghost-muted",
        size: "large",
        label: tip,
        help: tip,
        helpSide: "top",
        disabled: !enabled,
    };
    if (enabled) {
        props.onPress = (ev) => {
            press(ev);
        };
    }
    if (extra != null) {
        for (const [k, v] of Object.entries(extra)) {
            if (v !== undefined && v !== null) {
                props[k] = v;
            }
        }
    }
    return ui.iconButton(props);
}

// Preview kind for chrome markers (`local` | `remote` | `artifact` | null).
function tabPreviewKind(tab, url) {
    if (typeof tab.PreviewKind === "function") {
        const k = tab.PreviewKind();
        if (typeof k === "string" && k !== "") {
            return k;
        }
    }
    const lower = url.toLowerCase();
    if (lower.startsWith("file://")) {
        return "local";
    }
    if (lower.startsWith("workspace://")) {
        return "remote";
    }
    if (lower.startsWith("artifact://")) {
        return "artifact";
    }
    return null;
}

function previewLabelKey(kind) {
    if (kind === "remote") {
        return "preview.workspace";
    }
    if (kind === "artifact") {
        return "preview.artifact";
    }
    return "site.file";
}

// Site button inside the address bar: 20 square with 4 corners; keeps pressed overlay while open.
// Preview tabs show a folder glyph instead of sliders so users never mistake previews for live sites.
function siteButton(view, iconName, tip, expanded, press) {
    const glyph = ui.icon(iconName, { size: 16, color: expanded ? "icon-base" : "icon-weak" });
    const props = {
        key: "browser-site",
        role: "button",
        // A button inside the address field: the arrow, not the field's I-beam.
        cursor: "default",
        label: tip,
        help: tip,
        helpSide: "top",
        w: 20,
        h: 20,
        radius: 4,
        center: true,
        hover: "surface-hover",
        press: "surface-press",
        hoverTransition: "instant",
        onPress: () => {
            press();
        },
    };
    if (expanded) {
        props.fill = "surface-press";
    }
    return ui.row(props, [glyph]);
}

// The URL at rest (`host-display.ts` + `bar.css:110-118`):
// - Canonical ASCII/punycode authority for HTTP(S) without credentials.
// - Path drops first (`truncate = true, shrink = true`).
// - When the host itself is wider than the field, elide from the LEFT (`…registrable.example`)
//   so the registrable right edge is never hidden behind a spoofed subdomain prefix.
function display(url, availWidth) {
    const web = hostDisplay.parts(url);
    if (web != null) {
        // Conservative average glyph width (7.2 pt at 13 pt UI sans) for left-elision budget.
        const schemeW = web.scheme.length * 7.0;
        const maxHostChars = Math.max(12, Math.floor((availWidth - schemeW) / 7.2));
        const shownHost = hostDisplay.elideLeft(web.host, maxHostChars);
        const elided = shownHost !== web.host;
        const hostProps = { noWrap: true };
        if (elided) {
            hostProps.help = web.host;
        }
        const items = [
            text(web.scheme, "text-faint"),
            text(shownHost, "text-chrome", hostProps),
        ];
        if (!elided && web.rest !== "") {
            items.push(text(web.rest, "text-faint", { truncate: true, shrink: true, minW: 0 }));
        }
        return ui.row({ key: "browser-address-url", dir: "ltr", grow: 1, shrink: true, minW: 0, align: "center" }, items);
    }
    const [scheme, host, rest] = address.parts(url);
    if (host === "") {
        if (scheme !== "") {
            // Official `bar.css:89-105`: `file:///` in faint color, file path in strong chrome color.
            let prefix = scheme;
            let tail = rest;
            if (scheme.toLowerCase() === "file://" && tail.startsWith("/")) {
                prefix = `${scheme}/`;
                tail = tail.slice(1);
            }
            return ui.row({ key: "browser-address-url", dir: "ltr", grow: 1, shrink: true, minW: 0, align: "center" }, [
                text(prefix, "text-faint"),
                text(tail, "text-chrome", { truncate: true, shrink: true, minW: 0 }),
            ]);
        }
        return text(url, "text-chrome", { truncate: true, shrink: true, minW: 0 });
    }
    const items = [];
    if (scheme !== "") {
        items.push(text(scheme, "text-faint"));
    }
    // Keep `host` non-shrinking while `rest` is shown so Taffy truncates the path first instead of
    // shrinking `host`'s box under unclipped glyphs (`truncate: false`). Fall back to truncating
    // `host` directly when the bar is narrower than `scheme + host`.
    const hostOverflows = rest !== "" && availWidth > 0 && scheme.length * 7.0 + host.length * 7.2 >= availWidth;
    if (rest === "" || hostOverflows) {
        items.push(text(host, "text-chrome", { truncate: true, shrink: true, minW: 0 }));
    } else {
        items.push(text(host, "text-chrome", { noWrap: true }));
        items.push(text(rest, "text-faint", { truncate: true, shrink: true, minW: 0 }));
    }
    return ui.row({ key: "browser-address-url", dir: "ltr", grow: 1, shrink: true, minW: 0, align: "center" }, items);
}

// `browser-address` (`panel.tsx:969-1097`, `live-browser-loaded-dark.png`):
// 28 tall, 6 corners, surface-1 (surface-2 on hover at rest), focus outline while editing.
// Contains Site info button / globe, address text/input, and Zoom badge when zoom != 100%.
function field(env, view, tab, bar, zoom, fieldWidth) {
    const url = tab.Url();
    const page = url === "about:blank" ? "" : url;
    const previewKind = tabPreviewKind(tab, bar.field);
    const site = bar.field !== "" && !bar.editing;
    const zoomed = page !== "" && Math.abs(zoom - 1) > 0.001;
    const items = [];
    if (site) {
        const siteTip = previewKind != null ? env.I18n.T(previewLabelKey(previewKind)) : env.I18n.T("site.info");
        // Site information opens 10 left of the button (`shift={-10}`), from a mark there.
        items.push(ui.box({ key: "browser-site-frame" }, [
            siteButton(view, "outline-sliders", siteTip, env.siteOpen(), () => {
                env.act("site", tab);
            }),
            ui.box({ key: "browser-site-anchor", pin: { left: -10, top: 0, bottom: 0 }, w: 1 }),
        ]));
    } else {
        const liveFav = typeof tab.Favicon === "function" ? tab.Favicon() : null;
        const chosen = bar.chosen;
        // Editing leading icon (`panel.tsx:277-285,987`): search glass for search rows,
        // chosen page's favicon, or current page's favicon before typing.
        if (bar.editing && chosen != null && chosen.type === "search") {
            items.push(ui.icon("magnifying-glass", { size: 16, color: "icon-weak" }));
        } else if (bar.editing && chosen != null && chosen.type === "page" && chosen.page.icon != null && chosen.page.icon !== "") {
            items.push(ui.image({ src: chosen.page.icon, w: 16, h: 16 }, [
                ui.icon("outline-globe", { size: 16, color: "icon-weak" }),
            ]));
        } else if (bar.editing && !bar.typed && bar.field !== "" && liveFav != null && liveFav !== "") {
            items.push(ui.image({ src: liveFav, w: 16, h: 16 }, [
                ui.icon("outline-globe", { size: 16, color: "icon-weak" }),
            ]));
        } else {
            items.push(ui.icon("outline-globe", { size: 16, color: "icon-weak" }));
        }
    }
    const body = [];
    const textAvail = Math.max(16, fieldWidth - 44 - (zoomed ? 52 : 0));
    if (bar.editing) {
        body.push(ui.field({
            key: "browser-address-input",
            editor: env.editor,
            variant: "bare",
            dir: "ltr",
            placeholder: env.I18n.T("address.search"),
            keys: ["ArrowUp", "ArrowDown", "Tab", "Shift+Tab", "Escape", "Shift+Delete", "Shift+Backspace"],
            label: env.I18n.T("address.label"),
            grow: 1,
        }));
    } else if (bar.field !== "") {
        body.push(display(bar.field, textAvail));
    } else {
        body.push(text(env.I18n.T("address.search"), "text-faint", { truncate: true, shrink: true, minW: 0 }));
    }
    items.push(ui.box(
        { key: "browser-address-text", grow: 1, shrink: true, minW: 0, h: "full", clip: true, align: "center" },
        [ui.row({ w: "full", h: "full", clip: true, align: "center" }, body)]
    ));
    // Any zoom but 100% stays in sight; a click resets it.
    if (zoomed) {
        const zoomPct = Math.floor(zoom * 100 + 0.5);
        const zoomHint = env.I18n.T("zoom.resetHint", { percent: zoomPct });
        items.push(ui.row({
            key: "browser-address-zoom",
            role: "button",
            // `bar.css:137`: `cursor: default` inside the field.
            cursor: "default",
            label: zoomHint,
            help: zoomHint,
            helpSide: "top",
            h: 20, px: 5, radius: 4,
            border: "border-base",
            borderWidth: 0.5,
            fill: "surface-2",
            hover: "surface-hover",
            press: "surface-press",
            hoverTransition: "instant",
            align: "center",
            hoverGroup: true,
            onPress: () => env.act("zoom", tab, "reset"),
        }, [ui.text(env.I18n.T("zoom.percent", { percent: zoomPct }), {
            size: 11,
            weight: "medium",
            lineHeight: 12,
            tracking: 0.05,
            tabular: true,
            noWrap: true,
            color: "text-muted",
            hoverGroupColor: "text-chrome",
        })]));
    }
    const editingPage = bar.editing && !bar.typed && bar.field !== "";
    const rowProps = {
        key: "browser-address",
        // `bar.css:22`: the whole field shows the I-beam, at rest and while it is edited (the field keeps a
        // press handler then, so its own box, not only the input in it, is under the pointer).
        cursor: "text",
        dir: "ltr",
        grow: 1,
        shrink: true,
        minW: 0,
        h: 28,
        pl: site ? 4 : 8,
        pr: zoomed ? 4 : 8,
        gap: (site || editingPage) ? 8 : 6,
        radius: 6,
        align: "center",
        fill: "surface-1",
        hoverTransition: "instant",
        // A press on the edited field's own box (its padding, its icon) keeps the keyboard in the input
        // (`panel.tsx:1000-1006`); at rest a press starts the edit.
        onPress: () => env.act(bar.editing ? "focus" : "edit", tab),
    };
    if (bar.editing) {
        rowProps.border = "border-focus";
        rowProps.borderWidth = 1;
        return ui.row(rowProps, items);
    }
    rowProps.hover = "surface-2";
    if (page !== "") {
        rowProps.direction = "row";
        rowProps.onContextMenu = (ev) => env.act("address.menu", tab, ev);
        return ui.frame(rowProps, items);
    }
    return ui.row(rowProps, items);
}

// The bar (`panel.tsx:910-1325`): 44 tall, 12 in, 8 between groups, hairline under it.
// Right controls: [Open in default browser when externalizable HTTP(S)] -> [Extensions slot for WS-9] ->
// Comment on part of the page -> '...' Options trigger. The device toolbar's toggle is in Options > More tools.
function bar(env, view, tab, state, width, url, canExternal, showExt, fieldBaseW) {
    const loading = tab.Loading();
    const page = url === "about:blank" ? "" : url;
    const inspectable = page !== "" && tab.LoadError() == null;
    let reload;
    if (loading) {
        reload = ui.row({
            key: "browser-reload",
            role: "button",
            label: env.I18n.T("action.stop"),
            help: env.I18n.T("action.stop"),
            helpSide: "top",
            w: 28,
            h: 28,
            radius: 6,
            center: true,
            hover: "surface-hover",
            press: "surface-press",
            hoverTransition: "instant",
            onPress: () => {
                tab.Stop();
            },
        }, [ui.loader({ size: 16 })]);
    } else {
        reload = large(view, "browser-reload", "outline-rotate-clockwise", env.I18n.T("action.reload"), page !== "", (ev) => {
            if (ev != null && typeof ev === "object" && ev.shift === true && typeof tab.ReloadIgnoreCache === "function") {
                tab.ReloadIgnoreCache();
            } else if (typeof tab.ReloadFromClick === "function") {
                tab.ReloadFromClick();
            } else {
                tab.Reload();
            }
        }, { keybind: "browser.reload" });
    }
    const picking = tab.Inspecting() || (typeof tab.OverlayAccent === "function" && tab.OverlayAccent() === true);
    const fieldW = Math.max(40, fieldBaseW);
    const rightControls = [];
    if (canExternal) {
        rightControls.push(large(
            view,
            "browser-external",
            "outline-square-arrow",
            env.I18n.T("external.open"),
            true,
            () => {
                env.act("external", tab);
            }
        ));
    }
    if (showExt) {
        rightControls.push(large(
            view,
            "browser-extensions",
            "puzzle",
            env.I18n.T("settings.extensions.title"),
            true,
            () => {
                env.act("extensions", tab);
            },
            { expanded: env.extMenuOpen != null && env.extMenuOpen() }
        ));
    }
    const inspectExtra = { pressed: tab.Inspecting(), keybind: "browser.inspect" };
    if (picking) {
        inspectExtra.color = "accent";
    }
    rightControls.push(large(
        view,
        "browser-inspect",
        "select-element",
        env.I18n.T("inspect"),
        inspectable,
        () => {
            env.act("inspect", tab);
        },
        inspectExtra
    ));
    rightControls.push(large(
        view,
        "browser-options",
        "outline-dots",
        env.I18n.T("options"),
        true,
        () => {
            env.act("options", tab, width);
        },
        {
            expanded: env.optionsOpen(),
        }
    ));
    return ui.col({ key: "browser-bar-frame", w: "full" }, [
        ui.row({ key: "browser-bar", w: "full", h: 43, pt: 1, px: 12, gap: 8, align: "center" }, [
            ui.row({ align: "center", gap: 4 }, [
                large(view, "browser-back", "outline-arrow-left", env.I18n.T("common.goBack"), tab.CanGoBack(), () => {
                    tab.Back();
                }),
                large(view, "browser-forward", "outline-arrow-right", env.I18n.T("common.goForward"), tab.CanGoForward(), () => {
                    tab.Forward();
                }),
                reload,
            ]),
            field(env, view, tab, state, tab.Zoom(), fieldW),
            ui.row({ align: "center", gap: 4 }, rightControls),
        ]),
        // `border-b-[0.5px] border-v2-border-border-muted` (`panel.tsx:938`): Chromium clamps 0.5px to 1 device px at full colour.
        ui.col({ w: "full", h: 1, fill: "border-weak" }),
    ]);
}

// A page in the suggestions or the new tab page: its icon, title and address, matches heavier.
function marked(content, query, color, extra) {
    const parts = getHistory().highlight(content, query);
    if (parts.length === 1) {
        return text(content, color, extra);
    }
    const items = [];
    for (const part of parts) {
        items.push(text(part.text, color, { weight: part.match ? "medium" : "regular" }));
    }
    const props = { align: "center", minW: 0, shrink: true, clip: true };
    if (extra != null) {
        for (const [k, v] of Object.entries(extra)) {
            if (v !== undefined && v !== null) {
                props[k] = v;
            }
        }
    }
    return ui.row(props, items);
}

panel.row = function (view, key, visit, query, width, suggestion, selected, open, opts) {
    const textW = Math.max(0, width - 16 - 16 - 8);
    const detail = (opts && opts.detail != null) ? opts.detail : getHistory().bare(visit.url);
    const fallback = (opts && opts.fallbackIcon != null && opts.fallbackIcon !== "") ? opts.fallbackIcon : "outline-globe";
    const items = [];
    if (visit.title !== "") {
        items.push(marked(visit.title, query, "text-chrome", { maxW: textW * 0.6, truncate: true, shrink: true, minW: 0 }));
        items.push(text("-", "text-chrome"));
    }
    items.push(marked(detail, query, suggestion ? "text-chrome" : "text-muted", { grow: 1, truncate: true, shrink: true, minW: 0 }));
    let glyph;
    if (opts && opts.leadingIcon != null) {
        glyph = opts.leadingIcon;
    } else if (visit.icon != null && visit.icon !== "") {
        glyph = ui.image({ src: visit.icon, w: 16, h: 16 }, [
            ui.icon(fallback, { size: 16, color: "icon-weak" }),
        ]);
    } else {
        glyph = ui.icon(fallback, { size: 16, color: "icon-weak" });
    }
    const rowProps = {
        key,
        dir: "ltr",
        role: "button",
        label: visit.title !== "" ? visit.title : visit.url,
        w: "full",
        h: 28,
        px: 8,
        gap: 8,
        radius: 6,
        align: "center",
        hover: "surface-hover",
        hoverTransition: "instant",
        onPress: () => {
            open();
        },
    };
    if (selected) {
        rowProps.fill = "surface-press";
    }
    return ui.row(rowProps, [
        glyph,
        ui.row({ grow: 1, shrink: true, minW: 0, gap: 4, align: "center" }, items),
    ]);
};

// The new tab page: Open a page and what it's for, top-aligned; or the newest visits.
function home(env, view, tab, width) {
    const visits = env.visits();
    // `panel.tsx:1474-1477`: the sign-in offer heads the new tab page while it offers. With no offer the page holds
    // nothing above the prompt: a `ui.spacer` stand-in is flexible space and pushed the prompt to the pane's bottom.
    const offer = env.signIns ? env.signIns(view, tab, "card", width) : null;
    const items = offer != null ? [offer] : [];
    if (visits.length === 0) {
        items.push(ui.col({ key: "browser-home-prompt", w: "full", maxW: 360, px: 24, pt: 80, gap: 16, align: "center" }, [
            ui.icon("outline-globe", { size: 20, color: "icon-weak" }),
            ui.col({ w: "full", gap: 8, align: "center" }, [
                ui.text(env.I18n.T("home.title"), { size: 13, weight: "medium", lineHeight: 16, color: "text-chrome", textAlign: "center" }),
                ui.text(env.I18n.T("home.description"), { size: 13, weight: "regular", lineHeight: 16, color: "text-muted", textAlign: "center", wrap: true }),
            ]),
        ]));
        return ui.col({ key: "browser-home", dir: "auto", w: "full", grow: 1, minH: 0, scrollY: true, align: "center" }, items);
    }
    const listW = Math.min(608, width) - 48;
    const rows = [];
    for (let i = 0; i < visits.length && i < RECENT; i++) {
        const visit = visits[i];
        rows.push(panel.row(view, `browser-recent-${i + 1}`, visit, "", listW, false, false, () => {
            env.act("go", tab, visit.url);
        }));
    }
    items.push(ui.col({ key: "browser-home-recent", w: "full", maxW: 608, px: 24, pt: 48, pb: 40, gap: 16 }, [
        ui.text(env.I18n.T("home.recent"), { size: 13, weight: "regular", lineHeight: 16, color: "text-muted" }),
        ui.col({ w: "full", gap: 8 }, rows),
    ]));
    return ui.col({ key: "browser-home", dir: "auto", w: "full", grow: 1, minH: 0, scrollY: true, align: "center" }, items);
}

// Plain-language failed-load error page (`failure.ts`, `failure-view.tsx`, `story-browser-load-failed-dark.png`).
function failed(env, view, tab, loadError) {
    const failure = getFailure();
    const info = failure.load(loadError);
    const actions = [];
    if (info.reload) {
        actions.push({
            key: "browser-failed-reload",
            label: env.I18n.T("action.reload"),
            run: () => {
                tab.Reload();
            },
        });
    }
    const url = tab.Url();
    if (info.kind === "insecure" && url !== "" && url !== "about:blank") {
        const [, rawHost] = address.parts(url);
        const bracketMatch = rawHost.match(/^\[[^\]]*\]/);
        const colonMatch = rawHost.match(/^[^:]*/);
        const hostName = bracketMatch ? bracketMatch[0] : (colonMatch ? colonMatch[0] : rawHost);
        if (address.loopback(hostName) && tab.CanOpenExternally()) {
            actions.push({
                key: "browser-failed-external",
                label: env.I18n.T("external.open"),
                run: () => {
                    env.act("external", tab);
                },
            });
        }
    }
    return failure.renderPage(view, env.I18n, info, actions);
}

function omniboxRow(env, view, tab, n, row, query, width, selected) {
    const key = `browser-suggestion-${n}`;
    if (row.type === "search") {
        const rowProps = {
            key,
            dir: "ltr",
            role: "button",
            label: `${row.text} - ${env.I18n.T("address.search.web")}`,
            w: "full",
            h: 28,
            px: 8,
            gap: 8,
            radius: 6,
            align: "center",
            hover: "surface-hover",
            hoverTransition: "instant",
            onPress: () => {
                env.act("go", tab, row.url);
            },
        };
        if (selected) {
            rowProps.fill = "surface-press";
        }
        return ui.row(rowProps, [
            ui.icon("magnifying-glass", { size: 14, color: "icon-weak" }),
            ui.row({ grow: 1, shrink: true, minW: 0, gap: 4, align: "center" }, [
                text(row.text, "text-chrome", { truncate: true, shrink: true, minW: 0 }),
                text("—", "text-muted"),
                text(env.I18n.T("address.search.web"), "text-muted", { noWrap: true }),
            ]),
        ]);
    }
    if (row.type === "address") {
        const rowProps = {
            key,
            dir: "ltr",
            role: "button",
            label: row.text,
            w: "full",
            h: 28,
            px: 8,
            gap: 8,
            radius: 6,
            align: "center",
            hover: "surface-hover",
            hoverTransition: "instant",
            onPress: () => {
                env.act("go", tab, row.url);
            },
        };
        if (selected) {
            rowProps.fill = "surface-press";
        }
        return ui.row(rowProps, [
            ui.icon("outline-globe", { size: 16, color: "icon-weak" }),
            ui.row({ grow: 1, shrink: true, minW: 0, gap: 4, align: "center" }, [
                text(row.text, "text-chrome", { truncate: true, shrink: true, minW: 0 }),
            ]),
        ]);
    }
    const page = row.page;
    const textW = Math.max(0, width - 16 - 16 - 8 - 28);
    // Render IDN hosts as punycode (`xn--...`) in omnibox suggestions to prevent homograph spoofing.
    let shownUrl = getHistory().bare(page.url).replace(/^([^/?#]+)\/$/, "$1");
    const web = hostDisplay.parts(page.url);
    if (web != null) {
        const hostBare = web.host.replace(/^www\./, "");
        const restClean = web.rest === "/" ? "" : web.rest;
        shownUrl = `${hostBare}${restClean}`;
    }
    const items = [];
    if (page.title !== "") {
        items.push(marked(page.title, query, "text-chrome", { maxW: textW * 0.55, truncate: true, shrink: true, minW: 0 }));
        items.push(text("—", "text-muted"));
    }
    items.push(marked(shownUrl, query, page.title === "" ? "text-chrome" : "text-muted", { grow: 1, truncate: true, shrink: true, minW: 0 }));
    const rowProps = {
        key,
        dir: "ltr",
        role: "button",
        label: page.title !== "" ? page.title : page.url,
        w: "full",
        h: 28,
        pl: 8,
        pr: 4,
        gap: 8,
        radius: 6,
        align: "center",
        hover: "surface-hover",
        hoverTransition: "instant",
        onPress: () => {
            env.act("go", tab, row.url);
        },
    };
    if (selected) {
        rowProps.fill = "surface-press";
    }
    const iconNode = (page.icon != null && page.icon !== "")
        ? ui.image({ src: page.icon, w: 16, h: 16 }, [
            ui.icon("outline-globe", { size: 16, color: "icon-weak" }),
        ])
        : ui.icon("outline-globe", { size: 16, color: "icon-weak" });
    return ui.row(rowProps, [
        iconNode,
        ui.row({ grow: 1, shrink: true, minW: 0, gap: 4, align: "center" }, items),
        ui.iconButton({
            key: `browser-suggestion-forget-${n}`,
            icon: "close",
            variant: "ghost-muted",
            size: "small",
            label: env.I18n.T("common.delete"),
            help: env.I18n.T("common.delete"),
            onPress: () => {
                env.act("forget", tab, row.url);
            },
        }),
    ]);
}

// The suggestions under the field (`browser-suggestions`).
function suggestions(env, view, tab, state, fieldBaseW) {
    if (!state.listed) {
        return null;
    }
    const fieldW = Math.max(0, fieldBaseW);
    const rows = [];
    for (let i = 0; i < state.rows.length; i++) {
        const row = state.rows[i];
        const isSelected = state.chosen != null ? row === state.chosen : i === state.active;
        rows.push(omniboxRow(env, view, tab, i + 1, row, state.query, fieldW, isSelected));
    }
    return ui.col({
        key: "browser-suggestions",
        role: "list",
        label: env.I18n.T("address.suggestions"),
        pin: { left: 12 + 92 + 8 - 8, top: 8 + 28 + 4 },
        w: fieldW + 16,
        pad: 8,
        radius: 12,
        fill: "bg-base",
        shadow: "floating",
    }, rows);
}

// Failed download alert rendered through `FailureBar` (never generic "Request failed").
function downloadFailure(env, view, tab) {
    const files = tab.Files();
    const last = files.length > 0 ? files[files.length - 1] : null;
    if (last == null || last.state !== "failed" || (env.downloadDismissed && env.downloadDismissed(tab, last.id))) {
        return null;
    }
    let words;
    if (last.error === "too_large") {
        words = env.I18n.T("download.failed.tooLarge", { name: last.name });
    } else if (last.error === "canceled") {
        words = env.I18n.T("download.failed.canceled", { name: last.name });
    } else if (last.error === "too_many") {
        words = env.I18n.T("download.failed.tooMany", { name: last.name });
    } else {
        words = env.I18n.T("download.failed.other", { name: last.name, reason: last.error || "failed" });
    }
    return getFailure().renderBar(view, env.I18n, "browser-download-error", words, null, () => {
        env.act("dismiss.download", tab);
    });
}

// A tab's pane.
panel.render = function (env, view, props) {
    const tab = props.instance ? env.Browser.Get(props.instance) : null;
    if (tab == null) {
        return ui.col({ key: "browser-pane", w: "full", h: "full", fill: "bg-base" }, []);
    }
    const addrState = env.state();
    const editing = addrState.edit.status === "editing" && addrState.edit.tab === tab.Id;
    const state = address.view(addrState, tab.Id, env.epoch(tab), editing ? env.visits() : EMPTY_VISITS);
    const engine = env.Browser.Engine().state;
    const held = env.revealGuarded(tab);
    const items = [];
    let chromeH = 0;

    const url = tab.Url();
    const canExternal = tab.CanOpenExternally();
    const showExt = env.hasExtensions != null && env.hasExtensions();
    const rightCount = 2 + (showExt ? 1 : 0) + (canExternal ? 1 : 0);
    const rightW = rightCount * 28 + Math.max(0, rightCount - 1) * 4;
    const fieldBaseW = props.width - 24 - 92 - 8 - 8 - rightW;

    if (engine !== "unsupported") {
        items.push(bar(env, view, tab, state, props.width, url, canExternal, showExt, fieldBaseW));
        chromeH += 45;
    }
    const lowerUrl = url.toLowerCase();
    const isServerPreview = lowerUrl.startsWith("workspace://") || lowerUrl.startsWith("artifact://");
    const offline = isServerPreview && env.serverConnected != null && !env.serverConnected();
    const suspended = offline || tab.Refusal() === "browser.proxy.required";
    // A new tab loads about:blank while the engine starts (seconds on Windows): its page shows at once, as
    // official's does. A tab opened on an address has that address from the start, so it never reads as blank.
    const blank = (url === "" || url === "about:blank")
        && (!tab.Loading() || url === "about:blank")
        && !state.navigating
        && tab.Refusal() !== "browser.controlled.inherited_permission";

    // Stacked bars in exact upstream order (`panel.tsx:1326-1417`):
    // 0. The sign-in offer over a page (`panel.tsx:1357-1360`), never over the new tab page.
    // `empty()` is a tab with no address, loading or not: the new tab page shows the card instead.
    const hasAddress = url !== "" && url !== "about:blank";
    if (env.signIns && hasAddress && !suspended && engine !== "unsupported") {
        const offer = env.signIns(view, tab, "bar", props.width);
        if (offer != null) {
            items.push(offer);
            chromeH += 45;
        }
    }

    // 1. Refusal notice (with 500 ms activation delay + agent reveal hold)
    const loadErr = tab.LoadError();
    const refNotice = loadErr == null ? env.refusalNotice(tab) : null;
    if (refNotice != null) {
        items.push(getRefusal().renderBar(
            view,
            env.I18n,
            refNotice,
            () => env.System.Now(),
            held,
            () => {
                env.act("refusal.action", tab, refNotice);
            },
            () => {
                env.act("refusal.dismiss", tab, refNotice.token);
            }
        ));
        chromeH += 44;
    }

    // 2. Command / download failure bar, or proprietary-video codec notice
    const failNotice = env.failureNotice(tab);
    if (failNotice != null) {
        items.push(getFailure().renderBar(view, env.I18n, "browser-failure-bar", failNotice.text, failNotice.retry, () => {
            env.act("failure.dismiss", tab, failNotice.id);
        }));
        chromeH += 40;
    } else {
        const dlBar = downloadFailure(env, view, tab);
        if (dlBar != null) {
            items.push(dlBar);
            chromeH += 40;
        } else if (loadErr == null && env.videoNotice != null) {
            const vNotice = env.videoNotice(tab);
            if (vNotice != null) {
                items.push(getFailure().renderActionBar(
                    view,
                    env.I18n,
                    "browser-video-codec-bar",
                    vNotice.text,
                    vNotice.actionLabel,
                    vNotice.action,
                    () => {
                        env.act("video.notice.dismiss", tab);
                    }
                ));
                chromeH += 40;
            }
        }
    }

    // 3. Find in page bar (`live-browser-find-dark.png`)
    const findView = (engine !== "unsupported" && loadErr == null) ? env.findView(tab) : null;
    if (findView != null) {
        items.push(getFind().render(
            view,
            env.I18n,
            env.findEditor,
            findView,
            () => {
                env.act("find.previous", tab);
            },
            () => {
                env.act("find.next", tab);
            },
            () => {
                env.act("find.close", tab);
            }
        ));
        chromeH += 36;
    }

    // 4. Device emulation toolbar (`UP-039`, `#63819`)
    const toolbar = (env.device && engine !== "unsupported") ? env.device(view, tab, props) : null;
    if (toolbar != null) {
        items.push(toolbar);
        chromeH += 36;
    }

    // 5. Page area: suspended/offline notice, failed-load plain page, empty new tab home, or live browser surface.
    if (suspended) {
        items.push(ui.col({
            key: "browser-suspended",
            role: "status",
            w: "full",
            grow: 1,
            minH: 0,
            px: 24,
            center: true,
        }, [
            ui.text(env.I18n.T(offline ? "preview.offline" : "suspended"), {
                size: 13,
                weight: "regular",
                lineHeight: 20,
                color: "text-muted",
                textAlign: "center",
                wrap: true,
            }),
        ]));
    } else if (loadErr != null && !tab.Loading()) {
        items.push(failed(env, view, tab, loadErr));
    } else if (blank && (engine === "ready" || engine === "starting")) {
        items.push(home(env, view, tab, props.width));
    } else {
        const surfaceProps = {
            key: "browser-page",
            tab,
            grow: 1,
        };
        // Only pass device-preview area dimensions while the device toolbar is open so
        // `viewport.rs` wraps Responsive mode in 14 pt resize gutters and drag handles.
        if (toolbar != null) {
            surfaceProps.areaWidth = props.width;
            surfaceProps.areaHeight = Math.max(1, props.height - chromeH);
        }
        items.push(ui.browserSurface(surfaceProps));
    }

    const list = suggestions(env, view, tab, state, fieldBaseW);
    if (list != null) {
        items.push(list);
    }
    return ui.col({ key: "browser-pane", w: "full", h: "full", minW: 0, fill: "bg-base", clip: true }, items);
};

// Browser address bar at the top of the side panel's New tab view (`packages/gui-plugins/src/browser/new-tab.tsx`, opencode#66818).
panel.newTabBar = function (env, view, width, onEdit, onFocus, onGo, onForget) {
    const addrState = env.state();
    const editing = addrState.edit.status === "editing" && addrState.edit.tab === address.NEW_TAB_ID;
    const barState = address.view(addrState, address.NEW_TAB_ID, address.BLANK_EPOCH, editing ? env.visits() : EMPTY_VISITS);
    const rightW = 2 * 28 + 4;
    const fieldW = Math.max(40, width - 24 - 92 - 8 - 8 - rightW);
    const fieldItems = [];
    const chosen = barState.chosen;
    if (barState.editing && chosen != null && chosen.type === "search") {
        fieldItems.push(ui.icon("magnifying-glass", { size: 16, color: "icon-weak" }));
    } else if (barState.editing && chosen != null && chosen.type === "page" && chosen.page.icon != null && chosen.page.icon !== "") {
        fieldItems.push(ui.image({ src: chosen.page.icon, w: 16, h: 16 }, [
            ui.icon("outline-globe", { size: 16, color: "icon-weak" }),
        ]));
    } else {
        fieldItems.push(ui.icon("outline-globe", { size: 16, color: "icon-weak" }));
    }
    const body = [];
    if (barState.editing) {
        body.push(ui.field({
            key: "browser-address-input",
            editor: env.editor,
            variant: "bare",
            dir: "ltr",
            placeholder: env.I18n.T("address.search"),
            keys: ["ArrowUp", "ArrowDown", "Tab", "Shift+Tab", "Escape", "Shift+Delete", "Shift+Backspace"],
            label: env.I18n.T("address.label"),
            grow: 1,
        }));
    } else if (barState.field !== "") {
        body.push(display(barState.field, Math.max(16, fieldW - 44)));
    } else {
        body.push(text(env.I18n.T("address.search"), "text-faint", { truncate: true, shrink: true, minW: 0 }));
    }
    fieldItems.push(ui.box(
        { key: "browser-address-text", grow: 1, shrink: true, minW: 0, h: "full", clip: true, align: "center" },
        [ui.row({ w: "full", h: "full", clip: true, align: "center" }, body)]
    ));
    const addrProps = {
        key: "browser-address",
        cursor: "text",
        dir: "ltr",
        grow: 1,
        shrink: true,
        minW: 0,
        h: 28,
        pl: 8,
        pr: 8,
        gap: 6,
        radius: 6,
        align: "center",
        fill: "surface-1",
        hoverTransition: "instant",
        onPress: () => {
            if (barState.editing) {
                onFocus();
            } else {
                onEdit();
            }
        },
    };
    if (barState.editing) {
        addrProps.border = "border-focus";
        addrProps.borderWidth = 1;
    } else {
        addrProps.hover = "surface-2";
    }
    const addrField = ui.row(addrProps, fieldItems);
    const noop = () => {};
    const children = [
        ui.row({ key: "browser-bar", w: "full", h: 43, pt: 1, px: 12, gap: 8, align: "center", fill: "bg-base" }, [
            ui.row({ align: "center", gap: 4 }, [
                large(view, "browser-back", "outline-arrow-left", env.I18n.T("common.goBack"), false, noop),
                large(view, "browser-forward", "outline-arrow-right", env.I18n.T("common.goForward"), false, noop),
                large(view, "browser-reload", "outline-rotate-clockwise", env.I18n.T("action.reload"), false, noop, { keybind: "browser.reload" }),
            ]),
            addrField,
            ui.row({ align: "center", gap: 4 }, [
                large(view, "browser-inspect", "select-element", env.I18n.T("inspect"), false, noop, { keybind: "browser.inspect" }),
                large(view, "browser-options", "outline-dots", env.I18n.T("options"), false, noop),
            ]),
        ]),
        ui.col({ w: "full", h: 1, fill: "border-weak" }),
    ];
    if (barState.listed) {
        const sRows = [];
        const proxyEnv = {
            ...env,
            act: (what, _tab, arg) => {
                if (what === "go") {
                    onGo(arg);
                } else if (what === "forget") {
                    onForget(arg);
                }
            },
        };
        for (let i = 0; i < barState.rows.length; i++) {
            const r = barState.rows[i];
            const isSelected = barState.chosen != null ? r === barState.chosen : i === barState.active;
            sRows.push(omniboxRow(proxyEnv, view, null, i + 1, r, barState.query, fieldW, isSelected));
        }
        children.push(ui.col({
            key: "browser-suggestions",
            role: "list",
            label: env.I18n.T("address.suggestions"),
            pin: { left: 12 + 92 + 8 - 8, top: 8 + 28 + 4 },
            w: fieldW + 16,
            pad: 8,
            radius: 12,
            fill: "bg-base",
            shadow: "floating",
        }, sRows));
    }
    return ui.col({ key: "browser-bar-frame", w: "full" }, children);
};

function prStatusIcon(status) {
    if (status === "open") {
        return ui.icon("pr-open", { size: 16, color: "status-success" });
    } else if (status === "draft") {
        return ui.icon("pr-draft", { size: 16, color: "icon-weak" });
    } else if (status === "merged") {
        return ui.icon("pr-merged", { size: 16, color: "avatar-purple" });
    } else if (status === "closed") {
        return ui.icon("pr-closed", { size: 16, color: "status-danger" });
    }
    return null;
}

// Links from the current session and recent browser pages below the side panel's New tab launchers
// (`new-tab.tsx:71-174`, opencode#66818, opencode#67580).
panel.newTabRecent = function (env, view, sid, width, onOpen) {
    const list = env.visits();
    const fromSession = (sid != null && sid !== "" && typeof env.Browser.SessionLinks === "function")
        ? env.Browser.SessionLinks(sid, list)
        : [];
    const seen = Object.create(null);
    for (const item of fromSession) {
        if (typeof item.key === "string") {
            seen[item.key] = true;
        }
    }
    const recent = [];
    for (const visit of list) {
        const key = (typeof env.Browser.SessionLinkKey === "function")
            ? env.Browser.SessionLinkKey(visit.url)
            : visit.url;
        if (!seen[key]) {
            recent.push(visit);
            if (recent.length >= address.SUGGESTIONS) {
                break;
            }
        }
    }
    if (fromSession.length === 0 && recent.length === 0) {
        return null;
    }
    const listW = Math.max(120, Math.min(560, width - 48));
    const sections = [];
    if (fromSession.length > 0) {
        const sessionRows = [
            ui.box({ px: 8, pb: 4 }, [
                ui.text(env.I18n.T("home.session"), { size: 13, weight: "regular", lineHeight: 16, color: "text-muted" }),
            ]),
        ];
        for (let i = 0; i < fromSession.length; i++) {
            const item = fromSession[i];
            let leading = null;
            if (typeof item.prStatus === "string") {
                leading = prStatusIcon(item.prStatus);
            } else if (item.kind === "console" && (item.icon == null || item.icon === "")) {
                leading = ui.icon("console-logo", { size: 16 });
            }
            const title = (typeof item.prTitle === "string" && item.prTitle !== "")
                ? item.prTitle
                : (item.title || "");
            const visit = {
                url: item.url,
                title,
                icon: (typeof item.icon === "string" && item.icon !== "") ? item.icon : null,
                lastVisited: 0,
            };
            sessionRows.push(panel.row(view, `browser-new-tab-session-${i + 1}`, visit, "", listW, false, false, () => {
                onOpen(item.url);
            }, {
                detail: item.detail,
                fallbackIcon: item.fallbackIcon,
                leadingIcon: leading,
            }));
        }
        sections.push(ui.col({ key: "browser-new-tab-session", w: "full", pt: 12, gap: 4 }, sessionRows));
    }
    if (recent.length > 0) {
        const recentRows = [
            ui.box({ px: 8, pb: 4 }, [
                ui.text(env.I18n.T("home.recent"), { size: 13, weight: "regular", lineHeight: 16, color: "text-muted" }),
            ]),
        ];
        for (let i = 0; i < recent.length; i++) {
            const visit = recent[i];
            recentRows.push(panel.row(view, `browser-new-tab-recent-${i + 1}`, visit, "", listW, false, false, () => {
                onOpen(visit.url);
            }));
        }
        sections.push(ui.col({ key: "browser-new-tab-recent", w: "full", pt: 12, gap: 4 }, recentRows));
    }
    if (sections.length === 1) {
        return sections[0];
    }
    return ui.col({ key: "browser-new-tab-lists", w: "full", gap: 12 }, sections);
};

module.exports = panel;
