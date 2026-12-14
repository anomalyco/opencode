// Settings > Browser matching upstream `packages/gui-plugins/src/browser/settings.tsx`,
// `settings-view.ts`, `UP-108` (#65095), and `UP-111` (#65101):
// - Persists user preferences under `plugin.browser/preferences` without altering existing keys
//   (`history`, `rune.siteZoom`, `rune.sitePermissions`).
// - Capability-gates sections whose engine side is owned by WS-1 / WS-9 (`import`, `extensions`,
//   `remoteSignIns`, `cookieFile`) so nothing broken or stubbed is ever shown.
// - Collapsible `Advanced` section automatically expands when Settings search targets an entry
//   inside it, without mutating the stored `advanced` preference.

const ui = require("@opencode/ui");
const hostDisplay = require("./host_display");

const settings = {};

// Search entries whose rows live inside the collapsible Advanced disclosure (`settings-view.ts`).
const ADVANCED_ENTRIES = Object.freeze({
    "settings-browser-remote": true,
    "settings-browser-agent-pages": true,
    "settings-browser-sites": true,
    "settings-browser-cookies": true,
});

settings.advancedOpen = function (stored, target, closedOver) {
    if (stored) {
        return true;
    }
    if (target != null && target !== closedOver && ADVANCED_ENTRIES[target] === true) {
        return true;
    }
    return false;
};

// `settings.tsx` `Note`: 12 / 16 in the faint ink, under a section's card.
const NOTE = Object.freeze({ size: 12, weight: "regular", lineHeight: 16, color: "text-faint", wrap: true });
const MUTED = Object.freeze({ size: 13, weight: "regular", lineHeight: 20, color: "text-muted", wrap: true });
// `.settings-section-title`, as the Advanced heading's text.
const HEADING = Object.freeze({ size: 13, weight: "medium", lineHeight: 16, color: "text-chrome", noWrap: true });
// A settings row's title (`SettingsRow`), for rows that draw their own subject.
const ROW_TITLE = Object.freeze({ size: 13, weight: "medium", lineHeight: 16, tracking: -0.04, color: "text-chrome", truncate: true });

const SUBLINE = Object.freeze({ size: 13, weight: "regular", lineHeight: 20, color: "text-muted", wrap: true });

function mergeText(content, base, extra) {
    const props = { ...base };
    if (extra != null) {
        for (const [k, v] of Object.entries(extra)) {
            if (v !== undefined && v !== null) {
                props[k] = v;
            }
        }
    }
    return ui.text(content, props);
}

// Official's summary names the remote-server and cookie-file rows too; it is shown only once both exist.
function advancedSummary(i18n, caps) {
    if (caps.remoteSignIns && caps.cookieFile) {
        return i18n.T("settings.advanced.summary");
    }
    return i18n.T("settings.advanced.summary.local");
}

// `choices.tsx` `Glyph`: the browser's own icon at 20 pt (`size-5`, square), or a 20 pt box holding
// a muted 16 pt icon where it has none.
function glyph(name, image) {
    const fallback = ui.row({ w: 20, h: 20, center: true, shrink: false }, [
        ui.icon(name, { size: 16, color: "icon-weak" }),
    ]);
    if (image != null) {
        return ui.image({ image, w: 20, h: 20, fit: "contain", shrink: false }, fallback);
    }
    return fallback;
}

// `settings.tsx` `Identity` in a row of its own: the icon, the name with an optional aside as a
// badge on its line (`settings.tsx:887-895`), and under them a detail or what the last action did.
// Search reveals it by `id`.
function identityRow(key, id, icon, image, name, aside, detail, control) {
    const line = [mergeText(name, ROW_TITLE, { shrink: true, minW: 0 })];
    if (aside != null) {
        line.push(ui.badge({ text: aside }));
    }
    const words = [ui.row({ gap: 6, align: "center", minW: 0 }, line)];
    if (detail != null) {
        words.push(mergeText(detail.text, SUBLINE, {
            role: detail.error ? "alert" : (detail.live ? "status" : undefined),
            color: detail.error ? "status-danger" : "text-muted",
        }));
    }
    const items = [
        ui.row({ grow: 1, shrink: true, minW: 0, gap: 12, align: "center" }, [
            glyph(icon, image),
            ui.col({ grow: 1, shrink: true, minW: 0, gap: 4 }, words),
        ]),
    ];
    if (control != null) {
        items.push(control);
    }
    return ui.row({ key: id != null ? `setting-${id}` : key, w: "full", gap: 16, py: 20, align: "center" }, items);
}

// A row holding only muted words, as official's empty states (`Muted` titles).
function mutedRow(id, words) {
    return ui.row({ key: `setting-${id}`, w: "full", py: 20 }, [
        ui.text(words, MUTED),
    ]);
}

function permissionName(i18n, kind) {
    const key = `settings.sites.permission.${kind}`;
    const translated = i18n.T(key);
    return translated !== key ? translated : kind;
}

// Stateful page renderer holding ephemeral visit state (`closedOver` search target).
settings.create = function (env, refresh) {
    let closedOver = null;

    function render(view, props) {
        const i18n = env.I18n;
        const caps = env.capabilities();
        if (!caps.available) {
            return ui.col({ key: "settings-browser-page", w: "full", gap: 16 }, [
                ui.settingsList({ key: "settings-browser-unavailable" }, [
                    ui.row({ w: "full", px: 16, py: 12 }, [
                        ui.text(i18n.T("settings.unavailable"), MUTED),
                    ]),
                ]),
            ]);
        }

        const prefs = env.preferences();
        const target = props.target;
        const isAdvanced = settings.advancedOpen(prefs.advanced, target, closedOver);
        const sections = [];

        // 1. Import from another browser (user-explicit read-only history import + optional WS-1 cookie import)
        if (caps.import) {
            const customImport = env.renderImport ? env.renderImport(view) : null;
            if (customImport != null) {
                sections.push(customImport);
            } else {
                // `settings.tsx:88-129`: one row per detected browser profile, the browser used last first.
                const rows = [];
                for (const browser of env.importSources()) {
                    for (const prof of browser.profiles) {
                        const idx = rows.length + 1;
                        const bid = browser.id;
                        const pid = prof.id;
                        rows.push(identityRow(
                            `import-source-${idx}`,
                            idx === 1 ? "settings-browser-import" : null,
                            "outline-globe",
                            env.importIcon(bid),
                            browser.name,
                            browser.profiles.length > 1 ? prof.name : null,
                            env.importMessage(bid, pid),
                            ui.button({
                                key: `import-source-btn-${idx}`,
                                text: i18n.T("settings.import.open"),
                                size: "small",
                                variant: "neutral",
                                onPress: () => {
                                    env.openImport(bid, pid);
                                },
                            })
                        ));
                    }
                }
                // `settings.tsx:151`: said only once the browsers are listed, not while they are.
                if (rows.length === 0 && env.importSourcesLoaded()) {
                    rows.push(mutedRow("settings-browser-import", i18n.T("settings.import.none")));
                }
                sections.push(ui.settingsList({
                    key: "settings-browser-import-section",
                    title: i18n.T("settings.import.title"),
                }, rows));
            }
        }

        // 2. Extensions (shown when WS-9's extensions capability is active)
        if (caps.extensions && env.renderExtensions) {
            const extNode = env.renderExtensions(view);
            if (extNode != null) {
                sections.push(extNode);
            }
        }

        // 3. Open links in (`settings-browser-links`): where a clicked link opens, kept as the `links` boolean.
        // `settings.tsx:185-194`: an inline `Select` of OpenCode and Default browser. Official passes
        // `SETTING_COLUMN` (`w-28`, `settings.tsx:409-410`), which loses to the unlayered
        // `packages/ui/src/forms/select/select.css:193-195` (`width: fit-content; max-width: 100%`), so
        // the trigger sizes to its label; a 112 wrapper here truncated "Default browser" to "Default br…".
        const linksOpenCode = i18n.T("settings.links.opencode");
        const linksSystem = i18n.T("settings.links.system");
        const linksLabel = i18n.T("settings.links.title");
        sections.push(ui.settingsList({ key: "settings-browser-links-section" }, [
            ui.settingsRow(
                {
                    id: "settings-browser-links",
                    title: linksLabel,
                    description: i18n.T("settings.links.description"),
                },
                ui.row({
                    key: "settings-browser-links-select",
                    role: "button",
                    label: linksLabel,
                    h: 24,
                    py: 4,
                    pl: 8,
                    pr: 4,
                    gap: 4,
                    radius: 4,
                    align: "center",
                    hover: "surface-hover",
                    press: "surface-press",
                    hoverTransition: "instant",
                    shrink: true,
                    minW: 0,
                    menuTrigger: true,
                    onPress: async () => {
                        const picked = await env.Menu.OpenAsync({
                            anchorKey: "settings-browser-links-select",
                            label: linksLabel,
                            align: "end",
                            minWidth: 160,
                            items: [
                                { id: "opencode", title: linksOpenCode, checked: prefs.links },
                                { id: "system", title: linksSystem, checked: !prefs.links },
                            ],
                        });
                        if ((picked === "opencode" || picked === "system") && (picked === "opencode") !== prefs.links) {
                            env.updatePreferences({ links: picked === "opencode" });
                        }
                    },
                }, [
                    ui.text(prefs.links ? linksOpenCode : linksSystem, {
                        size: 13,
                        weight: "medium",
                        lineHeight: 16,
                        color: "text-chrome",
                        truncate: true,
                        shrink: true,
                        minW: 0,
                    }),
                    ui.icon("select-chevron", { size: 16, color: "icon-weak" }),
                ])
            ),
        ]));

        // Sound: whether pages the agent opens start muted, and whether pages whose tab isn't
        // shown play without sound. A tab's own speaker mutes or unmutes it.
        const soundRow = (id, pref, name) => ui.settingsRow(
            {
                id,
                title: i18n.T(`settings.sound.${name}.title`),
                description: i18n.T(`settings.sound.${name}.description`),
            },
            ui.switch({
                key: `${id}-switch`,
                label: i18n.T(`settings.sound.${name}.title`),
                checked: prefs[pref] === true,
                onChange: (event) => {
                    env.updatePreferences({ [pref]: event != null && event.checked === true });
                },
            })
        );
        sections.push(ui.settingsList({ key: "settings-browser-sound-section", title: i18n.T("settings.sound.title") }, [
            soundRow("settings-browser-mute-agent", "muteAgent", "muteAgent"),
            soundRow("settings-browser-mute-hidden", "muteHidden", "muteHidden"),
        ]));

        // 4. Collapsible Advanced disclosure heading (`settings.tsx:172-198`)
        const disclosureItems = [
            ui.text(i18n.T("settings.advanced"), HEADING),
        ];
        if (!isAdvanced) {
            disclosureItems.push(ui.text(advancedSummary(i18n, caps), {
                size: 13,
                weight: "regular",
                lineHeight: 16,
                color: "text-muted",
                ml: 8,
                truncate: true,
                shrink: true,
                minW: 0,
            }));
        }
        // `ADVANCED_CHEVRON`: the heading's own ink at 40%, ending the line's text.
        disclosureItems.push(ui.icon(isAdvanced ? "outline-chevron-down" : "outline-chevron-right", {
            size: 16,
            color: "text-chrome",
            opacity: 0.4,
        }));
        // `settings.tsx:171-197`: a section heading with no card and no fill that is a button.
        sections.push(ui.row({
            key: "settings-browser-advanced",
            role: "button",
            label: i18n.T("settings.advanced"),
            w: "full",
            gap: 4,
            radius: 4,
            align: "center",
            onPress: () => {
                const nextOpen = !isAdvanced;
                closedOver = nextOpen ? null : target;
                env.updatePreferences({ advanced: nextOpen });
                refresh();
            },
        }, disclosureItems));

        if (isAdvanced) {
            // 4a. Behavior rows (Remote sign-in sharing if capable + Agent pages toggle)
            const advRows = [];
            if (caps.remoteSignIns && env.remoteSignInsEnabled && env.setRemoteSignIns) {
                // `settings.tsx:200-212`: first row of the Advanced card.
                const shared = env.remoteSignInsEnabled();
                advRows.push(ui.settingsRow(
                    {
                        id: "settings-browser-remote",
                        title: i18n.T("settings.remote.title"),
                        description: i18n.T("settings.remote.description"),
                    },
                    ui.switch({
                        key: "settings-browser-remote-switch",
                        label: i18n.T("settings.remote.title"),
                        checked: shared === true,
                        disabled: shared == null,
                        onChange: (event) => {
                            if (env.setRemoteSignIns) {
                                env.setRemoteSignIns(event != null && event.checked === true);
                            }
                        },
                    })
                ));
            }
            advRows.push(ui.settingsRow(
                {
                    id: "settings-browser-agent-pages",
                    title: i18n.T("settings.agentPages.title"),
                    description: i18n.T("settings.agentPages.description"),
                },
                ui.switch({
                    key: "settings-browser-agent-pages-switch",
                    label: i18n.T("settings.agentPages.title"),
                    checked: prefs.agentPages,
                    onChange: (event) => {
                        env.updatePreferences({ agentPages: event != null && event.checked === true });
                    },
                })
            ));
            sections.push(ui.settingsList({ key: "settings-browser-behavior-section" }, advRows));

            // 4b. Import cookie file (`settings.tsx:230-255`): how the last import ended takes the
            // description's place, in the danger ink when it failed.
            if (caps.cookieFile && env.pickCookieFile) {
                const message = env.cookieFileMessage ? env.cookieFileMessage() : null;
                const busy = env.cookieFileBusy != null && env.cookieFileBusy();
                sections.push(ui.settingsList({ key: "settings-browser-cookie-file-section" }, [
                    ui.row({ key: "setting-settings-browser-cookie-file", w: "full", gap: 16, py: 20, align: "center" }, [
                        ui.col({ grow: 1, shrink: true, minW: 0, gap: 4 }, [
                            mergeText(i18n.T("settings.import.file.title"), ROW_TITLE, { truncate: false, wrap: true }),
                            mergeText(message != null ? message.text : i18n.T("settings.import.file.description"), SUBLINE, {
                                role: message == null ? undefined : (message.error ? "alert" : "status"),
                                color: message != null && message.error ? "status-danger" : "text-muted",
                            }),
                        ]),
                        ui.button({
                            key: "settings-browser-cookie-file-btn",
                            text: i18n.T("settings.import.file.action"),
                            size: "small",
                            variant: "neutral",
                            loading: busy,
                            disabled: busy,
                            onPress: () => {
                                if (env.pickCookieFile) {
                                    env.pickCookieFile();
                                }
                            },
                        }),
                    ]),
                ]));
            }

            // 4c. Site permissions section (`settings-browser-sites`)
            const decisions = env.sitePermissions();
            const siteRows = [];
            if (decisions.length === 0) {
                siteRows.push(mutedRow("settings-browser-sites", i18n.T("settings.sites.none")));
            } else {
                for (let i = 0; i < decisions.length; i++) {
                    const idx = i + 1;
                    const d = decisions[i];
                    const origin = d.origin;
                    const perm = d.permission;
                    const setting = d.setting;
                    let host = hostDisplay.displayHost(origin);
                    if (host === "") {
                        host = origin;
                    }
                    const permLabel = permissionName(i18n, perm);
                    const allowLabel = i18n.T("settings.sites.allow");
                    const blockLabel = i18n.T("settings.sites.block");
                    const selectKey = `site-perm-setting-${idx}`;
                    const selectLabel = i18n.T("settings.sites.setting", { permission: permLabel, site: host });
                    // `settings.tsx:339-351`: an inline `Select` (`SETTING_COLUMN`, 112 wide) of Allowed and
                    // Blocked, drawn as the kit's inline trigger (24 tall, 8 / 4 in, value then chevron).
                    const controls = ui.row({ gap: 8, align: "center" }, [
                        ui.row({ w: 112, justify: "end" }, [
                            ui.row({
                                key: selectKey,
                                role: "button",
                                label: selectLabel,
                                h: 24,
                                py: 4,
                                pl: 8,
                                pr: 4,
                                gap: 4,
                                radius: 4,
                                align: "center",
                                hover: "surface-hover",
                                press: "surface-press",
                                hoverTransition: "instant",
                                shrink: true,
                                minW: 0,
                                menuTrigger: true,
                                onPress: async () => {
                                    const picked = await env.Menu.OpenAsync({
                                        anchorKey: selectKey,
                                        label: selectLabel,
                                        align: "end",
                                        minWidth: 160,
                                        items: [
                                            { id: "allow", title: allowLabel, checked: setting === "allow" },
                                            { id: "block", title: blockLabel, checked: setting === "block" },
                                        ],
                                    });
                                    if ((picked === "allow" || picked === "block") && picked !== setting) {
                                        env.setSitePermission(origin, perm, picked);
                                    }
                                },
                            }, [
                                ui.text(setting === "allow" ? allowLabel : blockLabel, {
                                    size: 13,
                                    weight: "medium",
                                    lineHeight: 16,
                                    color: "text-chrome",
                                    truncate: true,
                                    shrink: true,
                                    minW: 0,
                                }),
                                ui.icon("select-chevron", { size: 16, color: "icon-weak" }),
                            ]),
                        ]),
                        ui.iconButton({
                            key: `site-perm-remove-${idx}`,
                            icon: "outline-trash",
                            variant: "ghost-muted",
                            size: "small",
                            label: i18n.T("settings.sites.remove", { permission: permLabel, site: host }),
                            help: i18n.T("settings.sites.remove", { permission: permLabel, site: host }),
                            onPress: () => {
                                env.removeSitePermission(origin, perm);
                            },
                        }),
                    ]);
                    // `settings.tsx:326-336`: the globe, the site, and the feature under it.
                    siteRows.push(identityRow(
                        `site-perm-${idx}`,
                        idx === 1 ? "settings-browser-sites" : null,
                        "outline-globe",
                        null,
                        host,
                        null,
                        { text: permLabel, error: false },
                        controls
                    ));
                }
            }
            // `SettingsSection` footer: the notes sit 16 under the card, 4 apart.
            const notes = [ui.text(i18n.T("settings.sites.note"), NOTE)];
            if (env.permissionRestartNote && env.permissionRestartNote()) {
                notes.push(ui.text(i18n.T("settings.sites.restartNote"), NOTE));
            }
            sections.push(ui.col({ key: "settings-browser-sites-section", w: "full", gap: 16 }, [
                ui.settingsList({ key: "settings-browser-sites-list", title: i18n.T("settings.sites.title") }, siteRows),
                ui.col({ w: "full", gap: 4 }, notes),
            ]));

            // 4d. Browser data section (`settings-browser-cookies`, UP-117 #65124 confirm before clearing):
            // how the last clear went, else the cookie count (`settings.tsx:259-268`).
            const count = env.cookieCount();
            const notice = env.clearNotice();
            const dataDesc = notice != null
                ? notice
                : (count == null ? undefined : i18n.T(count === 1 ? "settings.cookies.count.one" : "settings.cookies.count.other", { count }));
            const cookieRowProps = {
                id: "settings-browser-cookies",
                title: i18n.T("settings.cookies.title"),
            };
            if (dataDesc !== undefined) {
                cookieRowProps.description = dataDesc;
            }
            sections.push(ui.settingsList({ key: "settings-browser-data-section", title: i18n.T("settings.data.title") }, [
                ui.settingsRow(
                    cookieRowProps,
                    ui.button({
                        key: "settings-browser-clear-data",
                        text: i18n.T("settings.cookies.clear"),
                        size: "small",
                        variant: "danger",
                        loading: env.clearing(),
                        onPress: () => {
                            if (env.clearing()) {
                                return;
                            }
                            env.requestClearBrowsingData();
                        },
                    })
                ),
            ]));
        }

        // `SettingsLayout`: sections 32 apart.
        return ui.col({ key: "settings-browser-page", w: "full", gap: 32 }, sections);
    }

    return { render };
};

const DIALOG_TITLE = Object.freeze({ size: 15, weight: "medium", lineHeight: 20, color: "text-chrome", noWrap: true });

// Confirmation dialog body for Clear browsing data (`UP-117` `#65124`).
settings.renderClearConfirm = function (i18n, view, onCancel, onConfirm) {
    return ui.col({ key: "settings-browser-clear-confirm", w: "full", pad: 20, gap: 12 }, [
        ui.text(i18n.T("settings.clear.confirm.title"), DIALOG_TITLE),
        ui.text(i18n.T("settings.clear.confirm.description"), MUTED),
        ui.row({ w: "full", justify: "end", gap: 8, pt: 4 }, [
            ui.button({
                key: "settings-browser-clear-cancel",
                text: i18n.T("common.cancel"),
                size: "small",
                variant: "ghost",
                autofocus: true,
                onPress: () => {
                    onCancel();
                },
            }),
            ui.button({
                key: "settings-browser-clear-confirm-btn",
                text: i18n.T("settings.clear.confirm.action"),
                size: "small",
                variant: "danger",
                onPress: () => {
                    onConfirm();
                },
            }),
        ]),
    ]);
};

// `site-chooser.tsx:27` `ROW_HEIGHT`.
const SITE_ROW = 32;
// `site-chooser.tsx:24` `HEADING`: a group's heading, 12 at 440 on a 20 line, muted.
const GROUP_HEADING = Object.freeze({ size: 12, weight: "regular", lineHeight: 20, color: "text-muted", noWrap: true });

// "Import from <browser>" (`site-chooser.tsx:354-697`), in two groups: what comes over, as two boxes,
// "Sign-ins" and "Browsing history", and from which sites, "All sites" or "Only sites I choose"; the
// second shows the sites under it, none ticked, and the button then names how many sites it brings.
// Then Cancel and Import. Import needs at least one box; while it runs nothing can change and Import
// shows it is busy. A clean import closes the dialog and its row says so; a partial or failed one
// stays open and says why. The dialog is `tall` and fits: its top edge stays, and showing the sites
// only grows it downward, up to its size's height, where the list gives way and scrolls.
settings.renderImportDialog = function (i18n, view, title, message, boxes, busy, onBox, onImport, onClose, chooser) {
    function box(which, label, checked) {
        // `site-chooser.tsx:417-438`: each box in a 28 row, on the dialog's bg-base.
        return ui.row({ key: `settings-import-${which}-row`, w: "full", h: 28, align: "center" }, [
            ui.checkbox({
                key: `settings-import-${which}`,
                text: label,
                checked,
                surface: "base",
                disabled: busy,
                onChange: (e) => {
                    onBox(which, e != null && e.checked === true);
                },
            }),
        ]);
    }
    const single = chooser != null && chooser.single;
    const canImport = (single || boxes.signins || boxes.history) && !busy && (chooser == null || chooser.canImport);
    function doImport() {
        if (canImport) {
            onImport();
        }
    }
    // The body's groups, 16 apart (`site-chooser.tsx:378`): where it comes from, what comes over,
    // which sites, then how the last import went.
    const body = [];
    const profiles = chooser != null ? chooser.profiles : null;
    if (chooser != null && profiles != null) {
        const current = chooser.profile;
        const selectOptions = [];
        for (const option of profiles) {
            selectOptions.push({ value: option.value, label: option.label });
        }
        // `site-chooser.tsx:380-402`: "From", then the profile in Desktop's `Select` control.
        body.push(ui.row({ key: "settings-import-from", w: "full", gap: 8, align: "center" }, [
            ui.text(i18n.T("import.from"), { size: 13, weight: "regular", lineHeight: 20, color: "text-muted", noWrap: true }),
            ui.select({
                key: "settings-import-profile",
                label: i18n.T("sites.profile"),
                value: current,
                options: selectOptions,
                disabled: busy,
                shrink: true,
                minW: 0,
                onChange: (ev) => {
                    if (ev != null && typeof ev === "object" && typeof ev.value === "string" && ev.value !== current) {
                        chooser.onProfile(ev.value);
                    }
                },
            }),
        ]));
    }
    if (!single) {
        // `site-chooser.tsx:405-439`: the heading and the two boxes, 4 apart; Return on a box
        // imports, as it does on the list.
        body.push(ui.frame({
            key: "settings-import-what",
            w: "full",
            keys: ["Enter"],
            onKey: doImport,
        }, [ui.col({ key: "settings-import-what-rows", w: "full", gap: 4 }, [
            mergeText(i18n.T("import.what"), GROUP_HEADING, { key: "settings-import-what-title", role: "heading" }),
            box("signins", i18n.T("import.signins"), boxes.signins),
            box("history", i18n.T("import.history"), boxes.history),
        ])]));
    }
    if (chooser != null) {
        const group = [];
        if (!single) {
            group.push(mergeText(i18n.T("import.sites"), GROUP_HEADING, { key: "settings-import-sites-title", role: "heading" }));
            // `site-chooser.tsx:451-469`: the two choices 8 apart, 4 above and under them; "All
            // sites" names how many once the list is read. Each choice is as wide as its words
            // (`radio.css`: the item is a row of its control and label), so the row beside it
            // takes no press. Each stands in a row of its own: a choice set straight into this
            // column is laid out as wide as its ring, its words drawn outside its box.
            const allRowItems = [
                ui.radio({
                    key: "settings-import-scope-all",
                    text: i18n.T("sites.every"),
                    checked: chooser.scope === "all",
                    disabled: busy,
                    onChange: () => {
                        chooser.onScope("all");
                    },
                }),
            ];
            if (chooser.ready) {
                allRowItems.push(ui.text(i18n.Number(chooser.total), {
                    key: "settings-import-scope-count",
                    size: 13,
                    weight: "regular",
                    lineHeight: 20,
                    color: "text-muted",
                    noWrap: true,
                }));
            }
            group.push(ui.col({ key: "settings-import-scope", w: "full", py: 4, gap: 8, align: "start" }, [
                ui.row({ key: "settings-import-scope-all-row", gap: 6, align: "start" }, allRowItems),
                ui.row({ key: "settings-import-scope-some-row", align: "start" }, [
                    ui.radio({
                        key: "settings-import-scope-some",
                        text: i18n.T("sites.only"),
                        checked: chooser.scope === "some",
                        disabled: busy,
                        onChange: () => {
                            chooser.onScope("some");
                        },
                    }),
                ]),
            ]));
        }
        if (chooser.scope === "some") {
            group.push(siteList(i18n, view, chooser, busy, doImport));
        }
        body.push(ui.col({ key: "settings-import-sites-group", w: "full", gap: 4, shrink: true, minH: 0 }, group));
    }
    if (message != null) {
        // `site-chooser.tsx:661-674`: 13 on a 20 line, 4 above and under.
        body.push(mergeText(message.text, MUTED, {
            key: "settings-import-status",
            role: message.error ? "alert" : "status",
            color: message.error ? "status-danger" : "text-muted",
            py: 4,
        }));
    }
    // `site-chooser.tsx:691-693`: how many sites, once some but not all are chosen.
    const action = (chooser == null || chooser.everything || chooser.chosen === 0)
        ? i18n.T("signins.action")
        : i18n.T(chooser.chosen === 1 ? "import.some.one" : "import.some.other", { number: i18n.Number(chooser.chosen) });
    const headerProps = {
        key: "settings-import-header",
        title: title.text,
        wrapTitle: false,
    };
    if (title.badge != null) {
        headerProps.badge = title.badge;
    }
    // The dialog's frame (`Dialog size="tall" fit`): the header with its close button, the body 16
    // in and 4 under the header, the footer's buttons 16 in on every side (`dialog.css:134-143`).
    // The body and what holds the list may shrink, so at the size's height the list gives way.
    return ui.col({ key: "settings-browser-import-dialog", w: "full", shrink: true, minH: 0 }, [
        ui.dialogHeader(headerProps),
        ui.col({ key: "settings-import-body", w: "full", px: 16, pt: 4, gap: 16, shrink: true, minH: 0 }, body),
        ui.row({ key: "settings-import-footer", w: "full", pad: 16, gap: 8, justify: "end", align: "center" }, [
            ui.button({
                key: "settings-import-cancel",
                text: i18n.T("common.cancel"),
                variant: "neutral",
                onPress: () => {
                    onClose();
                },
            }),
            ui.button({
                key: "settings-import-start",
                text: action,
                variant: "primary",
                disabled: !canImport || busy,
                loading: busy,
                onPress: doImport,
            }),
        ]),
    ]);
};

// The sites under "Only sites I choose" (`site-chooser.tsx:471-659`): the search, then in one frame
// the box that ticks or clears every shown site beside the count, and the list, one row per site
// with its box, or in its place what is going on (loading, failed, empty, unmatched). Under the
// choice it starts at the choice's label, 24 in; opened for one site it starts at the body's edge.
function siteList(i18n, view, chooser, busy, onImport) {
    const searching = chooser.query !== "";
    const shown = chooser.shown;
    const count = (chooser.missing != null && shown.length > 0)
        ? chooser.missing
        : (searching
            ? i18n.T("sites.selected.shown", { shown: i18n.Number(shown.length), selected: i18n.Number(chooser.chosen) })
            : i18n.T("sites.selected", { selected: i18n.Number(chooser.chosen), total: i18n.Number(chooser.total) }));
    // `site-chooser.tsx:347-348`, `:523-533`: ticked when every shown site is, a dash when some are;
    // a press ticks every shown site, or clears them when all are ticked. It is named by what it
    // does, so the count beside it, which alone is announced, is not its name.
    const allChosen = shown.length > 0 && chooser.shownChosen === shown.length;
    const someChosen = chooser.shownChosen > 0 && !allChosen;
    const header = ui.row({ key: "settings-import-counts", w: "full", h: 36, px: 12, gap: 8, align: "center", opacity: chooser.ready ? 1 : 0 }, [
        ui.checkbox({
            key: "settings-import-all",
            text: "",
            label: searching ? i18n.T("sites.all.shown", { count: i18n.Number(shown.length) }) : i18n.T("sites.all"),
            checked: allChosen,
            indeterminate: someChosen,
            surface: "layer-1",
            disabled: busy || !chooser.ready || shown.length === 0,
            onChange: () => {
                if (allChosen) {
                    chooser.onClearShown();
                } else {
                    chooser.onSelectShown();
                }
            },
        }),
        ui.text(count, {
            key: "settings-import-count",
            size: 13,
            weight: "regular",
            lineHeight: 20,
            color: "text-muted",
            truncate: true,
            shrink: true,
            minW: 0,
            grow: 1,
            role: "status",
        }),
    ]);
    const status = chooser.status;
    let inner;
    if (status != null) {
        const statusLine = [];
        if (status.loading) {
            statusLine.push(ui.loader({ key: "settings-import-sites-loader", size: 14 }));
        }
        statusLine.push(ui.text(status.text, {
            key: "settings-import-sites-message",
            size: 13,
            weight: "regular",
            lineHeight: 20,
            color: status.error ? "status-danger" : "text-muted",
            role: status.error ? "alert" : "status",
            wrap: true,
        }));
        const statusChildren = [
            ui.row({ key: "settings-import-sites-status-line", gap: 8, align: "center" }, statusLine),
        ];
        if (status.retry) {
            statusChildren.push(ui.button({
                key: "settings-import-sites-retry",
                text: i18n.T("common.retry"),
                size: "small",
                variant: "neutral",
                onPress: () => {
                    chooser.onRetry();
                },
            }));
        }
        inner = ui.col({ key: "settings-import-sites-status", w: "full", px: 24, gap: 12, align: "center", justify: "center" }, statusChildren);
    } else {
        // One Tab stop, as official's listbox (`site-chooser.tsx:309-343`): Up and Down move between the
        // sites' boxes and stop at the ends, Home and End go to the ends, a typed name moves to its site,
        // Space ticks or unticks the focused one, and Return imports. The list is as tall as its
        // rows (`:576`, the virtualizer's total with 4 above and under) and gives way from there.
        inner = ui.listbox({
            key: "settings-import-sites",
            label: i18n.T("sites.list"),
            focusGroup: true,
            keys: ["Enter"],
            onKey: () => {
                onImport();
            },
            w: "full",
            shrink: true,
            minH: 0,
        }, [ui.virtualList({
            key: "settings-import-sites-rows",
            w: "full",
            h: shown.length * SITE_ROW + 8,
            shrink: true,
            minH: 0,
            px: 4,
            py: 4,
            count: shown.length,
            estimatedRowHeight: SITE_ROW,
            version: chooser.version,
            rowKey: (index) => shown[index].site,
            renderRow: (index) => {
                const site = shown[index].site;
                const chosen = chooser.isChosen(site);
                return ui.option({
                    direction: "row",
                    key: `settings-import-site-${site}`,
                    selected: chosen,
                    label: site,
                    w: "full",
                    h: SITE_ROW,
                    px: 8,
                    gap: 8,
                    radius: 6,
                    align: "center",
                    hover: "surface-hover",
                    hoverTransition: "instant",
                    onPress: () => {
                        chooser.onToggle(site);
                    },
                }, [
                    ui.checkbox({ key: `settings-import-site-box-${site}`, text: "", checked: chosen, surface: "layer-1", presentation: true }),
                    ui.text(site, { size: 13, weight: "regular", lineHeight: 20, color: "text-base", truncate: true, shrink: true, minW: 0, grow: 1, dir: "ltr" }),
                ]);
            },
        })]);
    }
    const searchProps = {
        key: "settings-import-search",
        editor: chooser.editor,
        label: i18n.T("sites.search"),
        placeholder: i18n.T("sites.search"),
        icon: "magnifying-glass",
        clearable: searching,
        size: "large",
        w: "full",
        mt: 4,
    };
    // Down goes on to the list, once it shows sites (`site-chooser.tsx:507-512`).
    if (chooser.status == null && shown.length > 0) {
        searchProps.focusDown = "settings-import-sites";
    }
    if (searching) {
        searchProps.keys = ["Escape"];
    }
    return ui.col({ key: "settings-import-sites-area", w: "full", shrink: true, minH: 0, gap: 8, pb: 2, pl: chooser.single ? 0 : 24 }, [
        ui.field(searchProps),
        // `site-chooser.tsx:516-518`: the frame on layer-01 with a hairline, its header 36 over a
        // hairline of its own.
        ui.col({
            key: "settings-import-sites-frame",
            w: "full",
            shrink: true,
            minH: 0,
            radius: 8,
            fill: "surface-1",
            border: "border-weak",
            clip: true,
        }, [
            header,
            ui.divider({ key: "settings-import-counts-rule" }),
            inner,
        ]),
    ]);
}

module.exports = settings;
