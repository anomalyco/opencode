// Desktop's built-in Updater plugin (`packages/gui-plugins/src/updater`, `renderer.tsx`): the
// Update pill in the titlebar or the sidebar's footer while an update is ready or installing,
// Preferences > Updates (Release notes, Check for updates), the palette's Check for Updates…
// command, and the checking, up-to-date, Update Ready, Update Available and Request failed
// toasts of a check the user asked for (`actions.tsx`), Settings > What's new in builds that
// carry their notes, and What's New after an update. The host's updater does the work
// (`Updater`); cold actions, What's New loading, and UI renderers live in lazily loaded sibling
// modules (`runtime.js`, `render.js`) alongside `machine.js` (`window-machine.ts`).

const plugin = require("@opencode/plugin");

let _action = null;
function getAction() {
    return _action || (_action = require("./action.js"));
}
let _whatsnew = null;
function getWhatsNew() {
    return _whatsnew || (_whatsnew = require("./whatsnew.js"));
}
let _runtimeMod = null;
function getRuntimeMod() {
    return _runtimeMod || (_runtimeMod = require("./runtime.js"));
}
let _renderMod = null;
function getRenderMod() {
    return _renderMod || (_renderMod = require("./render.js"));
}

// Lightweight boot-time constants mirroring `machine.initial` and `whatsnew.js`'s `DONE` so
// window startup skips loading `machine.js`, `runtime.js`, and `whatsnew.js` until needed.
const INITIAL_WINDOW_STATE = Object.freeze({ status: "idle", issued: 0 });
const DONE_WHATS_STATE = Object.freeze({ status: "done" });

module.exports = plugin.defineWindow((ctx) => {
    const I18n = ctx.GetService("I18n");
    const Updater = ctx.GetService("Updater");
    const Store = ctx.GetService("Store");
    const Toast = ctx.GetService("Toast");
    const Dialog = ctx.GetService("Dialog");
    const Contracts = ctx.GetService("Contracts");
    const App = ctx.GetService("App");
    const Http = ctx.GetService("Http");
    const Images = ctx.GetService("Images");
    const Theme = ctx.GetService("Theme");
    const Commands = ctx.GetService("Commands");
    const releaseNotes = Store.Value("releaseNotes", { enabled: true });
    const autoCheck = Store.Value("autoCheck", { enabled: true });
    const installOnQuit = Store.Value("installOnQuit", { enabled: false });
    const seen = Store.Value("seen", {});
    const changed = ctx.CreateSignal();

    // Guard against imported or manually edited `null` / non-object store values so setup and
    // Settings › Updates never throw on null dereference.
    function asObject(value) {
        return value !== null && typeof value === "object" && !Array.isArray(value) ? value : {};
    }

    function boolPref(value, fallback) {
        if (typeof value === "boolean") {
            return value;
        }
        const obj = asObject(value);
        return typeof obj.enabled === "boolean" ? obj.enabled : fallback;
    }

    const shared = {
        window: INITIAL_WINDOW_STATE,
        whats: DONE_WHATS_STATE,
    };

    let _runtime = null;
    function getRuntime() {
        return _runtime || (_runtime = getRuntimeMod().create({
            I18n,
            Updater,
            Toast,
            Dialog,
            App,
            Http,
            seen,
            changed,
            shared,
            getWhatsNew,
        }));
    }

    // No updater in this build answers that nothing can check or install.
    function act(name) {
        getRuntime().act(name);
    }

    // `renderer.tsx`'s TitlebarItem: shown while an update is ready, offered as a download or
    // installing, until the user installs it; its title names what a click does.
    ctx.AddTitlebarItem({
        id: "update",
        show() {
            const state = Updater.State();
            const phase = state && state.phase;
            if (phase !== "ready" && phase !== "download-required" && phase !== "installing") {
                return null;
            }
            return {
                label: I18n.T("status.label"),
                title: I18n.T(getAction()(state, shared.window).label),
                busy: phase === "installing",
            };
        },
        run() {
            act("install");
        },
    });

    const isDesktop = App.Platform !== "web";
    const isMacOrWindows = App.Platform === "macos" || App.Platform === "windows";
    const settingsEntries = [
        {
            id: "settings-release-notes",
            title: I18n.T("releaseNotes.title"),
            description: I18n.T("releaseNotes.description"),
        },
    ];
    if (isDesktop) {
        settingsEntries.push({
            id: "settings-auto-check",
            title: I18n.T("autoCheck.title"),
            description: I18n.T("autoCheck.description"),
        });
        // Host `contrib::settings_search` dynamically gates this entry on `supports_install_on_quit`,
        // so writable Linux AppImages waking during `View::Starting` still become searchable once
        // probing finishes, while unsupported installs hide it in both dormant and live search.
        settingsEntries.push({
            id: "settings-install-on-quit",
            title: I18n.T("installOnQuit.title"),
            description: I18n.T("installOnQuit.description"),
        });
    }
    settingsEntries.push({
        id: "settings-check-updates",
        title: I18n.T("check.title"),
        description: I18n.T("check.description"),
    });

    let _render = null;
    function getRender() {
        return _render || (_render = getRenderMod().create({
            I18n,
            Updater,
            Dialog,
            Images,
            Theme,
            Commands,
            releaseNotes,
            autoCheck,
            installOnQuit,
            changed,
            isDesktop,
            isMacOrWindows,
            shared,
            boolPref,
            getAction,
            act,
        }));
    }

    ctx.AddSettingsPage({
        id: "updates",
        page: "general",
        title: I18n.T("section.title"),
        entries: settingsEntries,
        render(v) {
            return getRender().settings(v);
        },
    });

    // In the palette too: the host runs it, with its progress toast (`Commands.Run`).
    ctx.AddCommand({
        id: "check",
        title: I18n.T("menu.check"),
        run() {
            act("check");
        },
    });

    // The app menu's Check for Updates… checks in the focused window (`main.ts`'s beta path).
    let focused = true;
    ctx.FocusChanged.Connect((f) => {
        focused = f;
    });
    Updater.StateChanged.Connect((state) => {
        if (state && state.phase === "installed" && state.version) {
            getRuntime().installed(state.version, false);
        }
    });
    const menu = Contracts.Use("updater");
    let checks = menu.State() === "active" ? menu.Get().checks : 0;
    menu.Changed.Connect(() => {
        if (menu.State() !== "active") {
            return;
        }
        const now = menu.Get().checks;
        if (now !== checks) {
            checks = now;
            if (focused) {
                act("check");
            }
        }
    });

    ctx.AddDialog({
        id: "release",
        title: I18n.T("releaseNotes.title"),
        size: "tall",
        render(v, props) {
            return getRender().releaseDialog(v, props);
        },
    });

    // What's New after an update (`whats-new-machine.ts`). Skip loading `whatsnew.js` and
    // `runtime.js` on unchanged versions, first runs, disabled release notes, and dev builds
    // (same transition as `whatsnew.init`).
    const currentVersion = typeof App.Version === "string" && App.Version.trim() !== "" ? App.Version.trim() : null;
    const previous = asObject(seen.Get());
    const previousVersion = typeof previous.version === "string" && previous.version.trim() !== "" ? previous.version.trim() : null;
    const previousTag = typeof previous.tag === "string" && previous.tag.trim() !== "" ? previous.tag.trim() : null;
    const notesEnabled = boolPref(releaseNotes.Get(), true);
    if (currentVersion && previousVersion !== currentVersion) {
        if (!previousVersion || !notesEnabled || App.Channel === "dev" || getWhatsNew().isDevVersion(currentVersion)) {
            const next = { version: currentVersion };
            if (typeof previousTag === "string" && previousTag !== "") {
                next.tag = previousTag;
            }
            seen.Set(next);
        } else {
            getRuntime().startWhatsNew({
                version: currentVersion,
                previousVersion,
                previousTag,
                enabled: notesEnabled,
                channel: App.Channel,
            });
        }
    }

    // Turning release notes off while the notes load means they never open.
    releaseNotes.Changed.Connect(() => {
        if (shared.whats.status === "loading" && !boolPref(releaseNotes.Get(), true)) {
            getRuntime().dispatchWhatsNew({ type: "disabled" });
        }
    });

    ctx.Disposing.Connect(() => {
        if (_runtime) {
            _runtime.dispatchWindow({ type: "disposed" });
        } else {
            shared.window = { status: "disposed" };
            changed.Fire();
        }
        if (shared.whats.status !== "done") {
            getRuntime().dispatchWhatsNew({ type: "disposed" });
        }
    });
});
