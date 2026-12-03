// Device emulation toolbar matching upstream `UP-039` (#63819):
// `viewport-toolbar-machine.ts`, `viewport-controls-machine.ts`, `viewport-presets.ts`,
// `viewport-preset-menu.tsx`, and `viewport-controls.tsx`.
// Uses existing bounds-checked `BrowserTab.SetViewport` (`HostMsg::Emulate`, #245).

const ui = require("@opencode/ui");

const QUICK_PRESETS = [
    { id: "galaxy-s26", width: 360, height: 780, profile: "phone" },
    { id: "iphone-18-pro", width: 402, height: 874, profile: "phone" },
    { id: "ipad-air-11", width: 820, height: 1180, profile: "tablet" },
    { id: "laptop", width: 1280, height: 720, profile: "desktop" },
    { id: "desktop", width: 1440, height: 900, profile: "desktop" },
];

const MORE_DEVICES = [
    { id: "iphone-se", width: 375, height: 667, profile: "phone" },
    { id: "iphone-16", width: 393, height: 852, profile: "phone" },
    { id: "iphone-17e", width: 390, height: 844, profile: "phone" },
    { id: "iphone-16-pro-max", width: 440, height: 956, profile: "phone" },
    { id: "iphone-duo-closed", width: 466, height: 678, profile: "phone" },
    { id: "iphone-duo-open", width: 951, height: 669, profile: "phone" },
    { id: "compact-phone", width: 360, height: 800, profile: "phone" },
    { id: "pixel-10", width: 412, height: 924, profile: "phone" },
    { id: "pixel-9-pro-fold", width: 412, height: 922, profile: "phone" },
    { id: "ipad-mini-a20-pro", width: 756, height: 1158, profile: "tablet" },
    { id: "ipad-pro-13", width: 1032, height: 1376, profile: "tablet" },
    { id: "surface-pro-10", width: 960, height: 1440, profile: "windows_tablet" },
];

const SCALES = [0.5, 0.75, 1, 1.25, 1.5, 2];

function stepToolbar(state, tabId, open) {
    if (open) {
        return [{ status: "following" }, true];
    }
    return [{ status: "selected", tab: tabId }, false];
}

function validDimension(value) {
    if (!/^\d+$/.test(value)) {
        return null;
    }
    const n = Number(value);
    if (Number.isFinite(n) && n >= 1 && n <= 4096) {
        return n;
    }
    return null;
}

function numOr(value, fallback) {
    if (value == null || value === "") {
        return fallback;
    }
    const n = Number(value);
    return Number.isFinite(n) ? n : fallback;
}

function effectiveScale(d, areaW, areaH) {
    if (d == null) {
        return 1;
    }
    if (d.scale != null) {
        return d.scale;
    }
    const aw = Math.max(1, Math.floor(areaW - 16));
    const ah = Math.max(1, Math.floor(areaH - 16));
    return Math.min(1, aw / d.width, ah / d.height);
}

function findPreset(id) {
    for (const p of QUICK_PRESETS) {
        if (p.id === id) {
            return p;
        }
    }
    for (const p of MORE_DEVICES) {
        if (p.id === id) {
            return p;
        }
    }
    return null;
}

const ROW_TEXT = Object.freeze({ size: 13, weight: "regular", lineHeight: 16, tracking: -0.04, noWrap: true });

module.exports = function (ctx, i18n, popover, refresh) {
    let state = { status: "following" };
    let draftTab = null;
    let draftW = null;
    let draftH = null;
    const widthEd = ctx.CreateEditor("");
    const heightEd = ctx.CreateEditor("");
    const browser = ctx.GetService("Browser");

    function t(key, params) {
        return i18n.T(`viewport.${key}`, params);
    }

    function isOpen(tab) {
        return (state.status === "selected" && state.tab === tab.Id) || tab.Viewport() != null;
    }

    function activeTab() {
        if (state.status === "selected") {
            return browser.Get(state.tab);
        }
        return browser.Selected(null);
    }

    function clearDraft() {
        draftTab = null;
        draftW = null;
        draftH = null;
    }

    function applyDimensions(tab, wText, hText) {
        if (Math.abs(tab.Zoom() - 1) > 0.001) {
            return;
        }
        const w = validDimension(wText);
        const h = validDimension(hText);
        if (w == null || h == null) {
            return;
        }
        const prior = tab.Viewport();
        const nextViewport = {
            width: w,
            height: h,
            profile: "desktop",
        };
        if (prior && prior.scale != null) {
            nextViewport.scale = prior.scale;
        }
        tab.SetViewport(nextViewport);
    }

    function onEdit(axis, value) {
        const tab = activeTab();
        if (tab == null) {
            return;
        }
        if (draftTab !== tab.Id) {
            const d = tab.Viewport();
            draftTab = tab.Id;
            draftW = d ? String(d.width) : widthEd.Text();
            draftH = d ? String(d.height) : heightEd.Text();
        }
        if (axis === "width") {
            draftW = value;
        } else {
            draftH = value;
        }
        applyDimensions(tab, draftW ?? "", draftH ?? "");
        refresh();
    }

    widthEd.Changed.Connect((val) => {
        if (widthEd.Focused()) {
            onEdit("width", val);
        }
    });
    heightEd.Changed.Connect((val) => {
        if (heightEd.Focused()) {
            onEdit("height", val);
        }
    });
    widthEd.Submitted.Connect(() => {
        const tab = activeTab();
        if (tab) {
            applyDimensions(tab, widthEd.Text(), heightEd.Text());
        }
    });
    heightEd.Submitted.Connect(() => {
        const tab = activeTab();
        if (tab) {
            applyDimensions(tab, widthEd.Text(), heightEd.Text());
        }
    });
    function onBlur() {
        if (!widthEd.Focused() && !heightEd.Focused()) {
            clearDraft();
            refresh();
        }
    }
    widthEd.FocusChanged.Connect((focused) => {
        if (!focused) {
            onBlur();
        } else {
            refresh();
        }
    });
    heightEd.FocusChanged.Connect((focused) => {
        if (!focused) {
            onBlur();
        } else {
            refresh();
        }
    });

    function selectPreset(tabId, presetId) {
        popover.Close();
        const tab = browser.Get(tabId);
        if (tab == null || Math.abs(tab.Zoom() - 1) > 0.001) {
            return;
        }
        clearDraft();
        if (presetId == null) {
            tab.SetViewport(null);
            refresh();
            return;
        }
        const p = findPreset(presetId);
        if (p == null) {
            return;
        }
        const prior = tab.Viewport();
        const nextViewport = {
            preset: p.id,
            width: p.width,
            height: p.height,
            profile: p.profile,
        };
        if (prior && prior.scale != null) {
            nextViewport.scale = prior.scale;
        }
        tab.SetViewport(nextViewport);
        refresh();
    }

    function selectScale(tabId, scaleValue, autoW, autoH) {
        popover.Close();
        const tab = browser.Get(tabId);
        if (tab == null || Math.abs(tab.Zoom() - 1) > 0.001) {
            return;
        }
        const prior = tab.Viewport();
        if (prior == null && scaleValue == null) {
            return;
        }
        const nextViewport = prior
            ? { ...prior }
            : { width: autoW, height: autoH, profile: "desktop" };
        if (scaleValue == null) {
            delete nextViewport.scale;
        } else {
            nextViewport.scale = scaleValue;
        }
        tab.SetViewport(nextViewport);
        refresh();
    }

    function checkRow(view, key, title, checked, press, rowH, rowRadius) {
        const children = [
            ui.text(title, ROW_TEXT, { color: "text-chrome", grow: 1, shrink: true, minW: 0, truncate: true }),
        ];
        if (checked) {
            children.push(ui.icon("check", { size: 14, color: "icon-base" }));
        }
        return ui.row({
            key,
            role: "radio",
            label: title,
            w: "full",
            h: rowH ?? 28,
            pl: 10,
            pr: 8,
            gap: 8,
            radius: rowRadius ?? 4,
            align: "center",
            hover: "surface-hover",
            press: "surface-press",
            hoverTransition: "instant",
            onPress: view.Handler(() => {
                press();
            }),
        }, children);
    }

    // Preset dropdown popover (`viewport-preset-menu.tsx`, `bar.css:337-363`).
    ctx.AddPopover({
        id: "viewport-preset",
        title: t("preset"),
        render(view, props) {
            const data = props.data || {};
            const tabId = String(data.tabId ?? "");
            const selected = data.selected ?? null;
            const items = [
                checkRow(view, "vp-auto", t("responsive"), selected == null, () => {
                    selectPreset(tabId, null);
                }, 30, 5),
            ];
            if (selected === "custom") {
                items.push(checkRow(view, "vp-custom", t("custom"), true, () => {
                    popover.Close();
                }, 30, 5));
            }
            for (const p of QUICK_PRESETS) {
                items.push(checkRow(view, `vp-${p.id}`, t(`device.${p.id}`), selected === p.id, () => {
                    selectPreset(tabId, p.id);
                }, 30, 5));
            }
            items.push(ui.col({ w: "full", h: 1, my: 4, fill: "border-weak" }));
            items.push(ui.flyoutRow({
                key: "vp-more-devices",
                text: t("moreDevices"),
                popover: "viewport-more-devices",
                side: "right",
                h: 30,
                pl: 10,
                pr: 8,
                radius: 5,
                props: data,
            }));
            return ui.col({
                key: "browser-viewport-preset-menu",
                role: "list",
                label: t("preset"),
                w: Math.min(224, Math.max(160, numOr(data.paneW, 400) - 16)),
                pad: 4,
                radius: 10,
                fill: "bg-base",
                shadow: "floating",
            }, items);
        },
    });

    ctx.AddPopover({
        id: "viewport-more-devices",
        title: t("moreDevices"),
        render(view, props) {
            const data = props.data || {};
            const tabId = String(data.tabId ?? "");
            const selected = data.selected ?? null;
            const items = [];
            for (const p of MORE_DEVICES) {
                items.push(checkRow(view, `vp-${p.id}`, t(`device.${p.id}`), selected === p.id, () => {
                    selectPreset(tabId, p.id);
                }, 30, 5));
            }
            return ui.col({
                key: "browser-viewport-more-menu",
                role: "list",
                label: t("moreDevices"),
                minW: 224,
                maxH: 360,
                scrollY: true,
                pad: 4,
                radius: 10,
                fill: "bg-base",
                shadow: "floating",
            }, items);
        },
    });

    // Scale dropdown popover (`viewport-controls.tsx:112-146`, `bar.css:327-335`).
    ctx.AddPopover({
        id: "viewport-scale",
        title: t("scale"),
        render(view, props) {
            const data = props.data || {};
            const tabId = String(data.tabId ?? "");
            const currentScale = data.scale ?? null;
            const autoW = numOr(data.autoW, 800);
            const autoH = numOr(data.autoH, 600);
            const items = [
                checkRow(view, "vp-scale-fit", t("fit"), currentScale == null, () => {
                    selectScale(tabId, null, autoW, autoH);
                }),
                ui.col({ w: "full", h: 1, my: 4, fill: "border-weak" }),
            ];
            for (const factor of SCALES) {
                const pct = i18n.T("zoom.percent", { percent: Math.floor(factor * 100 + 0.5) });
                const matched = currentScale != null && Math.abs(currentScale - factor) < 0.001;
                items.push(checkRow(view, `vp-scale-${factor}`, pct, matched, () => {
                    selectScale(tabId, factor, autoW, autoH);
                }));
            }
            return ui.col({
                key: "browser-viewport-scale-menu",
                role: "list",
                label: t("scale"),
                w: 162,
                pad: 4,
                radius: 9,
                fill: "surface-1",
                shadow: "floating",
            }, items);
        },
    });

    function toggle(tab) {
        let reset;
        [state, reset] = stepToolbar(state, tab.Id, isOpen(tab));
        clearDraft();
        if (reset) {
            tab.SetViewport(null);
        }
        refresh();
    }

    function render(view, tab, props) {
        if (!isOpen(tab)) {
            return null;
        }
        const zoomed = Math.abs(tab.Zoom() - 1) > 0.001;
        const d = tab.Viewport();
        // Reserve the 45 pt address bar + 36 pt device bar (81 pt) and 14 pt resize gutters (`bar.css:195-204`).
        const areaW = Math.max(1, Math.floor(props.width - 14));
        const areaH = Math.max(1, Math.floor(props.height - 81 - 14));
        const wNum = d ? d.width : areaW;
        const hNum = d ? d.height : areaH;
        const wStr = draftTab === tab.Id && draftW != null ? draftW : String(wNum);
        const hStr = draftTab === tab.Id && draftH != null ? draftH : String(hNum);
        const invalidW = validDimension(wStr) == null;
        const invalidH = validDimension(hStr) == null;
        const invalid = invalidW || invalidH;

        if (!widthEd.Focused() && widthEd.Text() !== wStr) {
            widthEd.SetText(wStr);
        }
        if (!heightEd.Focused() && heightEd.Text() !== hStr) {
            heightEd.SetText(hStr);
        }

        const selected = d ? (d.preset || "custom") : null;
        const presetLabel = selected === "custom" ? t("custom") : selected ? t(`device.${selected}`) : t("responsive");
        const eff = effectiveScale(d, props.width - 14, props.height - 81 - 14);
        const scalePct = Math.floor(eff * 100 + 0.5);
        const scaleLabel = d && d.scale != null
            ? i18n.T("zoom.percent", { percent: Math.floor(d.scale * 100 + 0.5) })
            : eff < 0.01 ? t("fitBelowOne")
            : t("fitPercent", { percent: scalePct });

        const presetOpen = popover.IsOpen("viewport-preset");
        const presetBtn = ui.row({
            key: "browser-device-preset",
            role: "button",
            label: t("preset"),
            help: presetLabel,
            h: 24,
            pl: 8,
            pr: 4,
            gap: 4,
            radius: 4,
            align: "center",
            fill: presetOpen ? "surface-press" : undefined,
            hover: !zoomed && !presetOpen ? "surface-hover" : undefined,
            press: !zoomed ? "surface-press" : undefined,
            hoverTransition: "instant",
            opacity: zoomed ? 0.5 : undefined,
            onPress: !zoomed ? view.Handler(() => {
                popover.Toggle({
                    id: "viewport-preset",
                    anchorKey: "browser-device-preset",
                    side: "bottom",
                    align: "start",
                    gap: 4,
                    data: { tabId: tab.Id, selected, paneW: props.width },
                });
            }) : undefined,
        }, [
            ui.text(presetLabel, { size: 13, weight: "medium", lineHeight: 16, tracking: -0.04, noWrap: true, color: "text-chrome", truncate: true, shrink: true, minW: 0 }),
            ui.icon("viewport-chevron", { size: 16, color: "icon-weak" }),
        ]);

        const scaleOpen = popover.IsOpen("viewport-scale");
        const scaleBtn = ui.row({
            key: "browser-device-scale",
            role: "button",
            label: t("scale"),
            help: scaleLabel,
            h: 24,
            pl: 8,
            pr: 4,
            gap: 4,
            radius: 4,
            align: "center",
            fill: scaleOpen ? "surface-press" : undefined,
            hover: !zoomed && !scaleOpen ? "surface-hover" : undefined,
            press: !zoomed ? "surface-press" : undefined,
            hoverTransition: "instant",
            opacity: zoomed ? 0.5 : undefined,
            onPress: !zoomed ? view.Handler(() => {
                popover.Toggle({
                    id: "viewport-scale",
                    anchorKey: "browser-device-scale",
                    side: "bottom",
                    align: "end",
                    gap: 4,
                    data: { tabId: tab.Id, scale: d ? d.scale : null, autoW: areaW, autoH: areaH },
                });
            }) : undefined,
        }, [
            ui.text(scaleLabel, { size: 13, weight: "regular", lineHeight: 16, tracking: -0.04, noWrap: true, color: "text-faint" }),
            ui.icon("viewport-chevron", { size: 16, color: "icon-weak" }),
        ]);

        const rotateEnabled = !invalid && !zoomed;
        const rotateBtn = ui.iconButton({
            key: "browser-device-rotate",
            icon: "viewport-rotate",
            variant: "ghost-muted",
            size: "small",
            label: t("rotate"),
            help: t("rotate"),
            helpSide: "top",
            disabled: !rotateEnabled,
            onPress: rotateEnabled ? view.Handler(() => {
                const nextW = validDimension(hStr) ?? hNum;
                const nextH = validDimension(wStr) ?? wNum;
                clearDraft();
                const nextViewport = d ? { ...d } : { width: nextW, height: nextH, profile: "desktop" };
                nextViewport.width = nextW;
                nextViewport.height = nextH;
                tab.SetViewport(nextViewport);
                refresh();
            }) : undefined,
        });

        function dimBox(key, ed, val, isInvalid, ariaLabel) {
            const editing = ed.Focused() && !zoomed;
            const body = editing
                ? ui.field({
                    key: `${key}-input`,
                    editor: ed,
                    variant: "bare",
                    dir: "ltr",
                    disabled: zoomed,
                    label: ariaLabel,
                    grow: 1,
                })
                : ui.text(val, {
                    size: 13,
                    weight: "regular",
                    lineHeight: 16,
                    tabular: true,
                    noWrap: true,
                    color: isInvalid && !zoomed ? "status-danger" : "text-chrome",
                });
            return ui.row({
                key,
                role: editing ? undefined : "button",
                label: ariaLabel,
                dir: "ltr",
                w: 50,
                h: 24,
                px: editing ? 6 : 4,
                radius: 6,
                center: !editing,
                align: "center",
                fill: "bg-base",
                shadow: editing || (isInvalid && !zoomed) ? undefined : "raised",
                border: isInvalid && !zoomed
                    ? "status-danger"
                    : editing ? "border-focus"
                    : undefined,
                borderWidth: editing || (isInvalid && !zoomed) ? 1 : undefined,
                opacity: zoomed ? 0.5 : undefined,
                onPress: !zoomed && !editing ? view.Handler(() => {
                    ed.Focus();
                    refresh();
                }) : undefined,
            }, [body]);
        }

        const dimGroup = ui.row({ role: "group", label: t("dimensions"), gap: 6, align: "center" }, [
            dimBox("browser-viewport-width", widthEd, wStr, invalidW, t("width")),
            ui.text("×", { size: 13, color: "text-faint", noWrap: true }),
            dimBox("browser-viewport-height", heightEd, hStr, invalidH, t("height")),
        ]);

        const controlsRow = ui.row({ w: "full", minH: 35, px: 6, py: 5, gap: 12, align: "center", justify: "center", wrap: true }, [
            presetBtn,
            dimGroup,
            ui.row({ gap: 6, align: "center" }, [scaleBtn, rotateBtn]),
        ]);

        const rows = [controlsRow];
        if (zoomed) {
            rows.push(ui.row({ key: "browser-viewport-zoom-notice", role: "status", w: "full", px: 12, pb: 6, gap: 8, align: "center", justify: "center" }, [
                ui.text(t("zoomPrompt"), { size: 12, lineHeight: 16, color: "text-muted" }),
                ui.button({
                    key: "browser-viewport-reset-zoom",
                    text: i18n.T("zoom.reset"),
                    size: "small",
                    variant: "ghost",
                    onPress: view.Handler(() => {
                        tab.SetZoom("reset");
                    }),
                }),
            ]));
        } else if (invalid) {
            rows.push(ui.row({ key: "browser-viewport-invalid", role: "status", w: "full", px: 12, pb: 6, gap: 8, align: "center", justify: "center" }, [
                ui.text(t("invalid"), { size: 12, lineHeight: 16, color: "status-danger" }),
            ]));
        }

        return ui.col({ key: "browser-device-toolbar", role: "region", label: t("label"), w: "full", fill: "bg-base" }, [
            ui.col({ w: "full" }, rows),
            ui.col({ w: "full", h: 1, fill: "border-weak" }),
        ]);
    }

    return { isOpen, toggle, render };
};
