// What a viewer shows for each state of its file: a centred loader while it reads and opens
// (`renderer.tsx`'s Suspense fallback), the file view's binary placeholder with why
// (`artifact-view.tsx` `ArtifactBinary`), or the file: pages for a document or deck, a sheet and
// its tabs for a workbook (`spreadsheet.tsx` `SpreadsheetWorkbook`).

const ui = require("@opencode/ui");

const view = {};

// A size as Desktop's file view writes one (`formatBytes`): 512 bytes, 12.3 kB, 4 MB.
view.bytes = function (i18n, size) {
    const units = ["kB", "MB", "GB"];
    const index = size > 0 ? Math.min(3, Math.floor(Math.log10(size) / 3)) : 0;
    if (index === 0) {
        return `${i18n.Number(size, { maxFraction: 0 })} ${size === 1 ? "byte" : "bytes"}`;
    }
    const value = size / Math.pow(1000, index);
    return `${i18n.Number(value, { maxFraction: value >= 100 ? 0 : 1 })} ${units[index - 1]}`;
};

view.loading = function () {
    return ui.col({ key: "office-loading", w: "full", grow: 1, minH: 0, center: true }, [ui.loader()]);
};

view.binary = function (services, path, size, reason) {
    const match = path.match(/[^/\\]+$/);
    const name = match ? match[0] : path;
    const i18n = services.I18n;
    // `text-13-regular` names no style, so the lines keep the 24 px they inherit.
    const text = { size: 13, lineHeight: 24, color: "text-weak" };
    const children = [
        ui.icon(`file:${name}`, { size: 32, color: "text-weak" }),
        ui.text(name, { size: 14, weight: "medium", lineHeight: 21, color: "text-strong" }),
        ui.text(i18n.T("view.binary", { size: view.bytes(i18n, size) }), text),
    ];
    if (reason) {
        children.push(ui.text(i18n.T(reason), text));
    }
    return ui.col(
        { key: "office-binary", w: "full", grow: 1, minH: 0, pad: 24, gap: 12, center: true, fill: "surface-1" },
        children
    );
};

view.pages = function (services, document) {
    const i18n = services.I18n;
    const slides = document.kind === "pptx";
    return ui.officePages({
        key: "office-pages",
        w: "full",
        grow: 1,
        minH: 0,
        document,
        labels: {
            page: slides ? i18n.T("slide", { number: "{{number}}" }) : i18n.T("page", { number: "{{number}}" }),
            hiddenSlide: i18n.T("hiddenSlide"),
            failed: slides ? i18n.T("slideFailed") : i18n.T("document.pageFailed"),
            speakerNotes: i18n.T("speakerNotes"),
            layoutFailed: i18n.T("document.layoutFailed"),
        },
    });
};

// A workbook: its sheet, and under it the tabs when it has more than one.
// `active` is 1-based per Contract 1.15 (`Office.Sheet` / `Office.SetSheet`), while
// `document.sheets` is a 0-based JS array.
view.workbook = function (services, v, document, active, pick) {
    const tabs = [];
    if (document.sheets.length > 1) {
        for (let i = 0; i < document.sheets.length; i++) {
            const index = i + 1;
            const name = document.sheets[i];
            const selected = index === active;
            const rowProps = {
                key: `office-sheet-tab-${index}`,
                role: "tab",
                label: name,
                selected,
                h: 28,
                px: 10,
                radius: 6,
                center: true,
                hover: "surface-2",
                hoverTransition: "instant",
                onPress: v.Handler(() => {
                    pick(index);
                }),
            };
            if (selected) {
                rowProps.fill = "surface-2";
            }
            tabs.push(
                ui.row(rowProps, [
                    ui.text(name, {
                        size: 13,
                        lineHeight: 20,
                        color: selected ? "text-strong" : "text-weak",
                        noWrap: true,
                    }),
                ])
            );
        }
    }
    const children = [
        // The grid's `border-t border-v2-border-border-muted`.
        ui.divider(),
        ui.officeSheet({
            key: `office-sheet-${active}`,
            w: "full",
            grow: 1,
            minH: 0,
            document,
            labels: {
                name: document.sheets[active - 1],
                copyTooLarge: services.I18n.T("sheet.copyTooLarge"),
                copyFailed: services.I18n.T("sheet.copyFailed"),
            },
        }),
    ];
    // The tabs' `h-9 border-t`: 36 tall with its rule inside.
    if (tabs.length > 0) {
        children.push(
            ui.col({ key: "office-sheet-tabs-bar", w: "full", h: 36 }, [
                ui.divider(),
                ui.row(
                    {
                        key: "office-sheet-tabs",
                        role: "group",
                        label: services.I18n.T("sheet.tabs"),
                        w: "full",
                        grow: 1,
                        minH: 0,
                        px: 8,
                        gap: 4,
                        align: "center",
                        scrollX: true,
                    },
                    tabs
                ),
            ])
        );
    }
    // On the file view's layer-01, as Desktop's workbook sits (its rules and tabs are drawn over it).
    return ui.col({ key: "office-workbook", w: "full", grow: 1, minH: 0, fill: "surface-1" }, children);
};

view.stage = function (services, v, path, file, active, pick) {
    const status = file.status;
    if (status.kind === "reading") {
        return view.loading();
    } else if (status.kind === "binary") {
        return view.binary(services, path, status.size, status.reason);
    } else if (status.document.kind === "xlsx") {
        return view.workbook(services, v, status.document, active, pick);
    }
    return view.pages(services, status.document);
};

module.exports = view;
