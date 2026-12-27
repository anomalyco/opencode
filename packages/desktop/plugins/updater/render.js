// Lazily loaded render helpers for Updater's Settings > Updates page and the What's New release
// notes dialog. Keeping these handlers out of `init.js` avoids parsing them (and `view.js`) until
// either surface is rendered.

let _view = null;
function getView() {
    return _view || (_view = require("./view.js"));
}

function create(deps) {
    const {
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
    } = deps;

    // Match `updater_fallback.rs`: macOS and Windows keep the row visible (disabled while starting,
    // disabled, or `download-required`), while Linux shows it only when the host reports a
    // self-updatable install (`supportsInstallOnQuit`, e.g. writable AppImage).
    function canInstallOnQuit(state) {
        return state != null ? Boolean(state.supportsInstallOnQuit) : isMacOrWindows;
    }

    // A download or staging step under way, in concise words for the Check for updates row:
    // version and transferred MB (or the staging step) without repeating the button's verb or
    // percent. `null` while idle or checking (when the button's spinner carries the status).
    function progressLine(state) {
        if (!state || state.phase === "checking") {
            return null;
        }
        // Behind a ready update, a newer release stages: name that one.
        const staging = state.stagingVersion || state.version || "";
        const versionLabel = staging ? I18n.T("toast.staging.description", { version: staging }) : "";
        const stage = state.stage;
        if (!stage) {
            return state.phase === "downloading" && versionLabel ? versionLabel : null;
        }
        if (stage === "downloading" && state.totalBytes) {
            const mb = (bytes) => (bytes / 1000000).toFixed(1);
            const bytes = I18n.T("row.downloading.bytes", {
                done: mb(state.bytesDownloaded || 0),
                total: mb(state.totalBytes),
            });
            return versionLabel ? `${versionLabel} · ${bytes}` : bytes;
        }
        if (stage === "patching" || stage === "unpacking") {
            return versionLabel ? `${I18n.T("toast.applying.title")} · ${versionLabel}` : I18n.T("toast.applying.title");
        }
        if (stage === "verifying") {
            return versionLabel ? `${I18n.T("toast.verifying.title")} · ${versionLabel}` : I18n.T("toast.verifying.title");
        }
        return null;
    }

    function settings(v) {
        const state = Updater.State();
        const current = getAction()(state, shared.window);
        const line = progressLine(state);
        const busy = state != null && (state.phase === "checking" || state.phase === "downloading" || state.phase === "installing");
        const enabled = boolPref(releaseNotes.Get(), true);
        const updaterDisabled = state == null || state.phase === "disabled";
        const showInstallOnQuit = canInstallOnQuit(state);
        const installOnQuitDisabled = updaterDisabled || state.phase === "download-required";
        const autoCheckOn = boolPref(autoCheck.Get(), true);
        const quitOn = boolPref(installOnQuit.Get(), false);
        return v.Memo(
            "updates",
            `${current.label}:${current.description || ""}:${current.run || ""}:${enabled}:${updaterDisabled}:${showInstallOnQuit}:${installOnQuitDisabled}:${autoCheckOn}:${quitOn}:${changed.Version()}:${I18n.Locale().id}:${line || ""}:${busy}`,
            () =>
                getView().section(I18n, v, {
                    releaseNotes: enabled,
                    showAutoCheck: isDesktop,
                    showInstallOnQuit,
                    autoCheck: autoCheckOn,
                    autoCheckDisabled: updaterDisabled,
                    installOnQuit: quitOn,
                    installOnQuitDisabled,
                    label: current.label,
                    description: current.description,
                    progressLine: line,
                    busy,
                    // Disabled while the action runs, or with no updater in this build.
                    enabled: current.run != null && state != null,
                    toggle(on) {
                        releaseNotes.Set({ enabled: on });
                    },
                    toggleAutoCheck(on) {
                        autoCheck.Set({ enabled: on });
                    },
                    toggleInstallOnQuit(on) {
                        installOnQuit.Set({ enabled: on });
                    },
                    run() {
                        const run = getAction()(Updater.State(), shared.window).run;
                        // The host runs a check with its own progress toast, as the app menu's.
                        if (run === "check" && Commands.Run("updater.check")) {
                            return;
                        }
                        if (run) {
                            act(run);
                        }
                    },
                })
        );
    }

    function releaseDialog(v, props) {
        const data = props.data || {};
        const highlights = Array.isArray(data.highlights) ? data.highlights : [];
        // Any highlight's picture landing or failing, or its video failing, rebuilds the dialog.
        const mediaStates = [];
        const failedMedia = {};
        const itemsKey = [];
        for (let i = 0; i < highlights.length; i++) {
            const feature = highlights[i];
            const media = feature && feature.media;
            itemsKey.push(`${(feature && feature.title) || ""}\u001e${(feature && feature.description) || ""}\u001e${(media && media.type) || ""}\u001e${(media && media.src) || ""}\u001e${(media && media.alt) || ""}`);
            if (!media) {
                continue;
            }
            if (media.type === "image") {
                const status = Images.State(Images.Load(media.src)).status;
                mediaStates.push(`${i}:${status}`);
                if (status === "failed") {
                    failedMedia[i] = true;
                }
            } else if (media.type === "video") {
                const failed = Images.VideoFailed(media.src);
                mediaStates.push(`${i}:${failed ? "failed" : "ok"}`);
                if (failed) {
                    failedMedia[i] = true;
                }
            }
        }
        const dark = Theme.IsDark();
        const hidden = !boolPref(releaseNotes.Get(), true);
        const memoKey = `${highlights.length}:${itemsKey.join("\u001f")}:${mediaStates.join(",")}:${hidden}:${dark}:${I18n.Locale().id}`;
        return v.Memo("release-dialog", memoKey, () =>
            getView().highlights(I18n, v, {
                highlights,
                failedMedia,
                dark,
                hidden,
                setHidden(hide) {
                    releaseNotes.Set({ enabled: !hide });
                },
                close() {
                    Dialog.Close();
                },
                disable() {
                    releaseNotes.Set({ enabled: false });
                    Dialog.Close();
                },
            })
        );
    }

    return {
        settings,
        releaseDialog,
    };
}

module.exports = { create };
