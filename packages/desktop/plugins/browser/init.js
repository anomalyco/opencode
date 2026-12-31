// Desktop's built-in browser plugin (`packages/gui-plugins/src/browser`): one side-region tab per
// page of the session (`browser:<page id>`), titled by its page with activity dot; the pane with
// its reorganized toolbar, left-elided punycode address bar, two-view Site info popover, '...'
// options popover + More tools submenu, Find in page bar, Refusal notices with 500 ms activation
// delay, Device toolbar, plain-language error page, and new tab page.

const plugin = require("@opencode/plugin");

let _extensions = null;
function getExtensions() {
    return _extensions || (_extensions = require("./extensions.js"));
}

// Lightweight boot-time constants mirroring their lazily loaded sub-modules so waking for
// commands, Settings, or dormant record capture never parses unused browser UI modules.
const DEFAULT_PREFS = Object.freeze({
    linksInOpenCode: false,
    agentPages: true,
    advanced: false,
    welcomed: false,
    remoteSignIns: false,
    muteAgent: true,
    muteHidden: false,
});

function normalizePreferences(raw) {
    if (raw == null || typeof raw !== "object") {
        return { ...DEFAULT_PREFS };
    }
    return {
        linksInOpenCode: raw.linksInOpenCode === true,
        agentPages: raw.agentPages !== false,
        advanced: raw.advanced === true,
        welcomed: raw.welcomed === true,
        remoteSignIns: raw.remoteSignIns === true,
        muteAgent: raw.muteAgent !== false,
        muteHidden: raw.muteHidden === true,
    };
}

function settingsEntries(i18n, caps) {
    const out = [
        {
            id: "settings-browser-links",
            title: i18n.T("settings.links.title"),
            description: i18n.T("settings.links.description"),
            keywords: "links open system default browser opencode's browser web shift click",
        },
        {
            id: "settings-browser-mute-agent",
            title: i18n.T("settings.sound.muteAgent.title"),
            description: i18n.T("settings.sound.muteAgent.description"),
            keywords: "sound audio mute speaker agent tabs quiet volume",
        },
        {
            id: "settings-browser-mute-hidden",
            title: i18n.T("settings.sound.muteHidden.title"),
            description: i18n.T("settings.sound.muteHidden.description"),
            keywords: "sound audio mute speaker background hidden tabs quiet volume",
        },
        {
            id: "settings-browser-agent-pages",
            title: i18n.T("settings.agentPages.title"),
            description: i18n.T("settings.agentPages.description"),
            keywords: "open the browser when the agent shows a page agent preview automatic browser pane tab file",
        },
        {
            id: "settings-browser-sites",
            title: i18n.T("settings.sites.title"),
            keywords: "site permissions camera microphone location notifications clipboard",
        },
        {
            id: "settings-browser-cookies",
            title: i18n.T("settings.cookies.title"),
            keywords: "cookies sign out browsing data history clear",
        },
    ];
    if (caps.import) {
        out.push({
            id: "settings-browser-import",
            title: i18n.T("settings.import.title"),
            keywords: "import cookies history chrome edge firefox safari helium arc brave sign in",
        });
    }
    if (caps.extensions) {
        out.push({
            id: "settings-browser-extensions",
            title: i18n.T("settings.extensions.title"),
            keywords: "extensions",
        });
    }
    if (caps.remoteSignIns) {
        out.push({
            id: "settings-browser-remote",
            title: i18n.T("settings.remote.title"),
            description: i18n.T("settings.remote.description"),
            keywords: "remote server sign in cookies share",
        });
    }
    return out;
}

// The panel's id: its tabs key as `browser:<page id>`, as Desktop's.
const PANEL = "main";

function pageUrl(tab) {
    const url = tab.Url();
    return url === "about:blank" ? "" : url;
}

function isServerFile(url) {
    return url.startsWith("workspace://") || url.startsWith("artifact://") || url.startsWith("oc-preview://");
}

module.exports = plugin.defineWindow((ctx) => {
    const I18n = ctx.GetService("I18n");
    const Sessions = ctx.GetService("Sessions");
    const Browser = ctx.GetService("Browser");
    const Layout = ctx.GetService("Layout");
    const App = ctx.GetService("App");
    const Store = ctx.GetService("Store");
    const Contracts = ctx.GetService("Contracts");
    const System = ctx.GetService("System");
    const Toast = ctx.GetService("Toast");
    const Composer = ctx.GetService("Composer");
    const Server = ctx.GetService("Server");
    const Servers = ctx.GetService("Servers");
    const Popover = ctx.GetService("Popover");
    const Dialog = ctx.GetService("Dialog");
    const Menu = ctx.GetService("Menu");
    const Images = ctx.GetService("Images");
    const Workspace = ctx.GetService("Workspace");

    // The window's address field, find field, extension store link field, and import site search
    // field — allocated in fixed setup order so `(plugin, index)` editor handles stay stable across
    // hot reloads regardless of which dialog opens first.
    const editor = ctx.CreateEditor("");
    const findEditor = ctx.CreateEditor("");
    const extLinkEditor = ctx.CreateEditor("");
    const siteSearch = ctx.CreateEditor("");
    const stored = Store.Value("history", { visits: [] });
    const prefsStore = Store.Value("preferences", { linksInOpenCode: false, agentPages: true, advanced: false, welcomed: false });
    const sitePermsStore = Store.Value("rune.sitePermissions", []);
    const bannerGateStore = Store.Value("rune.bannerGate", "browse");
    const extensionsStore = Store.Value("extensions", []);
    const extContract = Contracts.Use("browser.extensions");
    const profileContract = Contracts.Use("browser.profile");

    // Window-half redraw signal: bumps only this plugin half's epoch without invalidating unrelated plugins.
    const changed = ctx.CreateSignal();
    let serverConnected = true;

    function refresh() {
        changed.Fire();
    }

    function visits() {
        const value = stored.Get();
        return value != null && typeof value === "object" && Array.isArray(value.visits) ? value.visits : [];
    }

    function clearVisits() {
        stored.Set({ visits: [] });
    }

    const deviceEnabled = App.Channel === "local" || App.Channel === "dev";
    let _device = null;
    function getDevice() {
        if (!deviceEnabled) {
            return null;
        }
        return _device || (_device = require("./device.js")(ctx, I18n, Popover, refresh));
    }

    let _addressBar = null;
    function getAddressBar() {
        return _addressBar || (_addressBar = require("./address_bar.js").create({
            Browser,
            editor,
            visits,
            forgetVisit: (url) => getTabs().forgetVisit(url),
            ensureAdopted: () => getTabs().ensureAdopted(),
            pageUrl,
            refresh,
        }));
    }

    let _findBar = null;
    function getFindBar() {
        return _findBar || (_findBar = require("./find_bar.js").create({
            Browser,
            findEditor,
            refresh,
        }));
    }

    let _siteInfo = null;
    function getSiteInfo() {
        return _siteInfo || (_siteInfo = require("./site_info.js").create({
            I18n,
            Browser,
            Server,
            Servers,
            Toast,
            Popover,
            prefsStore,
            sitePermsStore,
            preferences,
            pageUrl,
            openSettings: () => act("settings", null, "settings-browser-sites"),
            refresh,
        }));
    }

    let _actions = null;
    function getActions() {
        return _actions || (_actions = require("./actions.js").create({
            I18n,
            Sessions,
            Browser,
            Layout,
            App,
            System,
            Toast,
            Composer,
            Server,
            Popover,
            Menu,
            Workspace,
            editor,
            deviceEnabled,
            getDevice,
            pageUrl,
            isServerFile,
            visits,
            clearVisits,
            edit,
            dispatch: (event) => getAddressBar().dispatch(event),
            epoch: (tab) => getAddressBar().epoch(tab),
            openFind,
            stepFind,
            closeFind: (tab, restoreFocus) => getFindBar().close(tab, restoreFocus),
            toggleSite: (tab) => getSiteInfo().toggle(tab),
            dismissRefusal: (tab) => getTabs().dismissRefusal(tab),
            dismissFailure: (tabId) => getTabs().dismissFailure(tabId),
            dismissVideoNotice: (tab) => getTabs().dismissVideoNotice(tab),
            dismissDownload: (tab) => getTabs().dismissDownload(tab),
        }));
    }

    let _tabs = null;
    function getTabs() {
        return _tabs || (_tabs = require("./tabs.js").create({
            I18n,
            Sessions,
            Browser,
            System,
            Server,
            Popover,
            editor,
            findEditor,
            stored,
            extensionsStore,
            deviceEnabled,
            getDevice,
            hasDevice: () => _device != null,
            getExtensions,
            getImportDialogs,
            hasImportDialogs: () => _importDialogs != null,
            isServerConnected: () => serverConnected,
            bannerGate: () => bannerGateStore.Get(),
            preferences,
            pageUrl,
            isServerFile,
            visits,
            refresh,
            getAddressState: () => getAddressBar().getState(),
            epoch: (tab) => getAddressBar().epoch(tab),
            peekEpoch: (id) => (_addressBar != null ? _addressBar.peekEpoch(id) : undefined),
            followTab: (id, curEpoch) => {
                if (_addressBar != null) {
                    _addressBar.followTab(id, curEpoch);
                }
            },
            takeTypedNav: (id) => (_addressBar != null ? _addressBar.takeTypedNav(id) : undefined),
            deleteAddressTab: (id) => {
                if (_addressBar != null) {
                    _addressBar.deleteTab(id);
                }
            },
            edit,
            findView: (tab) => (_findBar != null ? _findBar.view(tab) : null),
            onFindNavigate: (id, tab) => {
                if (_findBar != null) {
                    _findBar.onNavigate(id, tab);
                }
            },
            deleteFindTab: (id) => {
                if (_findBar != null) {
                    _findBar.deleteTab(id);
                }
            },
            act,
            videoNoticeAction: (tab, url) => getActions().videoNoticeAction(tab, url),
        }));
    }

    function edit(tab) {
        getAddressBar().edit(tab);
    }

    function openFind(tab) {
        getFindBar().open(tab);
    }

    function stepFind(tab, forward) {
        if (_findBar != null) {
            _findBar.step(tab, forward);
        }
    }

    function act(what, tab, arg) {
        getActions().act(what, tab, arg);
    }

    editor.FocusChanged.Connect((focused) => {
        getAddressBar().onFocusChanged(focused);
    });
    editor.Changed.Connect((value) => {
        if (_addressBar != null) {
            _addressBar.onChanged(value);
        }
    });
    if (Browser.AddressSelectionChanged != null) {
        Browser.AddressSelectionChanged.Connect((sel) => {
            if (_addressBar != null) {
                _addressBar.onSelectionChanged(sel);
            }
        });
    }
    editor.Submitted.Connect(() => {
        if (_addressBar != null) {
            _addressBar.onSubmitted();
        }
    });
    editor.KeyPressed.Connect((key) => {
        if (_addressBar != null) {
            _addressBar.onKeyPressed(key);
        }
    });

    findEditor.Changed.Connect((value) => {
        if (_findBar != null) {
            _findBar.onChanged(value);
        }
    });
    findEditor.Submitted.Connect(() => {
        if (_findBar != null) {
            _findBar.onSubmitted();
        }
    });
    findEditor.KeyPressed.Connect((key) => {
        if (_findBar != null) {
            _findBar.onKeyPressed(key);
        }
    });

    Browser.Changed.Connect((id) => {
        getTabs().onBrowserChanged(id);
    });

    if (Server.Connected != null) {
        Server.Connected.Connect((up) => {
            if (serverConnected === up) {
                return;
            }
            serverConnected = up;
            if (Browser.Tabs().length > 0) {
                refresh();
            }
        });
    }

    if (Browser.SiteBack != null) {
        Browser.SiteBack.Connect(() => {
            if (_siteInfo != null) {
                _siteInfo.onSiteBack();
            }
        });
    }

    ctx.AddPopover({
        id: "site",
        title: I18n.T("site.info"),
        render: (view, props) => getSiteInfo().render(view, props),
    });

    ctx.AddPopover({
        id: "options",
        title: I18n.T("options"),
        render: (view, props) => getActions().renderOptionsMain(view, props),
    });

    ctx.AddPopover({
        id: "more-tools",
        title: I18n.T("menu.more"),
        render: (view, props) => getActions().renderOptionsMore(view, props),
    });

    ctx.AddPopover({
        id: "extensions",
        title: I18n.T("settings.extensions.title"),
        render: (view, props) => getTabs().renderExtensionsPopover(view, props),
    });

    ctx.AddPanel({
        id: PANEL,
        title: I18n.T("tab.title"),
        icon: "globe",
        launcher: false,
        transient: true,
        list: (sid, open) => {
            const items = Browser.List(sid, open);
            if (items.length === 0) {
                return [];
            }
            return getTabs().list(items);
        },
        label: (view, props) => getTabs().renderLabel(view, props),
        render: (view, props) => getTabs().renderPanel(view, props),
        onFocus: (props) => getTabs().onFocus(props),
        onClose: (props) => getTabs().onClose(props),
        closedTab: (props) => getTabs().closedTab(props),
        restore: (props, data) => getTabs().restore(props, data),
    });

    ctx.AddCommand({
        id: "open",
        title: I18n.T("command.open"),
        group: I18n.T("command.category.view"),
        bind: App.Platform === "macos" ? "ctrl+mod+b" : "ctrl+alt+b",
        editable: true,
        requiresSession: true,
        run: () => {
            if (!Browser.Available()) {
                return false;
            }
            const mode = Layout.RegionFocused() ? "address" : "kept";
            task.spawn(() => getTabs().openNew(null, mode));
            return null;
        },
    });

    // Sound across every session's pages: find the one playing, or silence them all.
    function soundTabs(audio) {
        return Browser.Tabs(null).filter((tab) => typeof tab.Audio === "function" && tab.Audio() === audio);
    }
    function heardTab() {
        return Browser.Tabs(null).find((tab) => typeof tab.Heard === "function" && tab.Heard());
    }
    ctx.AddCommand({
        id: "playing",
        title: I18n.T("command.playing"),
        group: I18n.T("command.category.view"),
        enabled: () => heardTab() != null,
        run: () => {
            const tab = heardTab();
            if (tab == null) {
                return false;
            }
            tab.Reveal();
            return null;
        },
    });
    ctx.AddCommand({
        id: "muteAll",
        title: I18n.T("command.muteAll"),
        group: I18n.T("command.category.view"),
        enabled: () => soundTabs("playing").length > 0,
        run: () => {
            for (const tab of soundTabs("playing")) {
                tab.Mute();
            }
            return null;
        },
    });
    ctx.AddCommand({
        id: "unmuteAll",
        title: I18n.T("command.unmuteAll"),
        group: I18n.T("command.category.view"),
        enabled: () => soundTabs("muted").length > 0,
        run: () => {
            for (const tab of soundTabs("muted")) {
                tab.Unmute();
            }
            return null;
        },
    });

    // The routed session's page on screen, for F5.
    ctx.AddCommand({
        id: "reload",
        title: I18n.T("command.reload"),
        group: I18n.T("command.category.view"),
        bind: "f5",
        editable: true,
        requiresSession: true,
        run: () => {
            const tab = Browser.Selected(null);
            if (tab == null || pageUrl(tab) === "") {
                return false;
            }
            tab.Reload();
            return null;
        },
    });

    // Pane-scoped commands (`packages/gui-plugins/src/browser/renderer.tsx`, `scope: "#browser-panel"`):
    // only offered while a browser tab has focus so chords like `mod+shift+c` stay the terminal's copy outside the pane.
    function scoped(id, bind, hidden, title, handler, follows) {
        const cmd = {
            id,
            title,
            group: I18n.T("command.category.view"),
            bind,
            hidden,
            editable: true,
            requiresSession: true,
            enabled: () => Browser.Focused() != null,
            run: () => {
                const tab = Browser.Focused();
                if (tab == null || !handler(tab)) {
                    return false;
                }
                return null;
            },
        };
        if (follows != null) {
            cmd.follows = follows;
        }
        ctx.AddCommand(cmd);
    }
    scoped("reloadPage", "mod+r", true, I18n.T("command.reload"), (tab) => {
        tab.Reload();
        return true;
    });
    scoped("hardReload", App.Platform === "macos" ? "mod+alt+r" : "ctrl+f5", false, I18n.T("menu.hardReload"), (tab) => {
        if (pageUrl(tab) === "") {
            return false;
        }
        act("hard.reload", tab);
        return true;
    });
    scoped("find", "mod+f", false, I18n.T("find.open"), (tab) => {
        if (pageUrl(tab) === "" || tab.LoadError() != null) {
            return false;
        }
        openFind(tab);
        return true;
    });
    scoped("find.next", App.Platform === "macos" ? "mod+g" : "mod+g,f3", false, I18n.T("find.next"), (tab) => {
        if (pageUrl(tab) === "" || tab.LoadError() != null) {
            return false;
        }
        act("find.next", tab);
        return true;
    });
    scoped("find.previous", App.Platform === "macos" ? "mod+shift+g" : "mod+shift+g,shift+f3", false, I18n.T("find.previous"), (tab) => {
        if (pageUrl(tab) === "" || tab.LoadError() != null) {
            return false;
        }
        act("find.previous", tab);
        return true;
    });
    if (deviceEnabled) {
        scoped("toggleToolbar", "mod+shift+m", false, I18n.T("command.toggleToolbar"), (tab) => {
            if (pageUrl(tab) === "" || tab.LoadError() != null) {
                return false;
            }
            getDevice().toggle(tab);
            // The toggle is an item of the Options menu, so the shortcut leaves the keyboard where choosing that item
            // does: on the menu's button (`panel.tsx` `toggleToolbar`).
            Layout.Focus("browser-options");
            return true;
        });
    }
    scoped("address", "mod+l", false, I18n.T("command.address"), (tab) => {
        edit(tab);
        return true;
    });
    // Ctrl+W is the shell's `tab.close`: Settings > Shortcuts lists that one (Desktop's `follows`).
    scoped("close", "mod+w", true, I18n.T("command.close"), (tab) => {
        tab.Close();
        return true;
    }, "tab.close");
    scoped("newTab", "mod+t", true, I18n.T("command.newTab"), () => {
        task.spawn(() => getTabs().openNew(null, "address"));
        return true;
    });
    scoped("inspect", "mod+shift+c", false, I18n.T("command.inspect"), (tab) => {
        if (pageUrl(tab) === "") {
            return false;
        }
        tab.Inspect();
        return true;
    });

    // The + menu's and empty side panel's Browser row, between Review and Terminal (order 15).
    ctx.AddMenuItem({
        menu: "session.panel",
        id: "open",
        title: I18n.T("tab.title"),
        icon: "globe",
        keybind: "browser.open",
        order: 15,
        when(sid) {
            return Boolean(sid) && Browser.Available() && Sessions.Get(sid) != null;
        },
        hover() {
            Browser.Prepare();
        },
        run(sid) {
            task.spawn(() => getTabs().openNew(sid ?? null, "address"));
        },
    });

    // Expose an internal contract so agent tools or link routing can trigger a reveal click guard
    // or show an external app-scheme refusal notice inside the browser pane.
    Contracts.Provide("browser.chrome", {
        markAgentActivity: (tabId, revealed) => getTabs().markAgentActivity(tabId, revealed),
        showFailure: (tabId, text, lasting) => getTabs().showFailure(tabId, text, lasting === true, null),
        showExternalNotice: (tabId, target, source) => getTabs().showExternalNotice(tabId, target, source),
    });

    function preferences() {
        return normalizePreferences(prefsStore.Get());
    }

    function storedExtensions() {
        const raw = extensionsStore.Get();
        return Array.isArray(raw) ? raw : [];
    }

    function extNativeAvailable() {
        return typeof Browser.ExtAvailable === "function" && Browser.ExtAvailable() === true;
    }

    // Sync verified on-disk startup extension specs once on window boot (never discovers other browsers).
    if (extNativeAvailable()) {
        if (typeof Browser.ExtSync === "function") {
            Browser.ExtSync(storedExtensions(), false);
        }
    }

    function settingsCapabilities() {
        const ext = extContract.Get();
        const avail = Browser.Available();
        return {
            available: avail,
            import: avail,
            extensions: extNativeAvailable() || (ext != null && typeof ext === "object" && typeof ext.renderSettings === "function"),
            remoteSignIns: avail && typeof Browser.ShareSignIns === "function",
            cookieFile: avail && typeof Browser.ImportCookieFileAsync === "function",
        };
    }

    function refreshSettings() {
        changed.Fire();
    }

    function refreshExtDialog() {
        changed.Fire();
    }

    extensionsStore.Changed.Connect(() => {
        refreshSettings();
    });

    let _extDialogs = null;
    function getExtDialogs() {
        return _extDialogs || (_extDialogs = require("./dialogs_ext.js").create({
            I18n,
            Browser,
            Popover,
            Dialog,
            Toast,
            extLinkEditor,
            extensionsStore,
            storedExtensions,
            getExtensions,
            listImportSources: () => getImportDialogs().listImportSources(),
            refreshSettings,
            refreshExtDialog,
        }));
    }

    let _importDialogs = null;
    function getImportDialogs() {
        return _importDialogs || (_importDialogs = require("./dialogs_import.js").create({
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
            updatePreferences: (patch) => getSiteInfo().updatePreferences(patch),
            settingsCapabilities,
            sitePermissionsList: () => getSiteInfo().sitePermissionsList(),
            setSitePermission: (origin, permission, setting) => getSiteInfo().setSitePermission(origin, permission, setting),
            removeSitePermission: (origin, permission) => getSiteInfo().removeSitePermission(origin, permission),
            clearVisits,
            renderExtensions: (view) => {
                const ext = extContract.Get();
                if (ext != null && typeof ext === "object" && typeof ext.renderSettings === "function") {
                    return ext.renderSettings(view);
                }
                if (!extNativeAvailable()) {
                    return null;
                }
                return getExtDialogs().renderSettingsSection(view);
            },
            refresh,
            refreshSettings,
        }));
    }

    ctx.AddPopover({
        id: "ext-browser-profile",
        title: I18n.T("settings.extensions.browser.select"),
        render: (view) => getExtDialogs().renderProfileMenu(view),
    });

    ctx.AddDialog({
        id: "add-extension",
        title: I18n.T("settings.extensions.add.title"),
        size: "normal",
        render: (view) => getExtDialogs().renderAddDialog(view),
        onDismiss: () => {
            if (_extDialogs != null) {
                _extDialogs.onDismiss();
            }
        },
    });

    ctx.AddDialog({
        id: "clear-data",
        title: I18n.T("settings.clear.confirm.title"),
        render: (view) => getImportDialogs().renderClearConfirm(view),
    });

    // One dialog, `tall` (`site-chooser.tsx:356`): its top edge stays where it is, and "Only sites I
    // choose" grows it downward.
    ctx.AddDialog({
        id: "import-history",
        title: I18n.T("settings.import.title"),
        size: "tall",
        render: (view) => getImportDialogs().renderImport(view),
        onDismiss: () => {
            if (_importDialogs != null) {
                _importDialogs.dismissImport();
            }
        },
    });

    if (Browser.ImportSite != null) {
        Browser.ImportSite.Connect((request) => {
            if (request != null && typeof request === "object" && typeof request.tab === "string") {
                const reqSite = typeof request.site === "string" ? request.site : null;
                const reqChoose = request.choose === true;
                const reqTab = request.tab;
                task.spawn(() => getImportDialogs().openImportSite(reqSite, reqChoose, reqTab));
            }
        });
    }

    // The host re-sends it to every engine that starts with a cookie store (`#286`), so setting it
    // once here carries the person's choice across restarts without starting the engine.
    function syncRemoteSignIns() {
        if (typeof Browser.SetShareSignIns === "function") {
            Browser.SetShareSignIns(preferences().remoteSignIns);
        }
    }
    if (preferences().remoteSignIns) {
        syncRemoteSignIns();
    }
    prefsStore.Changed.Connect(() => {
        syncRemoteSignIns();
        refreshSettings();
    });

    ctx.AddSettingsPage({
        id: "browser",
        icon: "globe",
        title: I18n.T("settings.title"),
        description: I18n.T("settings.description"),
        entries: settingsEntries(I18n, settingsCapabilities()),
        render: (view, props) => getImportDialogs().renderSettingsPage(view, props),
    });

});
