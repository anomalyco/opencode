// InstallReview confirmation step for Settings > Browser > Extensions, extracted from
// `extensions.js` so each module stays compact and lazily loaded only when confirming an install.

const ui = require("@opencode/ui");

const DIALOG_TITLE = Object.freeze({ size: 15, weight: "medium", lineHeight: 20, color: "text-chrome", wrap: true });
const WARN_LABEL = Object.freeze({ size: 13, weight: "medium", lineHeight: 18, color: "status-warning", wrap: true });
const STRONG_LINE = Object.freeze({ size: 13, weight: "medium", lineHeight: 18, color: "text-chrome", wrap: true });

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

function accessLabel(i18n, item) {
    const key = `extensions.access.${item}`;
    const text = i18n.T(key);
    return text !== key ? text : item;
}

function renderInstallReview(env, view, rev, shared) {
    const {
        BODY,
        SUB_MUTED,
        DANGER_LINE,
        isHardBlocked,
        compatTooltip,
        glyph,
        verdictLabel,
    } = shared;
    const i18n = env.I18n;
    const st = env.state;
    const hardBlocked = isHardBlocked(rev.compatibility);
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
                onPress: () => {
                    env.onToggleSites();
                },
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
                onPress: () => {
                    env.onClose();
                },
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
                onPress: () => {
                    env.onCancelReview();
                },
            }),
            ui.button({
                key: "ext-review-approve",
                text: confirmText,
                variant: "primary",
                disabled: blocked || hardBlocked,
                loading: st.approving,
                onPress: () => {
                    env.onApprove(token);
                },
            }),
        ]),
    ]);
}

module.exports = { renderInstallReview };
