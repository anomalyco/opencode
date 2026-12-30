// Lazily loaded controller for browser tab lifecycle, history recording, refusal/failure/reveal
// notices, panel rendering environment, tab label chrome, extensions toolbar menu, and the
// `browser.chrome` contract handlers. Keeping these cold handlers out of `init.js` avoids parsing
// them (and requiring `@opencode/ui`) until a browser tab opens, updates, or renders.

const ui = require("@opencode/ui");

let _address = null;
function getAddress() {
    return _address || (_address = require("./address.js"));
}

let _failure = null;
function getFailure() {
    return _failure || (_failure = require("./failure.js"));
}

let _history = null;
function getHistory() {
    return _history || (_history = require("./history.js"));
}

let _hostDisplay = null;
function getHostDisplay() {
    return _hostDisplay || (_hostDisplay = require("./host_display.js"));
}

let _panel = null;
function getPanel() {
    return _panel || (_panel = require("./panel.js"));
}

let _refusal = null;
function getRefusal() {
    return _refusal || (_refusal = require("./refusal.js"));
}

// How long an agent-revealed tab holds clicks on its bars/notices (ms).
const REVEAL_GUARD_MS = 500;

// Containers commonly encoded with proprietary codecs (H.264/HEVC/AAC) that Spotify's
// open-codec CEF build cannot decode, leaving a silent 0:00 player.
function isProprietaryVideoUrl(url) {
    const cleanMatch = url.match(/^([^?#]*)/);
    const clean = cleanMatch ? cleanMatch[1] : url;
    const nameMatch = clean.match(/([^/\\]+)$/);
    const name = nameMatch ? nameMatch[1] : "";
    const extMatch = name.match(/^(.+)\.([^.]+)$/);
    if (!extMatch || !extMatch[1] || !extMatch[2]) {
        return false;
    }
    const lower = extMatch[2].toLowerCase();
    return lower === "mp4" || lower === "m4v" || lower === "mov";
}

function usableTitle(title) {
    return title != null && title !== "" && title !== "New tab" ? title : null;
}

function create(deps) {
    const {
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
        hasDevice,
        getExtensions,
        getImportDialogs,
        hasImportDialogs,
        isServerConnected,
        bannerGate,
        preferences,
        pageUrl,
        isServerFile,
        visits,
        refresh,
        getAddressState,
        epoch,
        peekEpoch,
        followTab,
        takeTypedNav,
        deleteAddressTab,
        edit,
        findView,
        onFindNavigate,
        deleteFindTab,
        act,
        videoNoticeAction,
    } = deps;

    // Each page's last recorded visit, so repeated reports don't rewrite history.
    const recorded = {};
    const recordedUrl = {};
    let adoptedHistory = false;
    // Per-tab refusal notice state, transient failure notices, activity dot, reveal guard.
    const refusalNotices = {};
    const dismissedRefusals = {};
    const dismissedDownloads = {};
    const failureNotices = {};
    const dismissedVideoNotices = {};
    let nextNoticeId = 0;
    const unseenTabs = {};
    const revealUntil = {};
    // Where the keyboard goes when a new blank tab opens ("address" | "kept").
    const kept = {};
    let opening = null;

    // Direct single-UI-thread writes to the shared global history store (replaces the former
    // process-wide `browser.history` app_half contract).
    function rememberVisit(url, title, icon) {
        const hist = getHistory();
        if (hist.recordable(url)) {
            stored.Set({ visits: hist.remember(visits(), { url, title, icon }) });
        }
    }

    function forgetVisit(url) {
        stored.Set({ visits: getHistory().forget(visits(), url) });
    }

    function isPreviewUrl(url) {
        const lower = url.toLowerCase();
        return lower.startsWith("file://") || isServerFile(lower);
    }

    function isPreviewTab(tab) {
        if (typeof tab.PreviewKind === "function" && tab.PreviewKind() != null) {
            return true;
        }
        return isPreviewUrl(pageUrl(tab));
    }

    function showFailure(tabId, text, lasting, retry) {
        nextNoticeId += 1;
        const id = nextNoticeId;
        failureNotices[tabId] = { id, text, lasting, retry };
        if (!lasting) {
            task.delay(getFailure().NOTICE_MS / 1000, () => {
                const cur = failureNotices[tabId];
                if (cur != null && cur.id === id) {
                    delete failureNotices[tabId];
                    refresh();
                }
            });
        }
        refresh();
    }

    function ensureAdopted() {
        if (adoptedHistory) {
            return;
        }
        if (typeof Browser.HistoryAdopt === "function") {
            adoptedHistory = true;
            Browser.HistoryAdopt(visits());
        }
    }

    // Syncs a tab's policy refusal into a timestamped `refusal.Notice` for the 500 ms guard.
    function syncRefusal(tab, navigated) {
        const code = tab.Refusal();
        const rej = tab.Rejected();
        const existing = refusalNotices[tab.Id];
        if (code == null || code === "browser.controlled.inherited_permission") {
            if (existing != null && (navigated || !existing.token.startsWith("app:"))) {
                delete refusalNotices[tab.Id];
            }
            return;
        }
        if (dismissedRefusals[tab.Id] === rej) {
            return;
        }
        const token = `${tab.Id}:${rej}:${code}`;
        if (existing != null && existing.token === token) {
            return;
        }
        refusalNotices[tab.Id] = {
            token,
            origin: "",
            text: I18n.T(getFailure().refusalKey(code)),
            target: null,
            action: null,
            shownAtMs: System.Now(),
        };
    }

    // A page that moved: its counts, refusal notice, activity dot, history once loaded, and pane.
    function onBrowserChanged(id) {
        const tab = Browser.Get(id);
        if (tab == null) {
            deleteAddressTab(id);
            delete recorded[id];
            delete recordedUrl[id];
            deleteFindTab(id);
            delete refusalNotices[id];
            delete dismissedRefusals[id];
            delete dismissedDownloads[id];
            delete failureNotices[id];
            delete dismissedVideoNotices[id];
            delete unseenTabs[id];
            delete revealUntil[id];
            refresh();
            return;
        }
        const prev = peekEpoch(id);
        const prevUrl = prev != null ? prev.url : "";
        const curEpoch = epoch(tab);
        const url = pageUrl(tab);
        followTab(id, curEpoch);
        const navigated = prev != null && url !== prevUrl;
        syncRefusal(tab, navigated);
        if (navigated) {
            onFindNavigate(id, tab);
        }
        // Mark unseen activity dot when an existing background tab navigates while another tab is selected.
        const selected = Browser.Selected(null);
        if (prev != null && url !== "" && url !== prevUrl && (selected == null || selected.Id !== id)) {
            unseenTabs[id] = true;
        }
        const isPrivate = typeof tab.IsPrivate === "function" && tab.IsPrivate() === true;
        const previewTab = isPreviewTab(tab);
        // Private/isolated preview tabs and internal server files NEVER write to history.
        if (!isPrivate && !previewTab && !tab.Loading() && getHistory().recordable(url) && !isServerFile(url)) {
            const title = tab.Title();
            const liveFav = typeof tab.Favicon === "function" ? tab.Favicon() : null;
            const visit = `${url}\n${title}`;
            const visitWithIcon = `${visit}\n${liveFav || ""}`;
            if (recorded[id] !== visit) {
                const sameUrl = recordedUrl[id] === url;
                recorded[id] = visit;
                recordedUrl[id] = url;
                rememberVisit(url, title, liveFav);
                ensureAdopted();
                if (sameUrl) {
                    if (typeof Browser.HistoryRetitle === "function") {
                        Browser.HistoryRetitle(url, title, id);
                    }
                } else {
                    const typedTarget = takeTypedNav(id);
                    // Only credit double-frecency `typed` when the settled host matches what the
                    // user typed (stripping `www.`), so redirects cannot steal typed frecency.
                    let wasTyped = false;
                    if (typedTarget != null) {
                        const hd = getHostDisplay();
                        const wantHost = hd.displayHost(typedTarget).toLowerCase().replace(/^www\./, "");
                        const gotHost = hd.displayHost(url).toLowerCase().replace(/^www\./, "");
                        wasTyped = wantHost !== "" && wantHost === gotHost;
                    }
                    if (typeof Browser.HistoryVisit === "function") {
                        Browser.HistoryVisit(url, title, wasTyped, id);
                    }
                }
            } else if (liveFav != null && liveFav !== "" && recorded[`icon:${id}`] !== visitWithIcon) {
                recorded[`icon:${id}`] = visitWithIcon;
                rememberVisit(url, title, liveFav);
            }
        }
        refresh();
    }

    // Picked elements open the native spotlight + comment editor (`surfaces/browser/comment.rs`).

    async function openNew(sid, keyboard) {
        const session = sid != null ? Sessions.Get(sid) : Sessions.Routed();
        if (session == null || !Browser.Available()) {
            return;
        }
        opening = keyboard;
        const tab = await Browser.OpenAsync({ url: "about:blank", sessionId: session.id, background: keyboard === "kept" });
        opening = null;
        if (tab != null && keyboard === "address") {
            edit(tab);
        } else if (tab != null) {
            kept[tab.Id] = true;
        }
    }

    function enabledExtActions() {
        if (!Server.IsLocal()) {
            return [];
        }
        if (typeof Browser.ExtActions !== "function") {
            return [];
        }
        const raw = extensionsStore.Get();
        const storedList = Array.isArray(raw) ? raw : [];
        try {
            const res = Browser.ExtActions(storedList);
            if (Array.isArray(res)) {
                return res;
            }
        } catch (_e) {}
        return [];
    }

    function signInOffer(view, tab, variant, width) {
        if (typeof Browser.ImportSignInsAsync !== "function" || !Browser.Available()) {
            return null;
        }
        // Single authoritative gate shared with Rust's Browse pairing banner (`rune.bannerGate`).
        const gate = bannerGate();
        if (gate !== "cookie-import" && gate !== "cookie-import-ineligible") {
            return null;
        }
        const offering = !preferences().welcomed;
        if (!offering && !hasImportDialogs()) {
            return null;
        }
        return getImportDialogs().renderSignInOffer(view, tab, variant, width);
    }

    const env = {
        device: deviceEnabled ? (view, tab, props) => ((hasDevice() || tab.Viewport() != null) ? getDevice().render(view, tab, props) : null) : null,
        deviceOpen: deviceEnabled ? (tab) => (hasDevice() ? getDevice().isOpen(tab) : tab.Viewport() != null) : null,
        I18n,
        Browser,
        Server,
        System,
        editor,
        findEditor,
        state: getAddressState,
        epoch,
        visits,
        siteOpen: () => Popover.IsOpen("site"),
        optionsOpen: () => Popover.IsOpen("options"),
        hasExtensions: () => enabledExtActions().length > 0,
        extMenuOpen: () => Popover.IsOpen("extensions"),
        serverConnected: isServerConnected,
        refusalNotice: (tab) => refusalNotices[tab.Id] ?? null,
        failureNotice: (tab) => failureNotices[tab.Id] ?? null,
        videoNotice: (tab) => {
            if (tab.Loading() || tab.LoadError() != null) {
                return null;
            }
            const url = pageUrl(tab);
            if (url === "" || !isProprietaryVideoUrl(url) || dismissedVideoNotices[tab.Id] === url) {
                return null;
            }
            return videoNoticeAction(tab, url);
        },
        downloadDismissed: (tab, fileId) => dismissedDownloads[tab.Id] === fileId,
        findView,
        revealGuarded: (tab) => {
            const untilMs = revealUntil[tab.Id];
            return untilMs != null && System.Now() < untilMs;
        },
        act,
        signIns: (view, tab, variant, width) => signInOffer(view, tab, variant, width),
    };

    // A tab's label: "New tab" for a blank or unnamed link-opened page, else live/restored title, else host/URL.
    function label(info) {
        if (info.url === "") {
            return I18n.T("tab.new");
        }
        const live = Browser.Get(info.id);
        if (live != null && typeof live.Unnamed === "function" && live.Unnamed() === true) {
            return I18n.T("tab.new");
        }
        const title = usableTitle(info.title);
        if (title != null) {
            return title;
        }
        const host = getHostDisplay().displayHost(info.url);
        return host !== "" ? host : info.url;
    }

    function tabText(tab) {
        const url = pageUrl(tab);
        if (url === "" || (typeof tab.Unnamed === "function" && tab.Unnamed() === true)) {
            return I18n.T("tab.new");
        }
        const title = usableTitle(tab.Title());
        if (title != null) {
            return title;
        }
        const host = getHostDisplay().displayHost(url);
        return host !== "" ? host : url;
    }

    return {
        forgetVisit,
        ensureAdopted,
        showFailure,
        onBrowserChanged,
        openNew,
        renderExtensionsPopover: (view, props) => {
            const tabId = (props != null && props.data != null && typeof props.data === "object") ? props.data.tabId : null;
            return getExtensions().renderToolbarMenu(
                enabledExtActions(),
                I18n,
                view,
                (item) => {
                    Popover.Close();
                    if (typeof Browser.ExtClick === "function") {
                        const optUrl = (item.options && item.options !== "" && (item.popup == null || item.popup === ""))
                            ? (item.options.startsWith("chrome-extension://") ? item.options : `chrome-extension://${item.id}/${item.options}`)
                            : null;
                        Browser.ExtClick(item.id, tabId, optUrl);
                    }
                },
                () => {
                    Popover.Close();
                    act("settings", tabId != null ? Browser.Get(tabId) : null);
                }
            );
        },
        list: (items) => {
            const out = [];
            for (const info of items) {
                if (info.open) {
                    out.push({ instance: info.id, title: label(info), icon: "globe", fallback: true });
                }
            }
            return out;
        },
        renderLabel: (_view, props) => {
            const id = props.instance || "";
            const tab = id !== "" ? Browser.Get(id) : null;
            if (tab == null) {
                return null;
            }
            const title = tabText(tab);
            const labelColor = props.active ? "text-chrome" : "text-muted";
            const liveFav = typeof tab.Favicon === "function" ? tab.Favicon() : null;
            const fav = typeof liveFav === "string" && liveFav.startsWith("data:image/") ? liveFav : null;
            const iconNode = fav != null
                ? ui.image({ src: fav, w: 16, h: 16 }, [
                    ui.icon("globe", { size: 16, color: labelColor }),
                ])
                : ui.icon("globe", { size: 16, color: labelColor });
            const children = [
                iconNode,
                ui.text(title, {
                    size: 13,
                    weight: "regular",
                    lineHeight: 16,
                    tracking: -0.04,
                    tabular: true,
                    noWrap: true,
                    color: labelColor,
                    truncate: true,
                    shrink: true,
                    minW: 0,
                    maxW: 160,
                }),
            ];
            // Chrome's speaker: on while the page plays sound, crossed out once you muted a page
            // that made sound. Pressing it mutes or unmutes the page without selecting its tab.
            const audio = typeof tab.Audio === "function" ? tab.Audio() : "none";
            if (audio === "playing" || audio === "muted") {
                const muted = audio === "muted";
                const words = I18n.T(muted ? "tab.unmute" : "tab.mute");
                children.push(ui.iconButton({
                    key: `browser-tab-audio-${id}`,
                    icon: muted ? "volume-off" : "volume",
                    variant: "ghost-muted",
                    size: "small",
                    w: 20,
                    h: 20,
                    label: words,
                    help: words,
                    helpSide: "bottom",
                    pressed: muted,
                    onPress: () => {
                        if (muted) {
                            tab.Unmute();
                        } else {
                            tab.Mute();
                        }
                    },
                }));
            }
            const asking = typeof tab.Asking === "function" && tab.Asking() === true;
            const unseen = !asking
                && (unseenTabs[id] === true || (typeof tab.Unseen === "function" && tab.Unseen() === true));
            // Official `renderer.tsx:536-538`: amber `prompt.tab` ("Waiting for you") takes precedence
            // over blue `tab.activity` ("The agent used this tab"), both 6×6 rounded dots.
            if (asking) {
                children.push(ui.box({
                    key: `browser-tab-dot-${id}`,
                    role: "img",
                    label: I18n.T("prompt.tab"),
                    w: 6,
                    h: 6,
                    radius: 3,
                    fill: "status-warning",
                }));
            } else if (unseen) {
                children.push(ui.box({
                    key: `browser-tab-dot-${id}`,
                    role: "img",
                    label: I18n.T("tab.activity"),
                    w: 6,
                    h: 6,
                    radius: 3,
                    fill: "status-info",
                }));
            }
            return ui.row({ gap: 6, align: "center", minW: 0, shrink: true }, children);
        },
        renderPanel: (view, props) => getPanel().render(env, view, props),
        // A blank tab starts in its address field, like a browser's new tab; focusing clears unseen dot.
        onFocus: (props) => {
            const tab = props.instance ? Browser.Get(props.instance) : null;
            if (tab == null) {
                return;
            }
            if (unseenTabs[tab.Id]) {
                delete unseenTabs[tab.Id];
                refresh();
            }
            if (opening === "kept" || kept[tab.Id]) {
                delete kept[tab.Id];
                return;
            }
            if (props.restored !== true && pageUrl(tab) === "") {
                edit(tab);
            }
        },
        onClose: (props) => {
            const tab = props.instance ? Browser.Get(props.instance) : null;
            if (tab != null) {
                tab.Close();
            }
        },
        closedTab: (props) => {
            const tab = props.instance ? Browser.Get(props.instance) : null;
            if (tab == null || isPreviewTab(tab)) {
                return null;
            }
            if (typeof tab.IsPrivate === "function" && tab.IsPrivate() === true) {
                return null;
            }
            const url = pageUrl(tab);
            if (url === "" || !getHistory().recordable(url)) {
                return null;
            }
            let host = getHostDisplay().displayHost(url);
            if (host === "") {
                const [, raw] = getAddress().parts(url);
                host = raw;
            }
            return { icon: "globe", detail: host, data: url };
        },
        restore: (props, data) => {
            if (data != null && data !== "") {
                task.spawn(async () => {
                    await Browser.OpenAsync({ url: data, sessionId: props.sessionId });
                });
            }
        },
        markAgentActivity: (tabId, revealed) => {
            const selected = Browser.Selected(null);
            if (selected == null || selected.Id !== tabId) {
                unseenTabs[tabId] = true;
            }
            if (revealed) {
                revealUntil[tabId] = System.Now() + REVEAL_GUARD_MS;
                task.delay(REVEAL_GUARD_MS / 1000 + 0.02, () => {
                    refresh();
                });
            }
            refresh();
        },
        showExternalNotice: (tabId, target, source) => {
            const action = getRefusal().externalTarget(target, source);
            if (action == null) {
                return false;
            }
            const origin = source === "conversation" ? I18n.T("notice.conversation") : I18n.T("notice.page");
            nextNoticeId += 1;
            // External contract notices are copy-only: OS app launches require a single-use
            // host-minted review token from `Browser.TakeAppLinkReview()` (never a plugin call).
            refusalNotices[tabId] = {
                token: `ext:${tabId}:${nextNoticeId}`,
                origin,
                text: I18n.T("refused.scheme"),
                target,
                action: "copy",
                shownAtMs: System.Now(),
            };
            refresh();
            return true;
        },
        dismissRefusal: (tab) => {
            dismissedRefusals[tab.Id] = tab.Rejected();
            delete refusalNotices[tab.Id];
            refresh();
        },
        dismissFailure: (tabId) => {
            delete failureNotices[tabId];
            refresh();
        },
        dismissVideoNotice: (tab) => {
            dismissedVideoNotices[tab.Id] = pageUrl(tab);
            refresh();
        },
        dismissDownload: (tab) => {
            const files = tab.Files();
            const last = files.length > 0 ? files[files.length - 1] : null;
            if (last != null) {
                dismissedDownloads[tab.Id] = last.id;
            }
            refresh();
        },
    };
}

module.exports = { create };
