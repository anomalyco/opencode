// Lazily loaded controller for Settings > Browser, Clear browsing data confirmation, Cookie/History/
// Sign-in import dialogs, the site chooser, and the pane's sign-in offer. Keeping this cold UI
// logic out of `init.js` avoids parsing it until needed.

let _settings = null;
function getSettings() {
    return _settings || (_settings = require("./settings.js"));
}

let _signins = null;
function getSignins() {
    return _signins || (_signins = require("./signins.js"));
}

function toNum(v) {
    if (typeof v === "number" && Number.isFinite(v)) {
        return v;
    }
    if (typeof v === "string" && v.trim() !== "") {
        const n = Number(v);
        if (Number.isFinite(n)) {
            return n;
        }
    }
    return 0;
}

function profileKey(target) {
    return `${target.browser}\n${target.profile}`;
}

// `site-search.ts` `matchSites`: a part of a site's name, or the host of a pasted address, which also
// matches the site it is a subdomain of; only the parsed host is matched so, never the rest of an
// address. An empty search keeps every site.
function matchSites(sites, query) {
    const text = (query ?? "").trim().toLowerCase();
    if (text === "") {
        return sites;
    }
    let rest = text.replace(/^[A-Za-z][A-Za-z0-9+.-]*:\/\//, "");
    const restMatch = rest.match(/^[^/?#]*/);
    rest = restMatch ? restMatch[0] : "";
    rest = rest.replace(/^.*@/, "");
    const bracketMatch = rest.match(/^\[[^\]]*\]/);
    const colonMatch = rest.match(/^[^:]*/);
    const host = bracketMatch ? bracketMatch[0] : (colonMatch ? colonMatch[0] : "");
    const out = [];
    for (const item of sites) {
        const siteName = item.site;
        if (
            siteName.includes(text)
            || (host !== "" && (siteName.includes(host) || host.endsWith("." + siteName)))
        ) {
            out.push(item);
        }
    }
    return out;
}

function create(deps) {
    const {
        I18n,
        Browser,
        Layout,
        App,
        Dialog,
        Menu,
        Images,
        siteSearch,
        profileContract,
        preferences,
        updatePreferences,
        settingsCapabilities,
        sitePermissionsList,
        setSitePermission,
        removeSitePermission,
        clearVisits,
        renderExtensions,
        refresh,
        refreshSettings,
    } = deps;

    let clearNoticeText = null;
    let clearing = false;
    let settingsDrawnAt = null;
    let clearNoticeDrawn = false;
    // Browsers are listed only when asked (never at startup), by the host off the UI thread, again once a
    // listing is a few seconds old, so a visit sees browsers installed since the last one.
    let importSources = [];
    // The profile the import dialog is for (`badge`: its name, for a browser that has several), what
    // its last import said, and each row's last outcome.
    let importTarget = null;
    // Set while the dialog was opened from the pane's offer: its import is then the offer's, which says
    // how it went and loads the pane's page again (`import-prompt.tsx:87-92`).
    let importOffer = null;
    // An import of the offer's runs on when its dialog is closed, and the offer waits for it.
    let offerImporting = false;
    // Set while the dialog was opened by a page's passkey notice (`site-chooser.tsx:43-47`): the page's
    // site, chosen already only in a tab of the person's; the tab, which loads again once cookies came
    // in; and whether the dialog still moves on through the profiles for one that lists the site.
    // A notice that names no site opens the whole dialog (`panel.tsx:607`).
    let importSite = null;
    let importFailure = null;
    // What the dialog brings, both until unticked; each opening starts from both (`site-chooser.tsx:86-87`).
    let importBoxes = { signins: true, history: true };
    let importRunning = false;
    // The dialog's sites (`site-chooser.tsx:60-131`): each profile's list, read once while the dialog is
    // open (a failure is not kept, so Try again reads again); `scope` is "All sites" or "Only sites
    // I choose", under which the ticked sites are one profile's and start with none.
    let siteLists = {};
    let siteFailures = {};
    let siteLoading = {};
    let siteChoice = { scope: "all", profile: "", chosen: {}, query: "", version: 0 };
    const importResults = {};
    const importIcons = {};

    // Whether the host's first listing is in: before it, the page says nothing of other browsers
    // (`settings.tsx:151`, `jobs.ts:313` `sourcesLoaded`).
    let importSourcesLoaded = false;

    function listImportSources() {
        // The host lists them off the UI thread and keeps the last listing, so asking is cheap.
        // Nothing until the first listing is in; a host without the method has none to list.
        const listed = typeof Browser.HistoryImportSources === "function" ? Browser.HistoryImportSources() : [];
        importSourcesLoaded = listed != null;
        importSources = Array.isArray(listed) ? listed : [];
        return importSources;
    }

    function refreshImportDialog() {
        refreshSettings();
    }

    // Reads the profile's sites off the UI thread, once while the dialog is open (`site-chooser.tsx:105-118`).
    function readSites(target) {
        const key = profileKey(target);
        if (siteLists[key] != null || siteLoading[key] || typeof Browser.ListSourceSitesAsync !== "function") {
            return;
        }
        siteLoading[key] = true;
        delete siteFailures[key];
        // The read belongs to this opening of the dialog: closing or reopening it replaces the three
        // tables, so a read still running from before lands in the old ones and never fills the new
        // dialog (official aborts it: `site-chooser.tsx:107-114`).
        const lists = siteLists;
        const failures = siteFailures;
        const loading = siteLoading;
        task.spawn(async () => {
            let ok = false;
            let res = null;
            try {
                res = await Browser.ListSourceSitesAsync(target.browser, target.profile);
                ok = true;
            } catch (_e) {
                ok = false;
            }
            delete loading[key];
            if (lists !== siteLists) {
                return;
            }
            if (ok && res != null && typeof res === "object" && Array.isArray(res.sites)) {
                lists[key] = res.sites;
            } else {
                // A thrown read is `listed.error`: "Couldn't read the sites in this browser."
                failures[key] = (ok && res != null && typeof res === "object" && typeof res.error === "string") ? res.error : "thrown";
            }
            if (importSite != null && importSite.seeking && importTarget != null && profileKey(importTarget) === key) {
                seekSite(target, lists[key]);
            }
            siteChoice.version += 1;
            refreshImportDialog();
        });
    }

    // Moves the dialog to another browser profile, as its profile menu does.
    function setImportTarget(choice) {
        importTarget = {
            browser: choice.sourceId,
            name: choice.sourceName,
            profile: choice.profileId,
            label: choice.label,
            badge: choice.profileName,
        };
    }

    // Opened for a site, the dialog moves on to the next browser profile until one lists exactly that
    // site, and back to the first if none does; there the site is chosen already where the person
    // asked (`site-chooser.tsx:215-229`, `site-search.ts` `exactSite`).
    function seekSite(target, list) {
        const curSite = importSite;
        if (curSite == null || curSite.name == null) {
            return;
        }
        const name = curSite.name;
        for (const item of (list || [])) {
            if (item.site === name) {
                curSite.seeking = false;
                siteChoice.scope = "some";
                siteChoice.profile = profileKey(target);
                siteChoice.chosen = curSite.choose ? { [name]: true } : {};
                return;
            }
        }
        const choices = getSignins().choices(importSources);
        let at = -1;
        for (let i = 0; i < choices.length; i++) {
            const choice = choices[i];
            if (choice.sourceId === target.browser && choice.profileId === target.profile) {
                at = i;
            }
        }
        const nextChoice = choices[at + 1];
        if (nextChoice == null) {
            curSite.seeking = false;
            if (choices.length > 0) {
                setImportTarget(choices[0]);
            }
            return;
        }
        setImportTarget(nextChoice);
        readSites(importTarget);
    }

    // The open dialog's sites (`site-chooser.tsx:96-163`, `canImport` at `:243-248`).
    function siteChooserFor(target, busy) {
        if (typeof Browser.ListSourceSitesAsync !== "function") {
            return null;
        }
        const key = profileKey(target);
        const list = siteLists[key];
        const all = list || [];
        // "All sites" brings every one. Under "Only sites I choose" the ticked sites are one
        // profile's: under another profile nothing is chosen until the person chooses there
        // (`site-chooser.tsx:96-100`).
        const some = siteChoice.scope === "some";
        function isChosen(siteName) {
            return !some || (siteChoice.profile === key && siteChoice.chosen[siteName] === true);
        }
        let chosen = 0;
        for (const item of all) {
            if (isChosen(item.site)) {
                chosen += 1;
            }
        }
        const shown = matchSites(all, siteChoice.query);
        let shownChosen = 0;
        for (const item of shown) {
            if (isChosen(item.site)) {
                shownChosen += 1;
            }
        }
        const failReason = siteFailures[key];
        // Searched for the passkey page's site, which this profile has no cookies for: the list says so,
        // and chooses nothing (`site-chooser.tsx:138-145`).
        let missing = null;
        const siteName = importSite != null ? importSite.name : null;
        if (siteName != null && list != null && (siteChoice.query ?? "").trim().toLowerCase() === siteName) {
            let exact = false;
            for (const item of all) {
                if (item.site === siteName) {
                    exact = true;
                }
            }
            if (!exact) {
                missing = I18n.T("sites.missing", { site: siteName, browser: target.name });
            }
        }
        let status = null;
        if (importSite != null && importSite.seeking) {
            status = { text: I18n.T("sites.loading", { browser: target.name }), error: false, loading: true };
        } else if (failReason === "thrown") {
            status = { text: I18n.T("sites.failed"), error: true, retry: true };
        } else if (failReason === "locked") {
            status = { text: I18n.T("signins.failed.locked.named", { browser: target.name }), error: true, retry: true };
        } else if (failReason != null) {
            const reasonKey = `signins.failed.${failReason}`;
            status = { text: I18n.T(I18n.Has(reasonKey) ? reasonKey : "sites.failed"), error: true, retry: true };
        } else if (list == null) {
            status = { text: I18n.T("sites.loading", { browser: target.name }), error: false, loading: true };
        } else if (all.length === 0) {
            status = { text: I18n.T("sites.empty"), error: false };
        } else if (shown.length === 0) {
            status = { text: missing || I18n.T("sites.unmatched"), error: false };
        }
        // The "From" picker only where the dialog has several profiles to offer, as the pane's offer
        // and a passkey notice do; a Settings row has picked its profile already
        // (`settings.tsx:72` `choices={[choice]}`, `site-chooser.tsx:380`).
        const choices = getSignins().choices(importSources);
        let profiles = null;
        if (choices.length > 1 && (importOffer != null || importSite != null)) {
            const profileOptions = [];
            for (const choice of choices) {
                profileOptions.push({ value: `${choice.sourceId}\n${choice.profileId}`, label: choice.label });
            }
            profiles = profileOptions;
        }
        // Changes the dialog's ticked sites, which are this profile's own (`site-chooser.tsx:231-235`).
        function choose(change) {
            const next = {};
            for (const item of all) {
                if (isChosen(item.site)) {
                    next[item.site] = true;
                }
            }
            change(next);
            siteChoice.profile = key;
            siteChoice.chosen = next;
            siteChoice.version += 1;
            refreshImportDialog();
        }
        return {
            scope: siteChoice.scope,
            everything: !some || (all.length > 0 && chosen === all.length),
            chosen,
            total: all.length,
            shown,
            shownChosen,
            isChosen,
            query: siteChoice.query,
            editor: siteSearch,
            ready: list != null && all.length > 0,
            status,
            profiles,
            profile: key,
            version: `${key}:${siteChoice.version}`,
            // Importing everything needs no list: it works while the list is still being read.
            canImport: some ? chosen > 0 : (list == null || all.length > 0),
            Menu,
            // `site-chooser.tsx:454`: the ticked sites stay as they are while "All sites" is picked.
            onScope: (scope) => {
                if (busy) {
                    return;
                }
                siteChoice.scope = scope === "some" ? "some" : "all";
                siteChoice.version += 1;
                refreshImportDialog();
            },
            onToggle: (sName) => {
                if (busy) {
                    return;
                }
                choose((next) => {
                    if (next[sName]) {
                        delete next[sName];
                    } else {
                        next[sName] = true;
                    }
                });
            },
            // Both act on the sites the search shows, which is every site without a search.
            onSelectShown: () => {
                choose((next) => {
                    for (const item of shown) {
                        next[item.site] = true;
                    }
                });
            },
            onClearShown: () => {
                choose((next) => {
                    for (const item of shown) {
                        delete next[item.site];
                    }
                });
            },
            onRetry: () => {
                delete siteFailures[key];
                readSites(target);
                refreshImportDialog();
            },
            single: importSite != null && importSite.name != null,
            missing,
            onProfile: (value) => {
                for (const choice of choices) {
                    if (`${choice.sourceId}\n${choice.profileId}` === value) {
                        setImportTarget(choice);
                        // The person's pick ends the passkey dialog's own search through the profiles
                        // (`site-chooser.tsx:208-211`); the choice between all and some stays.
                        if (importSite != null) {
                            importSite.seeking = false;
                        }
                        siteChoice.version += 1;
                        readSites(importTarget);
                        refreshImportDialog();
                        return;
                    }
                }
            },
        };
    }

    siteSearch.Changed.Connect((value) => {
        siteChoice.query = value;
        siteChoice.version += 1;
        refreshImportDialog();
    });
    // With text in it, Escape clears the search; once empty, it closes the dialog (`site-chooser.tsx:488-505`).
    siteSearch.KeyPressed.Connect((key) => {
        if (key === "Escape" && siteSearch.Text() !== "") {
            siteSearch.SetText("");
        }
    });

    // Settings > Browser's cookie-file import: running, and how the last one ended.
    let cookieFileBusy = false;
    let cookieFileMessage = null;

    // `jobs.ts:186-276` for an `import-file` job: a file names no browser and its cookies are counted.
    function describeCookieFile(res) {
        if (res == null || typeof res.error === "string") {
            const reason = res != null ? res.error : null;
            let key = "settings.failed.import";
            if (reason === "read") {
                key = "signins.failed.read.file";
            } else if (reason === "format") {
                key = "signins.failed.format";
            } else if (reason === "storage") {
                key = "signins.failed.storage";
            }
            return { text: I18n.T(key), error: true, live: true };
        }
        const imported = toNum(res.imported);
        const lost = toNum(res.failed) + toNum(res.protected);
        if (lost > 0) {
            return { text: I18n.T("signins.imported.incomplete", { count: imported, omitted: lost }), error: imported === 0, live: true };
        }
        return { text: I18n.T("signins.imported", { count: imported }), error: imported === 0, live: true };
    }

    // Each browser's icon is kept once a window, and one without an icon is not asked again.
    function importIcon(browserId) {
        const known = importIcons[browserId];
        if (known !== undefined && known !== null) {
            return known === false ? null : known;
        }
        let image = null;
        if (typeof Browser.HistoryImportIcon === "function") {
            let res;
            try {
                res = Browser.HistoryImportIcon(browserId);
            } catch (_e) {
                return null;
            }
            if (res == null) {
                // Still being read off the UI thread: the page draws again when it is.
                return null;
            }
            let kind, data, width, height;
            if (Array.isArray(res)) {
                [kind, data, width, height] = res;
            } else if (typeof res === "object") {
                ({ kind, data, width, height } = res);
            } else if (typeof res === "string") {
                kind = res;
            }
            try {
                if (kind === "rgba") {
                    image = Images.FromRgba(data, width, height);
                } else if (kind === "png") {
                    image = Images.FromEncoded(data);
                } else if (kind == null) {
                    return null;
                }
            } catch (_e) {
                image = null;
            }
        }
        importIcons[browserId] = image != null ? image : false;
        return image;
    }

    // `main.ts:303-320` `clear`: the sign-out runs first (every cookie and the sites' stored data, in
    // the engine) and is whole whatever the history store does; the history goes either way.
    async function runClearBrowsingData() {
        if (clearing) {
            return;
        }
        clearing = true;
        clearNoticeText = null;
        refreshSettings();
        let profOk = true;
        if (typeof Browser.ClearProfileDataAsync === "function") {
            try {
                const res = await Browser.ClearProfileDataAsync();
                profOk = res === true;
            } catch (_e) {
                profOk = false;
            }
        } else {
            const prof = profileContract.Get();
            if (prof != null && typeof prof === "object" && typeof prof.clearData === "function") {
                try {
                    await prof.clearData();
                    profOk = true;
                } catch (_e) {
                    profOk = false;
                }
            }
        }
        let histOk = true;
        if (typeof Browser.HistoryClear === "function") {
            histOk = Browser.HistoryClear() === true;
        }
        clearVisits();
        clearing = false;
        if (!profOk) {
            clearNoticeText = I18n.T("settings.failed.clear");
        } else if (!histOk) {
            clearNoticeText = I18n.T("settings.cleared.history");
        } else {
            clearNoticeText = I18n.T("settings.cleared");
        }
        refreshSettings();
        refresh();
    }

    function renderClearConfirm(view) {
        return getSettings().renderClearConfirm(I18n, view, () => {
            Dialog.Close();
        }, () => {
            Dialog.Close();
            task.spawn(runClearBrowsingData);
        });
    }

    function renderImport(view) {
        const target = importTarget;
        if (target == null) {
            return null;
        }
        const chooser = siteChooserFor(target, importRunning);
        // `site-chooser.tsx:358-373`: with a profile picker, which names the browser, the title does
        // not repeat it; else the browser, and its profile as a badge when it has several.
        const title = (chooser != null && chooser.profiles != null)
            ? { text: I18n.T("settings.import.title") }
            : { text: I18n.T("signins.import", { browser: target.name }), badge: target.badge };
        return getSettings().renderImportDialog(I18n, view, title, importFailure, importBoxes, importRunning, (which, on) => {
            importBoxes = which === "signins"
                ? { signins: on, history: importBoxes.history }
                : { signins: importBoxes.signins, history: on };
            refreshImportDialog();
        }, () => {
            task.spawn(runDialogImport);
        }, () => {
            Dialog.Close();
        }, chooser);
    }

    // Lists and the choice last only while the dialog is open (`site-chooser.tsx:38-39`).
    function dismissImport() {
        importTarget = null;
        importOffer = null;
        importSite = null;
        importFailure = null;
        siteLists = {};
        siteFailures = {};
        siteLoading = {};
        siteChoice = { scope: "all", profile: "", chosen: {}, query: "", version: siteChoice.version + 1 };
        if (siteSearch.Text() !== "") {
            siteSearch.SetText("");
        }
    }

    // Opens the dialog for one browser profile: from Settings > Browser on "All sites", for that
    // profile alone; from the pane's offer on "Only sites I choose" with the list shown, and every
    // profile to pick from (`import-prompt.tsx:90-93` `reveal`).
    function openImport(browserId, profileId, offer) {
        const reveal = offer != null;
        for (const browser of importSources) {
            if (browser.id === browserId) {
                for (const prof of browser.profiles) {
                    if (prof.id === profileId) {
                        // `choices.tsx` `choiceLabel`: the profile's name only for a browser with several.
                        importTarget = {
                            browser: browserId,
                            name: browser.name,
                            profile: profileId,
                            label: browser.profiles.length > 1 ? `${browser.name} · ${prof.name}` : browser.name,
                            badge: browser.profiles.length > 1 ? prof.name : null,
                        };
                        importOffer = offer ?? null;
                        importSite = null;
                        importFailure = null;
                        importBoxes = { signins: true, history: true };
                        // Each opening starts with nothing ticked and reads the lists again.
                        siteLists = {};
                        siteFailures = {};
                        siteLoading = {};
                        siteChoice = { scope: reveal ? "some" : "all", profile: "", chosen: {}, query: "", version: siteChoice.version + 1 };
                        if (siteSearch.Text() !== "") {
                            siteSearch.SetText("");
                        }
                        readSites(importTarget);
                        Dialog.Open("import-history");
                        return;
                    }
                }
            }
        }
    }

    // A page's passkey notice (`panel.tsx:603-615`, `SiteChooserDialog`): the dialog opens on the first
    // browser profile with the list shown and searched for the page's site, and moves on to the first
    // profile that lists exactly that site; it brings that site's sign-in only. A notice that names
    // no site opens the whole dialog, on "All sites" with both boxes (`panel.tsx:607`: no `site`).
    // Without another browser, Settings > Browser says so.
    async function openImportSite(name, choose, tab) {
        // The host lists the browsers off the UI thread, and the first ask in a run only starts that:
        // the dialog waits for the listing as official's does (`site-chooser.tsx:758`), up to 5 s.
        let choices = getSignins().choices(listImportSources());
        for (let i = 0; i < 50; i++) {
            if (choices.length > 0) {
                break;
            }
            await task.wait(0.1);
            choices = getSignins().choices(listImportSources());
        }
        const first = choices[0];
        if (first == null) {
            Layout.OpenSettings("browser");
            return;
        }
        setImportTarget(first);
        importOffer = null;
        importSite = { name: name ?? null, choose, tab, seeking: name != null };
        importFailure = null;
        importBoxes = { signins: true, history: name == null };
        siteLists = {};
        siteFailures = {};
        siteLoading = {};
        // For a site: the list, with nothing chosen until the site is found where the person asked
        // (`site-chooser.tsx:85`).
        siteChoice = { scope: name != null ? "some" : "all", profile: profileKey(importTarget), chosen: {}, query: name || "", version: siteChoice.version + 1 };
        if (siteSearch.Text() !== (name || "")) {
            siteSearch.SetText(name || "");
        }
        readSites(importTarget);
        Dialog.Open("import-history");
    }

    let _settingsPage = null;
    function getSettingsPage() {
        if (_settingsPage != null) {
            return _settingsPage;
        }
        _settingsPage = getSettings().create({
            I18n,
            preferences,
            updatePreferences: (patch) => {
                updatePreferences(patch);
                refreshSettings();
            },
            capabilities: settingsCapabilities,
            sitePermissions: sitePermissionsList,
            permissionRestartNote: () => {
                const eng = Browser.Engine();
                return eng != null && eng.state === "ready" && eng.permissionSync !== true;
            },
            setSitePermission: (origin, permission, setting) => {
                setSitePermission(origin, permission, setting);
                refreshSettings();
            },
            removeSitePermission: (origin, permission) => {
                removeSitePermission(origin, permission);
                refreshSettings();
            },
            clearNotice: () => clearNoticeText,
            cookieCount: () => {
                if (typeof Browser.CookieCount !== "function") {
                    return null;
                }
                try {
                    const count = Browser.CookieCount();
                    return typeof count === "number" ? count : null;
                } catch (_e) {
                    return null;
                }
            },
            clearing: () => clearing,
            requestClearBrowsingData: () => {
                Dialog.Open("clear-data");
            },
            importSources: listImportSources,
            importSourcesLoaded: () => importSourcesLoaded,
            importIcon,
            importMessage: (browserId, profileId) => importResults[`${browserId}\n${profileId}`] ?? null,
            openImport: (browserId, profileId) => {
                openImport(browserId, profileId, null);
            },
            Menu,
            renderImport: (view) => {
                const prof = profileContract.Get();
                if (prof != null && typeof prof === "object" && typeof prof.renderImport === "function") {
                    return prof.renderImport(view);
                }
                return null;
            },
            renderExtensions,
            remoteSignInsEnabled: () => {
                if (typeof Browser.ShareSignIns !== "function" || Browser.ShareSignIns() == null) {
                    return null;
                }
                return preferences().remoteSignIns;
            },
            setRemoteSignIns: (enabled) => {
                // Kept across restarts as official keeps `remote-sign-ins` (`profile/index.ts:118,657-661`).
                updatePreferences({ remoteSignIns: enabled });
                Browser.SetShareSignIns(enabled);
                refreshSettings();
            },
            pickCookieFile: () => {
                if (cookieFileBusy) {
                    return;
                }
                cookieFileBusy = true;
                refreshSettings();
                task.spawn(async () => {
                    let ok = false;
                    let res = null;
                    try {
                        res = await Browser.ImportCookieFileAsync(I18n.T("settings.import.file.pick"));
                        ok = true;
                    } catch (_e) {
                        ok = false;
                    }
                    cookieFileBusy = false;
                    if (ok && res != null && typeof res === "object" && res.cancelled === true) {
                        refreshSettings();
                        return;
                    }
                    cookieFileMessage = describeCookieFile(ok && res != null && typeof res === "object" ? res : null);
                    refreshSettings();
                });
            },
            cookieFileMessage: () => cookieFileMessage,
            cookieFileBusy: () => cookieFileBusy,
        }, refreshSettings);
        return _settingsPage;
    }

    // The pane's sign-in offer (`import-prompt.tsx`): one import at a time, shared by the bar and the
    // card; what it said, and the confirmation that replaces it for 5 s (`CONFIRMATION_MS`).
    let signInRunning = null;
    let signInMessage = null;
    let signInConfirmed = null;
    let signInConfirmToken = 0;

    // `jobs.ts:186-276` for an `import-browser` job: names the browser where the person has to act.
    function describeBrowserImport(choice, res, pages) {
        const browser = choice.sourceName;
        if (res == null || typeof res.error === "string") {
            const reason = res != null ? res.error : null;
            if (reason === "locked") {
                return [{ text: I18n.T("signins.failed.locked.named", { browser }), error: true }, false];
            }
            if (reason === "key" && App.Platform === "macos") {
                return [{ text: I18n.T("signins.failed.keychain", { browser }), error: true }, false];
            }
            if (reason === "key" || reason === "access" || reason === "read" || reason === "storage") {
                return [{ text: I18n.T(`signins.failed.${reason}`), error: true }, false];
            }
            return [{ text: I18n.T("settings.failed.import"), error: true }, false];
        }
        const imported = toNum(res.imported);
        const failedCount = toNum(res.failed);
        const protectedCount = toNum(res.protected);
        const loss = failedCount > 0 ? "other" : (protectedCount > 0 ? "protected" : null);
        if (imported === 0 && loss === "protected") {
            return [{ text: I18n.T("signins.protected.named", { browser }), error: true }, false];
        }
        if (imported === 0 && loss != null && pages === 0) {
            return [{ text: I18n.T("signins.imported.none.from", { browser }), error: true }, false];
        }
        if (loss != null) {
            return [{ text: I18n.T("signins.imported.partial.named", { browser }), error: false }, imported > 0];
        }
        if (imported > 0) {
            const key = pages > 0 ? "signins.imported.history.from" : "signins.imported.from";
            return [{ text: I18n.T(key, { browser }), error: false }, true];
        }
        if (pages > 0) {
            return [{ text: I18n.T("signins.imported.history.only.from", { browser }), error: false }, true];
        }
        return [{ text: I18n.T("signins.imported.none.from", { browser }), error: true }, false];
    }

    function closeSignInConfirmation() {
        signInConfirmed = null;
        signInMessage = null;
        refresh();
    }

    // How the offer's import went: what it brought, in place of the offer for 5 s or until closed, or
    // why it brought nothing, under the offer (`import-prompt.tsx:43-79`). Cookies that came in load
    // the pane's page again (`panel.tsx:594-598`) and end the offer for good (`jobs.ts:114-115`).
    function signInOutcome(choice, message, confirmed, cookies, tab) {
        if (cookies > 0) {
            updatePreferences({ welcomed: true });
            if (tab != null && tab.Url() !== "" && tab.Url() !== "about:blank") {
                tab.Reload();
            }
        }
        if (confirmed) {
            signInConfirmed = { choice, text: message.text };
            signInConfirmToken += 1;
            const token = signInConfirmToken;
            task.delay(5, () => {
                if (signInConfirmToken === token && signInConfirmed != null) {
                    closeSignInConfirmation();
                }
            });
        } else {
            signInMessage = message;
        }
    }

    // The dialog's Import (`site-chooser.tsx:250-266`): the ticked parts, sign-ins then history, as one
    // job. A clean import closes the dialog and its row says so; a partial or failed one stays open
    // and says why (`:164-198`). Cookies that came in end the pane's offer (`jobs.ts:114-115`).
    async function runDialogImport() {
        const target = importTarget;
        const curSite = importSite;
        // Opened for a page's site (`single`), the import is that site's sign-in and no history
        // (`site-chooser.tsx:259-261`).
        const single = curSite != null && curSite.name != null;
        if (target == null || importRunning || !(single || importBoxes.signins || importBoxes.history)) {
            return;
        }
        const offer = importOffer;
        const boxes = single ? { signins: true, history: false } : importBoxes;
        // Every site under "All sites", or with every one ticked; else the ticked ones, in the list's order.
        const chooser = siteChooserFor(target, false);
        if (chooser != null && !chooser.canImport) {
            return;
        }
        let sites = null;
        if (chooser != null && !chooser.everything) {
            const picked = [];
            for (const item of (siteLists[profileKey(target)] || [])) {
                if (chooser.isChosen(item.site)) {
                    picked.push(item.site);
                }
            }
            sites = picked;
        }
        importRunning = true;
        importFailure = null;
        refreshImportDialog();
        // The offer's buttons wait while its import runs (`import-prompt.tsx:40`).
        if (offer != null) {
            offerImporting = true;
            signInMessage = null;
            refresh();
        }
        let res = { imported: 0, failed: 0, protected: 0 };
        if (boxes.signins) {
            try {
                const out = await Browser.ImportSignInsAsync(target.browser, target.profile, sites);
                res = (out != null && typeof out === "object") ? out : null;
            } catch (_e) {
                res = null;
            }
        }
        // `main.ts:285-296`: history comes only after sign-ins that did not fail, and never fails the
        // import: history that cannot be read is no pages.
        let pages = 0;
        const signedIn = res != null && typeof res.error !== "string";
        if (boxes.history && signedIn) {
            if (typeof Browser.HistoryImportProfileAsync === "function") {
                try {
                    const hres = await Browser.HistoryImportProfileAsync(target.browser, target.profile);
                    if (hres != null && typeof hres === "object" && typeof hres.imported === "number") {
                        pages = hres.imported;
                    }
                } catch (_e) {}
            } else if (typeof Browser.HistoryImportProfile === "function") {
                try {
                    const hres = Browser.HistoryImportProfile(target.browser, target.profile);
                    if (hres != null && typeof hres === "object" && typeof hres.imported === "number") {
                        pages = hres.imported;
                    }
                } catch (_e) {}
            }
        }
        importRunning = false;
        offerImporting = false;
        const choice = { sourceId: target.browser, sourceName: target.name, profileId: target.profile, label: target.label };
        const [message, confirmed] = describeBrowserImport(choice, res, pages);
        const cookies = (res != null && typeof res.imported === "number") ? res.imported : 0;
        const loss = res != null && (toNum(res.failed) > 0 || toNum(res.protected) > 0);
        const clean = signedIn && !loss && (cookies > 0 || pages > 0);
        if (offer != null) {
            signInOutcome(choice, message, confirmed, cookies, offer.tab);
        } else if (curSite != null && cookies > 0) {
            // The passkey notice goes and its page loads again, now signed in (`panel.tsx:609-615`).
            try {
                Browser.EndPasskeyNotice(curSite.tab);
            } catch (_e) {}
            const tab = Browser.Get(curSite.tab);
            if (tab != null && tab.Url() !== "" && tab.Url() !== "about:blank") {
                tab.Reload();
            }
            if (!preferences().welcomed) {
                updatePreferences({ welcomed: true });
            }
        } else if (cookies > 0 && !preferences().welcomed) {
            updatePreferences({ welcomed: true });
        }
        // The dialog may have closed while it ran; the row still says how it went.
        const open = importTarget === target;
        if (clean || !open) {
            importResults[`${target.browser}\n${target.profile}`] = { text: message.text, error: message.error, live: true };
        }
        if (clean && open) {
            Dialog.Close();
        } else if (open) {
            importFailure = { text: message.text, error: message.error, live: true };
            refreshImportDialog();
        }
        refresh();
        refreshSettings();
    }

    // Brings the profile's sign-ins and its history (`import-prompt.tsx:84-85`, both ticked); cookies
    // that came in load the pane's page again (`panel.tsx:594-598`) and end the offer for good.
    async function runSignIns(choice, tab) {
        if (signInRunning != null) {
            return;
        }
        signInRunning = choice;
        signInMessage = null;
        refresh();
        let ok = false;
        let res = null;
        try {
            res = await Browser.ImportSignInsAsync(choice.sourceId, choice.profileId);
            ok = true;
        } catch (_e) {
            ok = false;
        }
        let pages = 0;
        // The history read runs off the UI thread (`HistoryImportProfileAsync`) where the host has it,
        // and only after sign-ins that did not fail (`main.ts:285-296`).
        if (ok && res != null && typeof res === "object" && typeof res.error !== "string") {
            if (typeof Browser.HistoryImportProfileAsync === "function") {
                try {
                    const hres = await Browser.HistoryImportProfileAsync(choice.sourceId, choice.profileId);
                    if (hres != null && typeof hres === "object" && typeof hres.imported === "number") {
                        pages = hres.imported;
                    }
                } catch (_e) {}
            } else if (typeof Browser.HistoryImportProfile === "function") {
                try {
                    const hres = Browser.HistoryImportProfile(choice.sourceId, choice.profileId);
                    if (hres != null && typeof hres === "object" && typeof hres.imported === "number") {
                        pages = hres.imported;
                    }
                } catch (_e) {}
            }
        }
        signInRunning = null;
        const result = (ok && res != null && typeof res === "object") ? res : null;
        const [message, confirmed] = describeBrowserImport(choice, result, pages);
        const cookies = (result != null && typeof result.imported === "number") ? result.imported : 0;
        signInOutcome(choice, message, confirmed, cookies, tab);
        refresh();
        refreshSettings();
    }

    function renderSignInOffer(view, tab, variant, width) {
        if (typeof Browser.ImportSignInsAsync !== "function" || !Browser.Available()) {
            return null;
        }
        const offering = !preferences().welcomed;
        if (!offering && signInConfirmed == null) {
            return null;
        }
        const mod = getSignins();
        return mod.render({
            I18n,
            Menu,
            choices: () => mod.choices(listImportSources()),
            icon: importIcon,
            blocked: () => signInRunning != null || offerImporting,
            importing: (choice) => signInRunning != null && signInRunning.sourceId === choice.sourceId && signInRunning.profileId === choice.profileId,
            message: () => signInMessage,
            confirmed: () => signInConfirmed,
            run: (choice) => {
                task.spawn(() => runSignIns(choice, tab));
            },
            choose: (choice) => {
                openImport(choice.sourceId, choice.profileId, { tab });
            },
            decline: () => {
                updatePreferences({ welcomed: true });
                refresh();
            },
            more: () => {
                Layout.OpenSettings("browser");
            },
            close: closeSignInConfirmation,
        }, view, variant, offering, width);
    }

    function renderSettingsPage(view, props) {
        // Official's jobs live with the page (`settings.tsx:54`): a visit after leaving it shows
        // the count again, not the last clear's outcome. A page has no "left" signal, so a render
        // two seconds or more after the last one counts as a new visit.
        const now = Math.floor(Date.now() / 1000);
        if (clearNoticeDrawn && settingsDrawnAt != null && now - settingsDrawnAt >= 2 && !clearing) {
            clearNoticeText = null;
        }
        settingsDrawnAt = now;
        clearNoticeDrawn = clearNoticeText != null;
        return getSettingsPage().render(view, props);
    }

    return {
        listImportSources,
        renderClearConfirm,
        renderImport,
        dismissImport,
        openImportSite,
        renderSignInOffer,
        renderSettingsPage,
    };
}

module.exports = { create };
