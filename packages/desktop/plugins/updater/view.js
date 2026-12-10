// What the Updater plugin draws: Preferences > Updates (`section.tsx`) and the release
// highlights after an update (`whats-new.tsx`).

const ui = require("@opencode/ui");

const view = {};

// Preferences > Updates: Release notes, desktop automatic checks (opencode#68277), macOS/Windows
// opt-in Install updates on quit (opencode#66501), and Check for updates.
view.section = function (i18n, v, input) {
    const rows = [
        ui.settingsRow(
            {
                id: "settings-release-notes",
                title: i18n.T("releaseNotes.title"),
                description: i18n.T("releaseNotes.description"),
            },
            ui.switch({
                key: "release-notes-switch",
                label: i18n.T("releaseNotes.title"),
                checked: input.releaseNotes,
                onChange: (event) => {
                    input.toggle(event.checked === true);
                },
            })
        ),
    ];
    if (input.showAutoCheck) {
        rows.push(
            ui.settingsRow(
                {
                    id: "settings-auto-check",
                    title: i18n.T("autoCheck.title"),
                    description: i18n.T("autoCheck.description"),
                },
                ui.switch({
                    key: "auto-check-switch",
                    label: i18n.T("autoCheck.title"),
                    disabled: input.autoCheckDisabled,
                    checked: input.autoCheckDisabled ? false : input.autoCheck,
                    onChange: (event) => {
                        input.toggleAutoCheck(event.checked === true);
                    },
                })
            )
        );
    }
    if (input.showInstallOnQuit) {
        rows.push(
            ui.settingsRow(
                {
                    id: "settings-install-on-quit",
                    title: i18n.T("installOnQuit.title"),
                    description: i18n.T("installOnQuit.description"),
                },
                ui.switch({
                    key: "install-on-quit-switch",
                    label: i18n.T("installOnQuit.title"),
                    disabled: input.installOnQuitDisabled,
                    checked: input.installOnQuitDisabled ? false : input.installOnQuit,
                    onChange: (event) => {
                        input.toggleInstallOnQuit(event.checked === true);
                    },
                })
            )
        );
    }
    // While a check or download runs: the button's loader, the step and its percent in the
    // description, and a 3 pt bar under the button.
    const button = ui.button({
        key: "check-updates-button",
        text: i18n.T(input.label),
        disabled: !input.enabled,
        loading: input.busy === true,
        onPress: input.run,
    });
    const control =
        input.progress != null
            ? ui.col({ key: "check-updates-control", gap: 6, align: "end" }, [
                  button,
                  ui.box({ key: "check-updates-progress", w: 120, h: 3, radius: 1.5, fill: "surface-4", clip: true }, [
                      ui.box({ w: `${Math.round(Math.max(0, Math.min(1, input.progress)) * 100)}%`, h: "full", fill: "icon-base" }),
                  ]),
              ])
            : button;
    rows.push(
        ui.settingsRow(
            {
                id: "settings-check-updates",
                title: i18n.T("check.title"),
                description: input.progressLine || i18n.T(input.description || "check.description"),
            },
            control
        )
    );
    return ui.settingsList({ key: "settings-updates", title: i18n.T("section.title") }, rows);
};

// The release highlights after an update: one at a time, Next until the
// last, then Get started; Don't show these in the future turns release notes off.
view.highlights = function (i18n, v, input) {
    const total = input.highlights.length;
    const index = total > 0 ? Math.min(total - 1, Math.max(0, input.index)) : 0;
    const feature = input.highlights[index];
    const last = index >= total - 1;
    const dots = [];
    // `bg-icon-strong-base` and `bg-icon-weak-base`, Desktop's v1 icon tokens, which no semantic
    // token names: as its default theme resolves them in each scheme.
    const strong = input.dark ? ui.hex("#ede8e4") : ui.hex("#1d1917");
    const weak = input.dark ? ui.hex("#343434") : ui.hex("#c7c7c7");
    if (total > 1) {
        for (let i = 0; i < total; i++) {
            const current = i === index;
            dots.push(
                ui.row(
                    {
                        key: `dot-${i + 1}`,
                        role: "button",
                        label: `${i + 1}`,
                        w: current ? 32 : 12,
                        h: 24,
                        align: "center",
                        onPress: () => {
                            input.go(i);
                        },
                    },
                    [ui.box({ w: "full", h: 2, radius: 1, fill: current ? strong : weak })]
                )
            );
        }
    }
    // The feature's picture or video, edge to edge on the right (`whats-new.tsx` media): on the
    // faint surface tint, covering its box, its outer corners rounded 12.
    const media = [];
    if (feature && feature.media) {
        const m = feature.media;
        const label = m.alt || feature.title || i18n.T("releaseNotes.media.alt");
        // `bg-surface-base`: Desktop's `--surface-base`, 3.1 % black, or white in dark
        // (`theme.css:99`, `:370`), which no semantic token names.
        const tint = input.dark ? ui.hex("#ffffff08") : ui.hex("#00000008");
        media.push(
            ui.box(
                {
                    key: `release-media-${index + 1}`,
                    grow: 1,
                    minW: 0,
                    h: "full",
                    fill: tint,
                    clip: true,
                    corners: [0, 12, 12, 0],
                },
                [
                    m.type === "image"
                        ? ui.image({ key: "release-media-image", src: m.src, w: "full", h: "full", fit: "cover", label })
                        : ui.video({ key: "release-media-video", src: m.src, w: "full", h: "full", fit: "cover", label }),
                ]
            )
        );
    }
    // One button that becomes Get started on the last page, so the focus it takes as
    // the dialog opens stays on it (`whats-new.tsx:239-247`, opencode#66340).
    const primaryProps = {
        key: "release-primary",
        text: i18n.T(last ? "releaseNotes.action.getStarted" : "releaseNotes.action.next"),
        size: "large",
        autofocus: true,
        onPress: () => {
            if (last) {
                input.close();
            } else {
                input.go(index + 1);
            }
        },
    };
    if (last) {
        primaryProps.variant = "contrast";
    }
    const footerChildren = [
        ui.col({ gap: 12, align: "start" }, [
            ui.button(primaryProps),
            ui.button({
                key: "release-hide",
                text: i18n.T("releaseNotes.action.hideFuture"),
                variant: "ghost",
                size: "small",
                onPress: input.disable,
            }),
        ]),
    ];
    if (dots.length > 0) {
        footerChildren.push(ui.row({ gap: 6, my: -10, align: "center" }, dots));
    }
    // `text-16-medium` and `text-14-regular`: 180 % line height.
    const text = ui.col({ key: "release-text", grow: 1, minW: 0, h: "full", pad: 32 }, [
        ui.col({ gap: 8, pt: 88 }, [
            ui.text(feature ? feature.title : "", {
                size: 16,
                weight: 530,
                lineHeight: 28.8,
                color: "text-strong",
                wrap: true,
            }),
            ui.text(feature ? feature.description : "", {
                size: 14,
                weight: 440,
                lineHeight: 25.2,
                color: "text-base",
                wrap: true,
            }),
        ]),
        ui.spacer(),
        ui.col({ gap: 48 }, footerChildren),
    ]);
    // Desktop's dialog is `size="large"` (`whats-new.tsx`): the text and the picture share its
    // width (`flex-1 p-8` beside `flex-1`) and fill its height.
    return ui.row({ key: "release-notes", w: "full", h: "full", clip: true }, [text, ...media]);
};

module.exports = view;
