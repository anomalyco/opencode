// What the Updater plugin draws: Preferences > Updates (`section.tsx`) and the release
// highlights after an update (`whats-new.tsx`).

const ui = require("@opencode/ui");

const view = {};

// Preferences > Updates: Release notes, desktop automatic checks (opencode#68277), desktop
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
    // While a check or download runs: show the button's loader only when progress is
    // indeterminate, and pin a full-width 3 pt rail directly beneath the button so its
    // vertical alignment stays locked with the row's resting layout.
    const hasProgress = input.progress != null;
    const button = ui.button({
        key: "check-updates-button",
        text: i18n.T(input.label),
        disabled: !input.enabled,
        loading: input.busy === true && !hasProgress,
        onPress: input.run,
    });
    const control = hasProgress
        ? ui.box({ key: "check-updates-control" }, [
              button,
              ui.box(
                  {
                      key: "check-updates-progress",
                      pin: { left: 0, right: 0, bottom: -9 },
                      h: 3,
                      radius: 1.5,
                      fill: "surface-3",
                      clip: 1.5,
                  },
                  [
                      ui.box({
                          key: "check-updates-progress-fill",
                          w: `${(Math.max(0, Math.min(1, input.progress)) * 100).toFixed(1)}%`,
                          h: "full",
                          radius: 1.5,
                          fill: "icon-base",
                      }),
                  ]
              ),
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

// The release highlights after an update: all entries in one vertical scrollable changelog,
// rendering media only on entries that carry one, with a real opt-out checkbox and Close button.
view.highlights = function (i18n, v, input) {
    const highlights = Array.isArray(input.highlights) ? input.highlights : [];
    const failedMedia = input.failedMedia || null;
    const rows = [];

    for (let i = 0; i < highlights.length; i++) {
        const feature = highlights[i];
        if (!feature) {
            continue;
        }
        if (rows.length > 0) {
            rows.push(ui.divider({ key: `release-divider-${i}`, shrink: false }));
        }
        const itemChildren = [
            ui.text(feature.title || "", {
                key: `release-title-${i + 1}`,
                size: 14,
                weight: "semibold",
                lineHeight: 20,
                tracking: -0.04,
                color: "text-strong",
                wrap: true,
                w: "full",
            }),
        ];
        if (feature.description) {
            itemChildren.push(
                ui.text(feature.description, {
                    key: `release-desc-${i + 1}`,
                    size: 13,
                    weight: "regular",
                    lineHeight: 20,
                    tracking: -0.04,
                    color: "text-base",
                    wrap: true,
                    w: "full",
                })
            );
        }
        const m = feature.media;
        if (m && (m.type === "image" || m.type === "video") && !(failedMedia && failedMedia[i])) {
            const label = m.alt || feature.title || i18n.T("releaseNotes.media.alt");
            itemChildren.push(
                ui.box(
                    {
                        key: `release-media-${i + 1}`,
                        w: "full",
                        h: 252,
                        mt: 8,
                        shrink: false,
                        radius: 6,
                        fill: "surface-1",
                        border: "border-weak",
                        borderWidth: 0.5,
                        clip: true,
                    },
                    [
                        m.type === "image"
                            ? ui.image({
                                  key: `release-media-image-${i + 1}`,
                                  src: m.src,
                                  w: "full",
                                  h: "full",
                                  fit: "cover",
                                  label,
                              })
                            : ui.video({
                                  key: `release-media-video-${i + 1}`,
                                  src: m.src,
                                  w: "full",
                                  h: "full",
                                  fit: "cover",
                                  label,
                              }),
                    ]
                )
            );
        }
        rows.push(
            ui.col(
                {
                    key: `release-item-${i + 1}`,
                    w: "full",
                    minW: 0,
                    shrink: false,
                    py: 12,
                    gap: 4,
                },
                itemChildren
            )
        );
    }

    return ui.col({ key: "release-notes", w: "full", shrink: true, minH: 0 }, [
        ui.dialogHeader({
            key: "release-header",
            title: i18n.T("releaseNotes.title"),
            closeLabel: i18n.T("common.close"),
            wrapTitle: false,
            shrink: false,
        }),
        ui.divider({ key: "release-header-divider", shrink: false }),
        ui.col(
            {
                key: "release-list",
                w: "full",
                shrink: true,
                minH: 0,
                scrollY: true,
                px: 16,
                py: 4,
            },
            rows
        ),
        ui.divider({ key: "release-footer-divider", shrink: false }),
        ui.row(
            {
                key: "release-footer",
                w: "full",
                px: 16,
                py: 12,
                gap: 12,
                justify: "between",
                align: "center",
                shrink: false,
            },
            [
                ui.checkbox({
                    key: "release-hide",
                    text: i18n.T("releaseNotes.action.hideFuture"),
                    checked: input.hidden === true,
                    shrink: true,
                    minW: 0,
                    onChange: (event) => {
                        if (typeof input.setHidden === "function") {
                            input.setHidden(event.checked === true);
                        } else if (event.checked === true && typeof input.disable === "function") {
                            input.disable();
                        }
                    },
                }),
                ui.button({
                    key: "release-primary",
                    text: i18n.T("common.close"),
                    variant: "contrast",
                    autofocus: true,
                    shrink: false,
                    onPress: input.close,
                }),
            ]
        ),
    ]);
};

module.exports = view;
