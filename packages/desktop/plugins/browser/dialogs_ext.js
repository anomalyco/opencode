// Lazily loaded controller for Settings > Browser's Extensions section, the Add Extension dialog,
// and its Chromium browser-profile selector popover. Keeping these cold handlers out of `init.js`
// avoids parsing them until the user opens Extensions UI.

function create(deps) {
    const {
        I18n,
        Browser,
        Popover,
        Dialog,
        Toast,
        extLinkEditor,
        extensionsStore,
        storedExtensions,
        getExtensions,
        listImportSources,
        refreshSettings,
        refreshExtDialog,
    } = deps;
    let extDialogState = {
        busy: null,
        installingId: null,
        choices: [],
        selectedKey: null,
        candidates: [],
        candidatesLoaded: false,
        review: null,
        showAllSites: false,
        approving: false,
        message: null,
    };

    extLinkEditor.Changed.Connect(() => {
        refreshExtDialog();
    });

    function reloadExtCandidates() {
        const choice = getExtensions().findChoice(extDialogState.choices, extDialogState.selectedKey);
        if (choice == null) {
            extDialogState.candidates = [];
            extDialogState.candidatesLoaded = true;
            return;
        }
        const list = typeof Browser.ExtBrowserList === "function"
            ? Browser.ExtBrowserList(choice.sourceId, choice.profileId, storedExtensions())
            : [];
        extDialogState.candidates = Array.isArray(list) ? list : [];
        extDialogState.candidatesLoaded = true;
    }

    function openAddExtensionDialog() {
        // The browsers and profiles of the page's import rows, the one used last first, the
        // Chromium ones only (`settings.tsx:90`, `:474`; `profile/sources.ts:149-165`): the page
        // that opens the dialog already lists them. A profile without extensions says so.
        const sources = [];
        for (const browser of listImportSources()) {
            if (browser.engine === "chromium") {
                sources.push({ id: browser.id, name: browser.name, profiles: browser.profiles });
            }
        }
        const ext = getExtensions();
        const choices = ext.flattenChoices(sources);
        extDialogState = {
            busy: null,
            installingId: null,
            choices,
            selectedKey: choices.length > 0 ? ext.choiceKey(choices[0]) : null,
            candidates: [],
            candidatesLoaded: false,
            review: null,
            showAllSites: false,
            approving: false,
            message: null,
        };
        extLinkEditor.SetText("");
        reloadExtCandidates();
        Dialog.Open("add-extension");
        extLinkEditor.Focus();
    }

    function handleStageResult(res) {
        extDialogState.busy = null;
        extDialogState.installingId = null;
        if (res != null && typeof res === "object" && res.type === "review" && res.review != null && typeof res.review === "object") {
            extDialogState.review = res.review;
            extDialogState.showAllSites = false;
            extDialogState.message = null;
        } else if (res != null && typeof res === "object" && res.type === "cancelled") {
            // User dismissed folder dialog or superseded an older stage.
        } else if (res != null && typeof res === "object" && res.type === "failed") {
            extDialogState.message = {
                text: getExtensions().failureMessage(I18n, res.reason),
                error: true,
                compatibility: null,
            };
        } else {
            extDialogState.message = {
                text: I18n.T("settings.failed.install"),
                error: true,
                compatibility: null,
            };
        }
        refreshExtDialog();
    }

    function startStoreInstall() {
        if (extDialogState.busy != null || extDialogState.approving) {
            return;
        }
        const url = extLinkEditor.Text().trim();
        if (url === "") {
            return;
        }
        extDialogState.busy = "install-store";
        extDialogState.installingId = null;
        extDialogState.message = null;
        extLinkEditor.SetText("");
        refreshExtDialog();
        task.spawn(async () => {
            let res = null;
            try {
                res = await Browser.ExtStageStoreAsync(url, storedExtensions());
            } catch (_e) {
                res = null;
            }
            handleStageResult(res);
        });
    }

    function startBrowserInstall(sourceId, profileId, extId) {
        if (extDialogState.busy != null || extDialogState.approving) {
            return;
        }
        extDialogState.busy = "install-browser";
        extDialogState.installingId = extId;
        extDialogState.message = null;
        refreshExtDialog();
        task.spawn(async () => {
            let res = null;
            try {
                res = await Browser.ExtStageBrowserAsync(sourceId, profileId, extId, storedExtensions());
            } catch (_e) {
                res = null;
            }
            handleStageResult(res);
        });
    }

    function startFolderInstall() {
        if (extDialogState.busy != null || extDialogState.approving) {
            return;
        }
        extDialogState.busy = "install-folder";
        extDialogState.installingId = null;
        extDialogState.message = null;
        refreshExtDialog();
        const pickTitle = I18n.T("settings.extensions.folder.pick");
        task.spawn(async () => {
            let res = null;
            try {
                res = await Browser.ExtStageFolderAsync(pickTitle, storedExtensions());
            } catch (_e) {
                res = null;
            }
            handleStageResult(res);
        });
    }

    function approveExtReview(token) {
        if (extDialogState.approving) {
            return;
        }
        extDialogState.approving = true;
        refreshExtDialog();
        task.spawn(async () => {
            let ok = false;
            let res = null;
            try {
                res = await Browser.ExtApproveAsync(token, storedExtensions());
                ok = true;
            } catch (_e) {
                ok = false;
            }
            extDialogState.approving = false;
            extDialogState.review = null;
            extDialogState.showAllSites = false;
            if (ok && res != null && typeof res === "object" && res.type === "installed" && Array.isArray(res.records)) {
                extensionsStore.Set(res.records);
                if (typeof Browser.ExtSync === "function") {
                    Browser.ExtSync(res.records, true);
                }
                if (res.extension != null && typeof res.extension === "object") {
                    extDialogState.message = getExtensions().installedMessage(I18n, res.extension);
                }
                reloadExtCandidates();
                refreshSettings();
            } else {
                const reason = (ok && res != null && typeof res === "object") ? res.reason : null;
                extDialogState.message = {
                    text: getExtensions().failureMessage(I18n, reason),
                    error: true,
                    compatibility: null,
                };
            }
            refreshExtDialog();
        });
    }

    function cancelExtReview() {
        if (typeof Browser.ExtCancelReview === "function") {
            Browser.ExtCancelReview();
        }
        extDialogState.review = null;
        extDialogState.showAllSites = false;
        refreshExtDialog();
    }

    return {
        renderProfileMenu(view) {
            return getExtensions().renderProfileMenu(
                extDialogState.choices,
                extDialogState.selectedKey,
                I18n.T("settings.extensions.browser.select"),
                view,
                (key) => {
                    Popover.Close();
                    extDialogState.selectedKey = key;
                    reloadExtCandidates();
                    refreshExtDialog();
                }
            );
        },
        renderAddDialog(view) {
            return getExtensions().renderAddDialog({
                I18n,
                linkEditor: extLinkEditor,
                state: extDialogState,
                profileMenuOpen: Popover.IsOpen("ext-browser-profile"),
                onAddLink: startStoreInstall,
                onSelectProfile: (key) => {
                    extDialogState.selectedKey = key;
                    reloadExtCandidates();
                    refreshExtDialog();
                },
                onOpenProfileMenu: () => {
                    Popover.Toggle({
                        id: "ext-browser-profile",
                        anchorKey: "ext-browser-profile-btn",
                        // `settings.tsx:692` `placement="bottom-start"`; the select's gutter is 6
                        // (`runtime/plugin/ui.tsx:208`).
                        side: "bottom",
                        align: "start",
                        gap: 6,
                    });
                },
                onAddFromBrowser: startBrowserInstall,
                onPickFolder: startFolderInstall,
                onToggleSites: () => {
                    extDialogState.showAllSites = !extDialogState.showAllSites;
                    refreshExtDialog();
                },
                onApprove: approveExtReview,
                onCancelReview: cancelExtReview,
                onClose: () => {
                    Dialog.Close();
                },
            }, view);
        },
        onDismiss() {
            Popover.Close();
            if (typeof Browser.ExtCancelReview === "function") {
                Browser.ExtCancelReview();
            }
            extDialogState.review = null;
            extDialogState.showAllSites = false;
            extDialogState.approving = false;
            extDialogState.busy = null;
            extDialogState.installingId = null;
            extDialogState.message = null;
            extLinkEditor.SetText("");
        },
        renderSettingsSection(view) {
            const rawList = typeof Browser.ExtList === "function" ? Browser.ExtList(storedExtensions()) : [];
            const list = Array.isArray(rawList) ? rawList : [];
            return getExtensions().renderSettingsSection({
                I18n,
                available: Browser.Available(),
                busy: extDialogState.busy != null || extDialogState.approving,
                list,
                onOpenAdd: openAddExtensionDialog,
                onToggle: (id, enabled) => {
                    const res = typeof Browser.ExtSetEnabled === "function"
                        ? Browser.ExtSetEnabled(id, enabled, storedExtensions())
                        : null;
                    if (res != null && typeof res === "object" && res.ok === true && Array.isArray(res.records)) {
                        extensionsStore.Set(res.records);
                    } else {
                        Toast.Error(I18n.T("settings.failed.extension"));
                    }
                    refreshSettings();
                },
                onRemove: (id) => {
                    const res = typeof Browser.ExtRemove === "function"
                        ? Browser.ExtRemove(id, storedExtensions())
                        : null;
                    if (res != null && typeof res === "object" && res.ok === true && Array.isArray(res.records)) {
                        extensionsStore.Set(res.records);
                    } else {
                        Toast.Error(I18n.T("settings.failed.extension"));
                    }
                    refreshSettings();
                },
            }, view);
        },
    };
}

module.exports = { create };
