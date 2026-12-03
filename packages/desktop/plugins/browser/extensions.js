// Settings > Browser > Extensions section, "Add an extension" dialog, and InstallReview
// confirmation step matching upstream `packages/gui-plugins/src/browser/{settings.tsx,
// settings-view.ts,choices.tsx}` (`b9a60d9d07`; the Add dialog as of `5050225a09`, opencode#66355)
// and `proof/reference/e51247f626/ws9/`.

const ui = require("@opencode/ui");

const extensions = {};

const TITLE = Object.freeze({ size: 13, weight: "medium", lineHeight: 16, color: "text-chrome", truncate: true });
const BODY = Object.freeze({ size: 13, weight: "regular", lineHeight: 18, color: "text-muted", wrap: true });
const BODY_SINGLE = Object.freeze({ size: 13, weight: "regular", lineHeight: 18, color: "text-muted", noWrap: true });
const NOTE = Object.freeze({ size: 12, weight: "regular", lineHeight: 16, color: "text-faint", wrap: true });
const SUB_MUTED = Object.freeze({ size: 12, weight: "regular", lineHeight: 16, color: "text-muted", noWrap: true });
const SUB_WARN = Object.freeze({ size: 12, weight: "regular", lineHeight: 16, color: "status-warning", noWrap: true });
const WARN_LINE = Object.freeze({ size: 13, weight: "regular", lineHeight: 18, color: "status-warning", noWrap: true });
const DANGER_LINE = Object.freeze({ size: 13, weight: "regular", lineHeight: 18, color: "status-danger", wrap: true });
const DIALOG_TITLE = Object.freeze({ size: 15, weight: "medium", lineHeight: 20, color: "text-chrome", wrap: true });
// The browser list's header (`settings.tsx:681`: 13 at 440, muted), its picked profile
// (`select.css:232-235`: 530) and the heading over the extensions that won't work (`:714`).
const LIST_HEAD = Object.freeze({ size: 13, weight: "regular", lineHeight: 16, color: "text-muted", noWrap: true });
const LIST_HEAD_CUT = Object.freeze({ size: 13, weight: "regular", lineHeight: 16, color: "text-muted", truncate: true });
const PICKED = Object.freeze({ size: 13, weight: "medium", lineHeight: 16, color: "text-chrome", truncate: true });
const UNSUPPORTED_HEAD = Object.freeze({ size: 12, weight: "regular", lineHeight: 16, color: "text-faint", noWrap: true });
// A button's words (`button.css:16-18`).
const BUTTON_WORDS = Object.freeze({ size: 13, weight: "medium", lineHeight: 20, color: "text-chrome", noWrap: true });
const WARN_LABEL = Object.freeze({ size: 13, weight: "medium", lineHeight: 18, color: "status-warning", wrap: true });
const STRONG_LINE = Object.freeze({ size: 13, weight: "medium", lineHeight: 18, color: "text-chrome", wrap: true });

extensions.flattenChoices = function (sources) {
    const out = [];
    for (const src of sources) {
        const multi = src.profiles.length > 1;
        for (const prof of src.profiles) {
            out.push({
                sourceId: src.id,
                sourceName: src.name,
                profileId: prof.id,
                profileName: prof.name,
                multiProfile: multi,
            });
        }
    }
    return out;
};

extensions.choiceKey = function (choice) {
    return `${choice.sourceId}\n${choice.profileId}`;
};

extensions.choiceLabel = function (choice) {
    if (choice.multiProfile) {
        return `${choice.sourceName} · ${choice.profileName}`;
    }
    return choice.sourceName;
};

extensions.findChoice = function (choices, key) {
    if (key != null) {
        for (const c of choices) {
            if (extensions.choiceKey(c) === key) {
                return c;
            }
        }
    }
    return choices[0] ?? null;
};

extensions.isHardBlocked = function (compat) {
    if (compat == null) {
        return false;
    }
    return compat.cause === "manifest_v2" || compat.cause === "disallowed_permission";
};

extensions.failureMessage = function (i18n, reason) {
    if (reason === "manifest") {
        return i18n.T("extensions.failed.manifest");
    } else if (reason === "download") {
        return i18n.T("extensions.failed.download");
    } else if (reason === "collision") {
        return i18n.T("extensions.failed.collision");
    } else if (reason === "expired") {
        return i18n.T("extensions.failed.expired");
    } else if (reason === "downgrade") {
        return i18n.T("extensions.failed.downgrade");
    } else if (reason === "load") {
        return i18n.T("extensions.failed.load");
    }
    return i18n.T("settings.failed.install");
};

extensions.installedMessage = function (i18n, ext) {
    const level = ext.compatibility ? ext.compatibility.level : "supported";
    if (level === "unsupported") {
        return {
            text: i18n.T("extensions.added.unsupported", { name: ext.name }),
            error: false,
            compatibility: ext.compatibility,
        };
    } else if (level === "partial") {
        return {
            text: i18n.T("extensions.added.partial", { name: ext.name }),
            error: false,
            compatibility: ext.compatibility,
        };
    }
    return {
        text: i18n.T("extensions.added", { name: ext.name }),
        error: false,
        compatibility: null,
    };
};

function compatTooltip(i18n, compat) {
    if (compat == null || compat.level === "supported") {
        return null;
    }
    const lines = [];
    if (compat.cause != null && compat.cause !== "") {
        const causeKey = `extensions.compat.cause.${compat.cause}`;
        const causeText = i18n.T(causeKey);
        if (causeText !== causeKey) {
            lines.push(causeText);
        }
    }
    const missing = compat.missing || [];
    if (missing.length > 0) {
        lines.push(i18n.T("extensions.compat.missing"));
        for (const feat of missing) {
            const fk = `extensions.compat.feature.${feat}`;
            const label = i18n.T(fk);
            lines.push(`  • ${label !== fk ? label : feat}`);
        }
    }
    if (lines.length === 0) {
        return null;
    }
    return lines.join("\n");
}

function glyph(iconUrl, fallback) {
    const fallbackNode = ui.box({ w: 20, h: 20, center: true }, [
        ui.icon(fallback, { size: 16, color: "icon-weak" }),
    ]);
    if (iconUrl != null && iconUrl !== "") {
        return ui.image({ src: iconUrl, w: 20, h: 20, radius: 4, fit: "contain" }, fallbackNode);
    }
    return fallbackNode;
}

function verdictLabel(i18n, level) {
    if (level === "supported") {
        return i18n.T("review.works");
    } else if (level === "partial") {
        return i18n.T("review.partial");
    }
    return i18n.T("extensions.compat.unsupported");
}

function accessLabel(i18n, item) {
    const key = `extensions.access.${item}`;
    const text = i18n.T(key);
    return text !== key ? text : item;
}

function renderInstalledRow(env, view, ext) {
    const i18n = env.I18n;
    const extId = ext.id;
    const compat = ext.compatibility;
    const errText = ext.changed ? i18n.T("settings.extensions.changed") : ext.error;

    let subNode = null;
    if (errText != null && errText !== "") {
        subNode = ui.text(errText, DANGER_LINE, { role: "alert" });
    } else {
        const metaItems = [];
        const hasVersion = ext.version != null && ext.version !== "";
        if (hasVersion) {
            metaItems.push(ui.text(ext.version, BODY_SINGLE));
        }
        if (compat != null && compat.level !== "supported") {
            if (hasVersion) {
                metaItems.push(ui.text("·", BODY_SINGLE));
            }
            const label = verdictLabel(i18n, compat.level);
            const style = compat.level === "unsupported" ? WARN_LINE : BODY_SINGLE;
            metaItems.push(ui.text(label, style, {
                help: compatTooltip(i18n, compat) ?? undefined,
            }));
        }
        if (metaItems.length > 0) {
            subNode = ui.row({ gap: 6, align: "center", wrap: true }, metaItems);
        }
    }

    const textColItems = [
        ui.text(ext.name, TITLE),
    ];
    if (subNode != null) {
        textColItems.push(subNode);
    }

    return ui.row({
        key: `settings-ext-row-${extId}`,
        w: "full",
        py: 20,
        gap: 16,
        align: "center",
    }, [
        ui.row({ grow: 1, shrink: true, minW: 0, gap: 12, align: "center" }, [
            glyph(ext.icon, "puzzle"),
            ui.col({ grow: 1, shrink: true, minW: 0, gap: 4 }, textColItems),
        ]),
        ui.row({ gap: 8, align: "center" }, [
            ui.iconButton({
                key: `settings-ext-remove-${extId}`,
                icon: "outline-trash",
                variant: "ghost-muted",
                size: "small",
                label: i18n.T("settings.extensions.remove", { name: ext.name }),
                help: i18n.T("settings.extensions.remove", { name: ext.name }),
                disabled: env.busy,
                onPress: view.Handler(() => {
                    env.onRemove(extId);
                }),
            }),
            ui.switch({
                key: `settings-ext-toggle-${extId}`,
                label: i18n.T("settings.extensions.enable", { name: ext.name }),
                checked: ext.enabled === true,
                disabled: env.busy || ext.changed === true,
                onChange: view.Handler((event) => {
                    env.onToggle(extId, event.checked === true);
                }),
            }),
        ]),
    ]);
}

// Renders Settings > Browser > Extensions section (`settings.tsx:130-153`).
extensions.renderSettingsSection = function (env, view) {
    const i18n = env.I18n;
    const rows = [];
    for (const ext of env.list) {
        rows.push(renderInstalledRow(env, view, ext));
    }
    rows.push(ui.settingsRow(
        {
            id: "settings-browser-extensions",
            title: i18n.T("settings.extensions.add.title"),
            description: i18n.T("settings.extensions.add.description"),
        },
        ui.button({
            key: "settings-browser-extensions-add",
            text: i18n.T("settings.extensions.add"),
            icon: "plus",
            size: "small",
            variant: "neutral",
            disabled: !env.available,
            onPress: view.Handler(() => {
                env.onOpenAdd();
            }),
        })
    ));
    return ui.col({ key: "settings-browser-extensions-section", w: "full", gap: 16 }, [
        ui.settingsList({
            key: "settings-browser-extensions-list",
            title: i18n.T("settings.extensions.title"),
        }, rows),
        ui.text(i18n.T("settings.extensions.note"), NOTE),
    ]);
};

// Only display permissions that OpenCode actually grants; stripped/unsupported permissions
// are disclosed under "Not supported:" below so they are never shown as granted (READER-7 F4).
const GRANTED_PERMS = new Set([
    "activeTab",
    "alarms",
    "background",
    "clipboardRead",
    "clipboardWrite",
    "contextMenus",
    "cookies",
    "declarativeNetRequest",
    "declarativeNetRequestWithHostAccess",
    "idle",
    "notifications",
    "offscreen",
    "power",
    "scripting",
    "storage",
    "system.display",
    "tabs",
    "unlimitedStorage",
    "webNavigation",
]);

function renderInstallReview(env, view, rev) {
    const i18n = env.I18n;
    const st = env.state;
    const hardBlocked = extensions.isHardBlocked(rev.compatibility);
    const access = (rev.grants && rev.grants.access) || [];
    const permissions = (rev.grants && rev.grants.permissions) || [];
    const extConnect = (rev.grants && rev.grants.externally_connectable) || [];
    const webAccessible = (rev.grants && rev.grants.web_accessible_resources) || [];
    const sites = rev.sites || [];
    const hasAllSites = access.includes("allSites");

    const body = [];

    const accessItems = [...access];
    if (permissions.includes("scripting")) {
        accessItems.push("scripting");
    }
    if (permissions.includes("offscreen")) {
        accessItems.push("offscreen");
    }

    if (accessItems.length > 0) {
        const bullets = [];
        for (let idx = 0; idx < accessItems.length; idx++) {
            const item = accessItems[idx];
            bullets.push(ui.text(`•  ${accessLabel(i18n, item)}`, BODY, { key: `rev-access-${idx}` }));
        }
        body.push(ui.col({ key: "rev-access-group", w: "full", gap: 4 }, [
            ui.text(i18n.T("extensions.access.title"), STRONG_LINE),
            ui.col({ w: "full", pl: 6, gap: 2 }, bullets),
        ]));
    }

    if (sites.length > 0 && !hasAllSites) {
        const limit = st.showAllSites ? sites.length : Math.min(sites.length, 5);
        const siteLines = [];
        for (let i = 0; i < limit; i++) {
            siteLines.push(ui.text(`•  ${sites[i]}`, BODY, { key: `rev-site-${i}`, dir: "ltr" }));
        }
        if (sites.length > 5) {
            const rem = sites.length - 5;
            const toggleLabel = st.showAllSites
                ? i18n.T("review.less")
                : i18n.T(rem === 1 ? "review.more.one" : "review.more.other", { count: rem });
            siteLines.push(ui.button({
                key: "rev-sites-more",
                text: toggleLabel,
                size: "small",
                variant: "ghost-muted",
                onPress: view.Handler(() => {
                    env.onToggleSites();
                }),
            }));
        }
        body.push(ui.col({ key: "rev-sites-group", w: "full", gap: 4 }, [
            ui.text(i18n.T("review.sites"), STRONG_LINE),
            ui.col({ w: "full", pl: 6, gap: 2 }, siteLines),
        ]));
    }

    const grantedPermissions = [];
    for (const p of permissions) {
        if (GRANTED_PERMS.has(p)) {
            grantedPermissions.push(p);
        }
    }
    if (grantedPermissions.length > 0) {
        const permLines = [];
        const shown = Math.min(grantedPermissions.length, 10);
        for (let i = 0; i < shown; i++) {
            permLines.push(ui.text(`•  ${grantedPermissions[i]}`, BODY, { key: `rev-perm-${i}`, dir: "ltr" }));
        }
        if (grantedPermissions.length > shown) {
            const rem = grantedPermissions.length - shown;
            permLines.push(ui.text(i18n.T(rem === 1 ? "review.more.one" : "review.more.other", { count: rem }), SUB_MUTED, { key: "rev-perm-more" }));
        }
        body.push(ui.col({ key: "rev-perms-group", w: "full", gap: 4 }, [
            ui.text(i18n.T("review.permissions"), STRONG_LINE),
            ui.col({ w: "full", pl: 6, gap: 2 }, permLines),
        ]));
    }

    if (extConnect.length > 0) {
        const lines = [];
        const shown = Math.min(extConnect.length, 5);
        for (let i = 0; i < shown; i++) {
            lines.push(ui.text(`•  ${extConnect[i]}`, BODY, { key: `rev-extconn-${i}`, dir: "ltr" }));
        }
        if (extConnect.length > shown) {
            const rem = extConnect.length - shown;
            lines.push(ui.text(i18n.T(rem === 1 ? "review.more.one" : "review.more.other", { count: rem }), SUB_MUTED, { key: "rev-extconn-more" }));
        }
        body.push(ui.col({ key: "rev-extconn-group", w: "full", gap: 4 }, [
            ui.text(i18n.T("review.externalConnect"), STRONG_LINE),
            ui.col({ w: "full", pl: 6, gap: 2 }, lines),
        ]));
    }

    if (webAccessible.length > 0) {
        const lines = [];
        const shown = Math.min(webAccessible.length, 5);
        for (let i = 0; i < shown; i++) {
            lines.push(ui.text(`•  ${webAccessible[i]}`, BODY, { key: `rev-war-${i}`, dir: "ltr" }));
        }
        if (webAccessible.length > shown) {
            const rem = webAccessible.length - shown;
            lines.push(ui.text(i18n.T(rem === 1 ? "review.more.one" : "review.more.other", { count: rem }), SUB_MUTED, { key: "rev-war-more" }));
        }
        body.push(ui.col({ key: "rev-war-group", w: "full", gap: 4 }, [
            ui.text(i18n.T("review.webAccessible"), STRONG_LINE),
            ui.col({ w: "full", pl: 6, gap: 2 }, lines),
        ]));
    }

    if (rev.added != null) {
        const addedAccess = rev.added.access || [];
        const addedHosts = rev.added.hosts || [];
        const addedPerms = rev.added.permissions || [];
        const addedBullets = [];
        let mentionsSites = false;
        for (let idx = 0; idx < addedAccess.length; idx++) {
            const item = addedAccess[idx];
            if (item === "someSites" || item === "allSites") {
                mentionsSites = true;
                addedBullets.push(ui.text(`•  ${i18n.T("review.changeSites")}`, BODY, { key: `rev-add-${idx}` }));
            } else {
                addedBullets.push(ui.text(`•  ${accessLabel(i18n, item)}`, BODY, { key: `rev-add-${idx}` }));
            }
        }
        if (addedPerms.includes("scripting")) {
            addedBullets.push(ui.text(`•  ${accessLabel(i18n, "scripting")}`, BODY, { key: "rev-add-scripting" }));
        }
        if (addedPerms.includes("offscreen")) {
            addedBullets.push(ui.text(`•  ${accessLabel(i18n, "offscreen")}`, BODY, { key: "rev-add-offscreen" }));
        }
        if (addedHosts.length > 0 && !mentionsSites) {
            addedBullets.push(ui.text(`•  ${i18n.T("review.moreSites")}`, BODY, { key: "rev-add-hosts" }));
        }
        if (addedBullets.length === 0) {
            addedBullets.push(ui.text(`•  ${i18n.T("review.morePermissions")}`, BODY, { key: "rev-add-perms" }));
        }
        body.push(ui.col({ key: "rev-added-group", w: "full", gap: 4 }, [
            ui.text(i18n.T("review.new"), WARN_LABEL),
            ui.col({ w: "full", pl: 6, gap: 2 }, addedBullets),
        ]));
    }

    const hasCompatWarn = rev.compatibility != null && rev.compatibility.level !== "supported";
    if (hasCompatWarn) {
        const dotColor = rev.compatibility.level === "unsupported" ? "status-danger" : "status-warning";
        const compatBlock = [
            ui.row({
                key: "rev-verdict",
                gap: 8,
                align: "center",
                help: compatTooltip(i18n, rev.compatibility) ?? undefined,
            }, [
                ui.box({ w: 6, h: 6, radius: 3, fill: dotColor }),
                ui.text(verdictLabel(i18n, rev.compatibility.level), STRONG_LINE),
            ]),
        ];
        if (hardBlocked && rev.compatibility.cause != null) {
            const ck = `extensions.compat.cause.${rev.compatibility.cause}`;
            compatBlock.push(ui.text(i18n.T(ck), DANGER_LINE, { role: "alert" }));
        } else if (rev.compatibility.missing != null && rev.compatibility.missing.length > 0) {
            const names = [];
            for (const feat of rev.compatibility.missing) {
                const fk = `extensions.compat.feature.${feat}`;
                let label = i18n.T(fk);
                if (label === fk && feat === "management") {
                    label = "Managing other extensions";
                }
                names.push(label !== fk ? label : feat);
            }
            compatBlock.push(
                ui.text(
                    `${i18n.T("extensions.compat.missing")} ${names.join(", ")}`,
                    BODY,
                    { key: "rev-compat-missing" }
                )
            );
        }
        body.push(ui.col({ key: "rev-compat-group", w: "full", gap: 4 }, compatBlock));
    }

    const unvettedKey = rev.source === "folder"
        ? "review.source.folder"
        : rev.source === "browser" ? "review.source.browser"
        : null;
    if (unvettedKey != null) {
        body.push(ui.text(i18n.T(unvettedKey), BODY, { key: "rev-unvetted" }));
    }

    if (rev.replaces != null && rev.replaces !== "") {
        body.push(ui.text(i18n.T("settings.extensions.replaces", { name: rev.replaces }), BODY, { key: "rev-replaces" }));
    }

    if (body.length === 0) {
        body.push(ui.text(i18n.T("review.summary.none"), BODY, { key: "rev-empty" }));
    }

    const token = rev.token;
    const blocked = st.approving;
    const confirmText = rev.unsupported
        ? i18n.T("settings.extensions.anyway")
        : i18n.T("settings.extensions.add");

    // The dialog stands on bg-base in both steps (`settings.tsx:589` `containerClass`).
    return ui.col({ key: "ext-review-dialog", w: "full", fill: "bg-base" }, [
        ui.row({ key: "ext-review-header", w: "full", px: 16, pt: 16, pb: 12, gap: 10, align: "center" }, [
            glyph(rev.icon, "puzzle"),
            ui.text(i18n.T("settings.extensions.confirm.title", { name: rev.name }), DIALOG_TITLE, {
                grow: 1,
                shrink: true,
                minW: 0,
            }),
            ui.iconButton({
                key: "ext-review-close",
                icon: "close",
                variant: "ghost-muted",
                size: "small",
                label: i18n.T("common.close"),
                onPress: view.Handler(() => {
                    env.onClose();
                }),
            }),
        ]),
        ui.col({
            key: "ext-review-body",
            w: "full",
            px: 16,
            py: 4,
            gap: 12,
            maxH: 340,
            scrollY: true,
        }, body),
        ui.row({ key: "ext-review-footer", w: "full", px: 16, py: 16, justify: "end", gap: 8 }, [
            ui.button({
                key: "ext-review-cancel",
                text: i18n.T("common.cancel"),
                variant: "neutral",
                disabled: blocked,
                onPress: view.Handler(() => {
                    env.onCancelReview();
                }),
            }),
            ui.button({
                key: "ext-review-approve",
                text: confirmText,
                variant: "primary",
                disabled: blocked || hardBlocked,
                loading: st.approving,
                onPress: view.Handler(() => {
                    env.onApprove(token);
                }),
            }),
        ]),
    ]);
}

// One extension of the chosen browser profile, with its Add button (`settings.tsx:511-539` `BrowserRow`).
function candidateRow(env, view, selected, item, blocked) {
    const i18n = env.I18n;
    const st = env.state;
    const srcId = selected.sourceId;
    const profId = selected.profileId;
    const extId = item.id;
    const compat = item.compatibility;
    const textItems = [ui.text(item.name, TITLE)];
    if (compat != null && compat.level !== "supported") {
        const noteStyle = compat.level === "unsupported" ? SUB_WARN : SUB_MUTED;
        textItems.push(ui.text(verdictLabel(i18n, compat.level), noteStyle, {
            help: compatTooltip(i18n, compat) ?? undefined,
        }));
    }
    const btnText = item.installed
        ? i18n.T("settings.extensions.added")
        : compat != null && compat.level === "unsupported" ? i18n.T("settings.extensions.anyway")
        : i18n.T("settings.extensions.add");
    const btnVariant = item.installed ? "ghost-muted" : "neutral";
    return ui.row({
        key: `ext-cand-${extId}`,
        w: "full",
        minH: 44,
        py: 6,
        gap: 12,
        align: "center",
    }, [
        glyph(item.icon, "puzzle"),
        ui.col({ grow: 1, shrink: true, minW: 0, gap: 2 }, textItems),
        ui.button({
            key: `ext-cand-btn-${extId}`,
            text: btnText,
            size: "small",
            minW: 96,
            variant: btnVariant,
            disabled: blocked || item.installed,
            loading: st.busy === "install-browser" && st.installingId === extId,
            onPress: view.Handler(() => {
                env.onAddFromBrowser(srcId, profId, extId);
            }),
        }),
    ]);
}

// Renders the "Add an extension" dialog, switching cleanly into InstallReview when confirming
// (`settings.tsx:466-788`, opencode#66355).
extensions.renderAddDialog = function (env, view) {
    const st = env.state;
    if (st.review != null) {
        return renderInstallReview(env, view, st.review);
    }

    const i18n = env.I18n;
    const blocked = st.busy != null;
    const linkEmpty = /^\s*$/.test(env.linkEditor.Text());
    const selected = extensions.findChoice(st.choices, st.selectedKey);

    const bodyChildren = [
        ui.row({ key: "ext-store-row", w: "full", align: "center", gap: 8 }, [
            ui.field({
                key: "ext-store-input",
                editor: env.linkEditor,
                label: i18n.T("settings.extensions.store.label"),
                placeholder: i18n.T("settings.extensions.store.placeholder"),
                size: "large",
                grow: 1,
                shrink: true,
                minW: 0,
                disabled: blocked,
                onSubmit: view.Handler(() => {
                    env.onAddLink();
                }),
            }),
            ui.button({
                key: "ext-store-add-btn",
                text: i18n.T("settings.extensions.add"),
                size: "large",
                variant: "neutral",
                disabled: blocked || linkEmpty,
                loading: st.busy === "install-store",
                onPress: view.Handler(() => {
                    env.onAddLink();
                }),
            }),
        ]),
    ];

    // What the last add did stands under the link field, 12 below it, and doesn't scroll
    // (`settings.tsx:642-671`: `-mt-3 shrink-0` in the 24 gap).
    if (st.message != null) {
        const msg = st.message;
        const style = msg.error ? DANGER_LINE : BODY;
        bodyChildren.push(ui.text(msg.text, style, {
            key: "ext-dialog-message",
            role: msg.error ? "alert" : "status",
            help: compatTooltip(i18n, msg.compatibility) ?? undefined,
            mt: -12,
        }));
    }

    if (selected != null) {
        // A bordered list with the profile picker as its header, so the picker reads as the list's
        // source and the scrolled rows end at the frame (`settings.tsx:672-727`).
        const head = [
            ui.text(i18n.T("settings.extensions.browser.from"), LIST_HEAD),
        ];
        if (st.choices.length > 1) {
            // The inline select's trigger (`select.css:193-240`: 24 tall, 8 before and 4 after, a
            // 16 chevron, the value at 530).
            head.push(ui.row({
                key: "ext-browser-profile-btn",
                role: "button",
                label: i18n.T("settings.extensions.browser.select"),
                h: 24,
                pl: 8,
                pr: 4,
                gap: 4,
                radius: 4,
                shrink: true,
                minW: 0,
                align: "center",
                hover: "surface-hover",
                press: "surface-press",
                hoverTransition: "instant",
                menuTrigger: true,
                onPress: view.Handler(() => {
                    env.onOpenProfileMenu();
                }),
            }, [
                ui.text(extensions.choiceLabel(selected), PICKED, { shrink: true, minW: 0 }),
                ui.icon("chevron-down", { size: 16, color: "icon-weak" }),
            ]));
        } else {
            head.push(ui.text(extensions.choiceLabel(selected), LIST_HEAD_CUT, { shrink: true, minW: 0 }));
        }

        // Extensions that work, fully or in part, come first; those that won't work here follow
        // under their own heading (`settings.tsx:501-509`, `:709-722`).
        const listItems = [];
        const unsupported = [];
        for (const item of st.candidates) {
            const row = candidateRow(env, view, selected, item, blocked);
            if (item.compatibility != null && item.compatibility.level === "unsupported") {
                unsupported.push(row);
            } else {
                listItems.push(row);
            }
        }
        if (st.candidates.length === 0) {
            if (st.candidatesLoaded) {
                listItems.push(ui.col({ key: "ext-browser-empty", w: "full", py: 12 }, [
                    ui.text(i18n.T("settings.extensions.browser.empty"), BODY),
                ]));
            }
        } else if (unsupported.length > 0) {
            const heading = i18n.T("settings.extensions.browser.unsupported");
            unsupported.unshift(ui.text(heading, UNSUPPORTED_HEAD, { key: "ext-unsupported-heading", role: "heading", pt: 12, pb: 4 }));
            listItems.push(ui.col({ key: "ext-unsupported", role: "group", label: heading, w: "full" }, unsupported));
        }

        bodyChildren.push(ui.col({
            key: "ext-from-browsers",
            role: "group",
            label: i18n.T("settings.extensions.browser.list", { browser: extensions.choiceLabel(selected) }),
            w: "full",
            radius: 8,
            clip: true,
            fill: "surface-1",
            border: "border-weak",
            borderWidth: 0.5,
        }, [
            ui.frame({
                key: "ext-from-head",
                direction: "row",
                w: "full",
                h: 36,
                px: 12,
                gap: 4,
                align: "center",
                border: "border-weak",
                borderSides: [0, 0, 0.5, 0],
            }, head),
            ui.col({
                key: "ext-dialog-scroll",
                w: "full",
                maxH: 280,
                scrollY: true,
                px: 12,
                py: 4,
            }, listItems),
        ]));
    }

    // Loading an extension from a folder is for people who build extensions: a quiet action at
    // the start of the footer, its label on the dialog's edge (`settings.tsx:740-760`; `flush`
    // pulls the button out by its own inset, `button.css:42`, `:62`). While the folder loads it
    // waits as official's loading button does: a spinner and the same words (`button.css:228-234`).
    const folderText = i18n.T("settings.extensions.folder.action");
    let folderAction;
    if (st.busy === "install-folder") {
        folderAction = ui.row({
            key: "ext-folder-loading",
            role: "status",
            label: folderText,
            h: 28,
            pl: 6,
            pr: 11,
            gap: 6,
            radius: 6,
            align: "center",
            fill: "surface-2",
            border: "border-weak",
            borderWidth: 0.5,
        }, [
            ui.loader({ size: 16 }),
            ui.text(folderText, BUTTON_WORDS),
        ]);
    } else {
        folderAction = ui.button({
            key: "ext-folder-btn",
            text: folderText,
            variant: "ghost-muted",
            ml: -11,
            disabled: blocked,
            onPress: view.Handler(() => {
                env.onPickFolder();
            }),
        });
    }

    return ui.col({ key: "ext-add-dialog", w: "full", fill: "bg-base" }, [
        ui.dialogHeader({
            key: "ext-add-header",
            title: i18n.T("settings.extensions.add.title"),
            description: i18n.T("settings.extensions.dialog.description"),
            wrapTitle: false,
        }),
        ui.col({ key: "ext-add-body", w: "full", px: 16, pt: 4, pb: 8, gap: 24 }, bodyChildren),
        ui.row({ key: "ext-add-footer", w: "full", px: 16, py: 12, justify: "between", align: "center" }, [
            folderAction,
            // `variant="submit"`: this plugin API's `primary` is that look (the composer's send button).
            ui.button({
                key: "ext-add-done",
                text: i18n.T("settings.extensions.done"),
                variant: "primary",
                onPress: view.Handler(() => {
                    env.onClose();
                }),
            }),
        ]),
    ]);
};

extensions.renderProfileMenu = function (choices, selectedKey, view, onSelect) {
    const rows = [];
    for (let idx = 0; idx < choices.length; idx++) {
        const choice = choices[idx];
        const key = extensions.choiceKey(choice);
        const active = key === selectedKey || (selectedKey == null && idx === 0);
        rows.push(ui.row({
            key: `ext-prof-opt-${idx}`,
            role: "button",
            label: extensions.choiceLabel(choice),
            w: "full",
            minH: 28,
            px: 10,
            py: 4,
            radius: 4,
            align: "center",
            selected: active,
            hover: "surface-hover",
            press: "surface-press",
            hoverTransition: "instant",
            onPress: view.Handler(() => {
                onSelect(key);
            }),
        }, [
            ui.text(extensions.choiceLabel(choice), TITLE),
        ]));
    }
    return ui.col({ key: "ext-profile-popover", minW: 180, pad: 4, gap: 2 }, rows);
};

// Toolbar puzzle popover (`panel.tsx:1174-1205`): 220 pt wide, 16 pt icon, truncated title,
// optional badge pill, hairline separator, and "Manage extensions".
extensions.renderToolbarMenu = function (items, i18n, view, onSelect, onManage) {
    const rows = [];
    for (const item of items) {
        const label = item.title || item.name;
        const enabled = item.enabled !== false;
        const iconNode = item.icon && item.icon !== ""
            ? ui.image({ src: item.icon, w: 16, h: 16, radius: 3, fit: "contain", shrink: false })
            : ui.icon("puzzle", { size: 16, color: enabled ? "text-muted" : "text-faint" });
        const rowChildren = [
            ui.row({ w: 16, h: 16, center: true, shrink: false }, [iconNode]),
            ui.text(label, {
                size: 13,
                weight: "regular",
                lineHeight: 16,
                tracking: -0.04,
                color: enabled ? "text-chrome" : "text-faint",
                truncate: true,
                grow: 1,
                shrink: true,
                minW: 0,
            }),
        ];
        if (item.badge && item.badge !== "") {
            rowChildren.push(ui.row({
                px: 4,
                h: 14,
                radius: 3,
                center: true,
                shrink: false,
                fill: item.badgeColor ? "accent" : "surface-2",
            }, [
                ui.text(item.badge, {
                    size: 10,
                    weight: "medium",
                    lineHeight: 14,
                    color: item.badgeColor ? "text-on-accent" : "text-muted",
                    noWrap: true,
                }),
            ]));
        }
        rows.push(ui.row({
            key: `browser-ext-item-${item.id}`,
            role: "button",
            label,
            w: "full",
            h: 28,
            px: 8,
            gap: 8,
            radius: 4,
            align: "center",
            disabled: !enabled,
            hover: enabled ? "surface-hover" : undefined,
            press: enabled ? "surface-press" : undefined,
            hoverTransition: "instant",
            onPress: enabled
                ? view.Handler(() => {
                    onSelect(item);
                })
                : undefined,
        }, rowChildren));
    }
    rows.push(ui.col({ w: "full", h: 1, my: 2, fill: "border-weak" }));
    rows.push(ui.row({
        key: "browser-ext-manage",
        role: "button",
        label: i18n.T("extensions.manage"),
        w: "full",
        h: 28,
        px: 8,
        radius: 4,
        align: "center",
        hover: "surface-hover",
        press: "surface-press",
        hoverTransition: "instant",
        onPress: view.Handler(() => {
            onManage();
        }),
    }, [
        ui.text(i18n.T("extensions.manage"), {
            size: 13,
            weight: "regular",
            lineHeight: 16,
            tracking: -0.04,
            color: "text-chrome",
            truncate: true,
            grow: 1,
            shrink: true,
            minW: 0,
        }),
    ]));
    return ui.col({ key: "browser-ext-menu", w: 220, pad: 4, gap: 2 }, rows);
};

module.exports = extensions;
