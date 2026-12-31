// Lazily loaded dispatcher for browser toolbar, options popover, notice, and file/source actions,
// plus UTF-8 percent-decoding for local `file://` and remote `workspace://` preview URLs. Keeping
// these cold handlers out of `init.js` avoids parsing them until an action or menu runs.

let _hostDisplay = null;
function getHostDisplay() {
    return _hostDisplay || (_hostDisplay = require("./host_display.js"));
}

let _options = null;
function getOptions() {
    return _options || (_options = require("./options.js"));
}

function decodePercent(s) {
    if (!s.includes("%")) {
        return s;
    }
    return s.replace(/(?:%[0-9a-fA-F]{2})+/g, (run) => {
        const bytes = [];
        for (let i = 0; i < run.length; i += 3) {
            bytes.push(parseInt(run.slice(i + 1, i + 3), 16));
        }
        let out = "";
        let i = 0;
        while (i < bytes.length) {
            const b0 = bytes[i];
            if (b0 < 0x80) {
                out += b0 >= 32 ? String.fromCharCode(b0) : run.slice(i * 3, i * 3 + 3);
                i += 1;
            } else if (
                (b0 & 0xe0) === 0xc0 &&
                i + 1 < bytes.length &&
                (bytes[i + 1] & 0xc0) === 0x80
            ) {
                const cp = ((b0 & 0x1f) << 6) | (bytes[i + 1] & 0x3f);
                if (cp >= 0x80) {
                    out += String.fromCodePoint(cp);
                    i += 2;
                    continue;
                }
                out += run.slice(i * 3, i * 3 + 3);
                i += 1;
            } else if (
                (b0 & 0xf0) === 0xe0 &&
                i + 2 < bytes.length &&
                (bytes[i + 1] & 0xc0) === 0x80 &&
                (bytes[i + 2] & 0xc0) === 0x80
            ) {
                const cp =
                    ((b0 & 0x0f) << 12) | ((bytes[i + 1] & 0x3f) << 6) | (bytes[i + 2] & 0x3f);
                if (cp >= 0x800 && (cp < 0xd800 || cp > 0xdfff)) {
                    out += String.fromCodePoint(cp);
                    i += 3;
                    continue;
                }
                out += run.slice(i * 3, i * 3 + 3);
                i += 1;
            } else if (
                (b0 & 0xf8) === 0xf0 &&
                i + 3 < bytes.length &&
                (bytes[i + 1] & 0xc0) === 0x80 &&
                (bytes[i + 2] & 0xc0) === 0x80 &&
                (bytes[i + 3] & 0xc0) === 0x80
            ) {
                const cp =
                    ((b0 & 0x07) << 18) |
                    ((bytes[i + 1] & 0x3f) << 12) |
                    ((bytes[i + 2] & 0x3f) << 6) |
                    (bytes[i + 3] & 0x3f);
                if (cp >= 0x10000 && cp <= 0x10ffff) {
                    out += String.fromCodePoint(cp);
                    i += 4;
                    continue;
                }
                out += run.slice(i * 3, i * 3 + 3);
                i += 1;
            } else {
                out += run.slice(i * 3, i * 3 + 3);
                i += 1;
            }
        }
        return out;
    });
}

function create(deps) {
    const {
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
        dispatch,
        epoch,
        openFind,
        stepFind,
        closeFind,
        toggleSite,
        dismissRefusal,
        dismissFailure,
        dismissVideoNotice,
        dismissDownload,
    } = deps;

    function localFilePath(url) {
        if (url.startsWith("file:///")) {
            let path = url.slice(7);
            const m = path.match(/^([^?#]*)/);
            path = m ? m[1] : path;
            path = decodePercent(path);
            if (App.Platform === "windows" && /^\/[A-Za-z]:/.test(path)) {
                path = path.slice(1);
            }
            return path;
        }
        return null;
    }

    // Resolves workspace-relative source path for BOTH local (`file:///...`) and remote
    // (`workspace://<session_id>/<rel>`) previews so "Show the file's code" works everywhere.
    function workspaceSourceRel(url, session) {
        if (session == null) {
            return null;
        }
        const localPath = localFilePath(url);
        if (localPath != null) {
            return Workspace.Relative(localPath, session.directory);
        }
        const prefix = `workspace://${session.id.toLowerCase()}/`;
        if (url.toLowerCase().startsWith(prefix)) {
            let rest = url.slice(prefix.length);
            const m = rest.match(/^([^?#]*)/);
            rest = m ? m[1] : rest;
            if (rest !== "") {
                return decodePercent(rest);
            }
        }
        return null;
    }

    function act(what, tab, arg) {
        if (what === "settings") {
            Popover.Close();
            Layout.OpenSettings(typeof arg === "string" && arg !== "" ? `browser#${arg}` : "browser");
            return;
        }
        if (tab == null) {
            return;
        }
        if (what === "device" && deviceEnabled) {
            Popover.Close();
            getDevice().toggle(tab);
        } else if (what === "edit") {
            edit(tab);
        } else if (what === "focus") {
            // A press on the edited field's own box: the input takes the keyboard again, its text and
            // selection as they are (`panel.tsx:1000-1006`; `edit` would select the whole address).
            editor.Focus();
        } else if (what === "go") {
            dispatch({ type: "navigated", tab: tab.Id, url: arg, epoch: epoch(tab) });
        } else if (what === "forget") {
            dispatch({ type: "forget", url: arg ?? null, visits: visits() });
            editor.Focus();
        } else if (what === "zoom") {
            Popover.Close();
            tab.SetZoom(arg);
        } else if (what === "page") {
            Popover.Close();
            if (typeof tab.OpenNote === "function") {
                tab.OpenNote();
            } else {
                const url = pageUrl(tab);
                const shownHost = getHostDisplay().displayHost(url);
                const title = tab.Title();
                const labelText = title !== "" ? title : (shownHost !== "" ? shownHost : url);
                Composer.InsertPill(`browser:${url}`, `${labelText} (${url})`);
            }
        } else if (what === "link.copy") {
            Popover.Close();
            const url = pageUrl(tab);
            if (url !== "" && !isServerFile(url)) {
                System.CopyText(url);
                Toast.Info(I18n.T("common.copied"));
            }
        } else if (what === "address.menu") {
            const url = pageUrl(tab);
            if (url === "" || isServerFile(url) || arg == null || !Number.isFinite(arg.x) || !Number.isFinite(arg.y)) {
                return;
            }
            Popover.Close();
            const tabId = tab.Id;
            const { x, y } = arg;
            task.spawn(async () => {
                const picked = await Menu.OpenAsync({
                    x,
                    y,
                    label: I18n.T("address.label"),
                    items: [{ id: "copy", title: I18n.T("link.copy") }],
                });
                if (picked === "copy") {
                    const live = Browser.Get(tabId);
                    if (live != null) {
                        act("link.copy", live);
                    }
                }
            });
        } else if (what === "external") {
            Popover.Close();
            tab.OpenExternally();
        } else if (what === "reveal") {
            Popover.Close();
            const path = localFilePath(pageUrl(tab));
            if (path != null) {
                System.Reveal(path);
            }
        } else if (what === "view.source") {
            Popover.Close();
            const session = Sessions.Routed();
            const rel = workspaceSourceRel(pageUrl(tab), session);
            if (rel != null && session != null) {
                if (typeof Workspace.OpenFileSource === "function") {
                    Workspace.OpenFileSource(session.id, rel);
                } else {
                    Workspace.OpenFile(session.id, rel);
                }
            }
        } else if (what === "inspect") {
            Popover.Close();
            tab.Inspect();
        } else if (what === "hard.reload") {
            Popover.Close();
            if (typeof tab.ReloadIgnoreCache === "function") {
                tab.ReloadIgnoreCache();
            } else {
                tab.Reload();
            }
        } else if (what === "history.clear") {
            Popover.Close();
            clearVisits();
            // The list empties at once; a history the app could not clear is said, and the item
            // stays to try again (`panel.tsx` `history.clear.failed`). The web has only the list.
            if (typeof Browser.HistoryClear === "function" && Browser.HistoryClear() === false && App.Platform !== "web") {
                Toast.Error(I18n.T("history.clear.failed"));
            }
        } else if (what === "find.open") {
            Popover.Close();
            openFind(tab);
        } else if (what === "find.next") {
            stepFind(tab, true);
        } else if (what === "find.previous") {
            stepFind(tab, false);
        } else if (what === "find.close") {
            closeFind(tab, true);
        } else if (what === "refusal.action") {
            const notice = arg;
            if (notice != null && notice.target != null) {
                // Plugin refusal notices are strictly copy-only; OS app launches occur exclusively
                // through the native host-rendered review bar (`surfaces/browser/prompts/app_link.rs`).
                System.CopyText(notice.target);
                Toast.Info(I18n.T("common.copied"));
            }
            dismissRefusal(tab);
        } else if (what === "refusal.dismiss") {
            dismissRefusal(tab);
        } else if (what === "failure.dismiss") {
            dismissFailure(tab.Id);
        } else if (what === "video.notice.dismiss") {
            dismissVideoNotice(tab);
        } else if (what === "dismiss.download") {
            dismissDownload(tab);
        } else if (what === "options") {
            const url = pageUrl(tab);
            const localPath = localFilePath(url);
            const session = Sessions.Routed();
            const canSource = workspaceSourceRel(url, session) != null;
            const eng = Browser.Engine();
            const canFind = eng == null || eng.state !== "ready" || eng.find === true;
            const menuData = {
                tabId: tab.Id,
                url,
                zoom: tab.Zoom(),
                inspectable: url !== "" && tab.LoadError() == null,
                suspended: tab.Refusal() === "browser.proxy.required",
                failed: tab.LoadError() != null,
                serverFile: isServerFile(url),
                canOpenExternal: tab.CanOpenExternally(),
                canRevealFile: localPath != null && Server.IsLocal(),
                canViewSource: canSource,
                canFind,
                canHardReload: true,
                // Always, as official's desktop (`historyClearable`): the app's history can hold
                // pages this window's list does not, those imported from another browser.
                canClearHistory: App.Platform !== "web" || visits().length > 0,
                canToggleToolbar: deviceEnabled,
            };
            if (typeof arg === "number") {
                menuData.paneWidth = arg;
            }
            Popover.Toggle({
                id: "options",
                anchorKey: "browser-options",
                side: "bottom",
                align: "end",
                gap: 4,
                data: menuData,
            });
        } else if (what === "extensions") {
            Popover.Toggle({
                id: "extensions",
                anchorKey: "browser-extensions",
                side: "bottom",
                align: "end",
                gap: 4,
                data: { tabId: tab.Id },
            });
        } else if (what === "site") {
            toggleSite(tab);
        }
    }

    const optionsCb = {
        I18n,
        act: (action, tabId, arg) => {
            act(action, Browser.Get(tabId), arg);
        },
    };

    function videoNoticeAction(tab, url) {
        const session = Sessions.Routed();
        const rel = workspaceSourceRel(url, session);
        const canNativeFiles = App.Platform === "macos" || App.Platform === "windows";
        if (rel != null && session != null && canNativeFiles) {
            const sid = session.id;
            return {
                text: I18n.T("video.unsupportedCodec"),
                actionLabel: I18n.T("video.openInFiles"),
                action: () => {
                    Workspace.OpenFile(sid, rel, { preview: false });
                },
            };
        }
        if (tab.CanOpenExternally()) {
            return {
                text: I18n.T("video.unsupportedCodec"),
                actionLabel: I18n.T("external.open"),
                action: () => {
                    act("external", tab);
                },
            };
        }
        const localPath = localFilePath(url);
        if (localPath != null && Server.IsLocal()) {
            return {
                text: I18n.T("video.unsupportedCodec"),
                actionLabel: I18n.T("external.reveal"),
                action: () => {
                    act("reveal", tab);
                },
            };
        }
        return {
            text: I18n.T("video.unsupportedCodec"),
        };
    }

    return {
        act,
        renderOptionsMain: (view, props) => getOptions().renderMain(optionsCb, view, (props && props.data) || {}),
        renderOptionsMore: (view, props) => getOptions().renderMore(optionsCb, view, (props && props.data) || {}),
        videoNoticeAction,
    };
}

module.exports = { create };
