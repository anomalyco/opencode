// What the Add WSL server dialog shows (Desktop's `model.ts`, `row-view.ts`), from the app half's
// state and the dialog's own: which distros it lists and how each reads, the primary button,
// the catalog of distros to install, the probe the dialog needs next, and a configured
// distro's row in Settings › Servers.

const model = {};

function hasOwn(obj, key) {
    return Object.prototype.hasOwnProperty.call(obj, key);
}

function hidden(name) {
    const n = name.toLowerCase();
    return n === "docker-desktop" || n === "docker-desktop-data";
}

function hasServer(state, distro) {
    for (const s of state.servers) {
        if (s.config.distro === distro) {
            return true;
        }
    }
    return false;
}

// Jobs the dialog waits for: WSL's, and those of distros without a server (an added server's
// jobs belong to its row).
function dialogJobRunning(state) {
    if (state.hostJob === "busy") {
        return true;
    }
    for (const distro of Object.keys(state.distroJobs)) {
        if (!hasServer(state, distro)) {
            return true;
        }
    }
    return false;
}

function installedOf(state, name) {
    for (const i of state.installed) {
        if (i.name === name) {
            return i;
        }
    }
    return null;
}

function ready(state, name) {
    const installed = installedOf(state, name);
    const probe = hasOwn(state.distroProbes, name) ? state.distroProbes[name] : null;
    if (!installed || !probe || installed.version === 1) {
        return false;
    }
    return probe.canExecute && probe.hasBash && probe.hasCurl;
}

function selectedDistro(selected, visible, addable) {
    if (selected) {
        for (const i of addable) {
            if (i.name === selected && i.version !== 1) {
                return selected;
            }
        }
    }
    for (const d of visible) {
        if (d.isDefault && d.version !== 1) {
            for (const a of addable) {
                if (a.name === d.name) {
                    return d.name;
                }
            }
        }
    }
    for (const a of addable) {
        if (a.version !== 1) {
            return a.name;
        }
    }
    return null;
}

function runtimeState(state) {
    if (!state) {
        return "loading";
    }
    if (state.pendingRestart) {
        return "pendingRestart";
    }
    if (!state.runtime) {
        return "checking";
    }
    if (!state.runtime.available) {
        return "unavailable";
    }
    return "ready";
}

function checking() {
    return { label: { key: "onboarding.distroStatus.checking" }, tone: "muted" };
}

function status(state, name, probingAddable) {
    if (!state) {
        return null;
    }
    const installed = installedOf(state, name);
    if (installed && installed.version === 1) {
        return { label: { key: "onboarding.distroStatus.unsupported" }, tone: "muted" };
    }
    const probing = probingAddable || state.distroJobs[name] === "probing";
    const probe = hasOwn(state.distroProbes, name) ? state.distroProbes[name] : null;
    if (!probe) {
        return probing ? checking() : null;
    }
    if (!probe.canExecute) {
        if (!installed) {
            return { label: { key: "onboarding.distroNotInstalled", params: { distro: name } }, tone: "warning" };
        }
        return { label: { key: "onboarding.openDistroOnce", params: { distro: name } }, tone: "warning" };
    }
    if (!probe.hasBash || !probe.hasCurl) {
        return { label: { key: "onboarding.distroStatus.missingTools" }, tone: "warning" };
    }
    const check = hasOwn(state.opencodeChecks, name) ? state.opencodeChecks[name] : null;
    if (!check) {
        return probing ? checking() : null;
    }
    if (!check.resolvedPath) {
        return { label: { key: "onboarding.distroStatus.opencodeMissing" }, tone: "warning" };
    }
    if (check.error) {
        return { label: { key: "onboarding.installOpencode" }, tone: "warning" };
    }
    return { label: { key: "onboarding.distroStatus.ready" }, tone: "success" };
}

function settled(state, selected) {
    if (!state || !selected) {
        return false;
    }
    const installed = installedOf(state, selected);
    if ((installed && installed.version === 1) || !hasOwn(state.distroProbes, selected) || !state.distroProbes[selected]) {
        return false;
    }
    return !ready(state, selected) || (hasOwn(state.opencodeChecks, selected) && state.opencodeChecks[selected] != null);
}

function primary(state, selected, check, busy, installingOpencode, adding, probingAddable) {
    const isReady = selected !== null && state !== null && ready(state, selected);
    const probingSelected = probingAddable && !settled(state, selected);
    const job = selected && state ? state.distroJobs[selected] : null;
    const probingOpencode = probingSelected || (isReady && (check == null || job === "probing"));
    const installing = job === "updating" || installingOpencode;
    if (!isReady || probingOpencode) {
        return {
            variant: "contrast",
            label: probingSelected ? { key: "onboarding.distroStatus.checking" } : { key: "server.add" },
            disabled: true,
            action: null,
            loading: probingSelected,
            minWidth: null,
        };
    }
    const opencodeReady = check != null && check.resolvedPath != null && check.error == null;
    if (!opencodeReady) {
        return {
            variant: "neutral",
            label: installing ? { key: "onboarding.updatingOpencode" } : { key: "onboarding.installOpencode" },
            disabled: busy,
            action: "install-opencode",
            loading: installing,
            minWidth: 129,
        };
    }
    return {
        variant: "contrast",
        label: adding ? { key: "onboarding.adding" } : { key: "server.add" },
        disabled: busy,
        action: "add",
        loading: adding,
        minWidth: null,
    };
}

function installable(installed, online) {
    const names = {};
    for (const i of installed) {
        names[i.name] = true;
    }
    let versionedUbuntu = false;
    for (const o of online) {
        if (/^Ubuntu-\d/.test(o.name)) {
            versionedUbuntu = true;
        }
    }
    const out = [];
    for (const o of online) {
        if (!hasOwn(names, o.name) && (o.name !== "Ubuntu" || !versionedUbuntu)) {
            out.push(o);
        }
    }
    return out;
}

// `fuzzysort` over label and name: every query character in order, the tighter and earlier the
// match the higher it ranks.
function filter(distros, search) {
    const q = search.trim().toLowerCase();
    if (q.length === 0) {
        return distros;
    }
    const qChars = Array.from(q);
    function score(text) {
        const t = text.toLowerCase();
        let at = 0;
        let first = null;
        let last = 0;
        for (const c of qChars) {
            const found = t.indexOf(c, at);
            if (found === -1) {
                return null;
            }
            if (first === null) {
                first = found;
            }
            last = found;
            at = found + c.length;
        }
        const f = first !== null ? first : 0;
        return -(last - f) * 10 - (f + 1);
    }
    const scored = [];
    for (let index = 0; index < distros.length; index += 1) {
        const d = distros[index];
        const a = score(d.label);
        const b = score(d.name);
        const s = a !== null && b !== null ? Math.max(a, b) : a !== null ? a : b;
        if (s !== null) {
            scored.push({ s, d, i: index });
        }
    }
    scored.sort((x, y) => {
        if (x.s !== y.s) {
            return y.s - x.s;
        }
        return x.i - y.i;
    });
    const out = [];
    for (const x of scored) {
        out.push(x.d);
    }
    return out;
}

// The dialog's view model (`addServerViewModel`). `dialog` is the dialog machine's state.
model.build = function build(state, dialog, search, probingAddable) {
    const visibleInstalled = [];
    const visibleOnline = [];
    const addable = [];
    for (const i of state ? state.installed : []) {
        if (!hidden(i.name)) {
            visibleInstalled.push(i);
        }
    }
    for (const o of state ? state.online : []) {
        if (!hidden(o.name)) {
            visibleOnline.push(o);
        }
    }
    for (const i of visibleInstalled) {
        if (!(state && hasServer(state, i.name))) {
            addable.push(i);
        }
    }
    const selected = selectedDistro(dialog.selectedDistro, visibleInstalled, addable);
    const check = selected && state && hasOwn(state.opencodeChecks, selected) ? state.opencodeChecks[selected] : null;
    const installableDistros = installable(visibleInstalled, visibleOnline);
    const filtered = filter(installableDistros, search);
    let target = dialog.catalogTarget ?? null;
    let targetOk = false;
    for (const d of filtered) {
        if (d.name === target) {
            targetOk = true;
        }
    }
    if (!targetOk) {
        target = filtered.length > 0 ? filtered[0].name : null;
    }
    const busyDialog =
        dialog.status === "main-running" || dialog.status === "catalog-installing" || dialog.status === "completed";
    const adding = (dialog.status === "main-running" && dialog.op.kind === "add-server") || dialog.status === "completed";
    const installingOpencode =
        selected !== null &&
        dialog.status === "main-running" &&
        dialog.op.kind === "install-opencode" &&
        dialog.op.distro === selected;
    const working = (state !== null && dialogJobRunning(state)) || busyDialog;
    const statuses = {};
    for (const i of addable) {
        statuses[i.name] = status(state, i.name, probingAddable);
    }
    let installingCatalog = dialog.status === "catalog-installing";
    if (state) {
        for (const j of Object.values(state.distroJobs)) {
            if (j === "installing") {
                installingCatalog = true;
            }
        }
    }
    return {
        view: dialog.status === "catalog" || dialog.status === "catalog-installing" ? "catalog" : "main",
        adding,
        busy: working || probingAddable,
        runtimeState: runtimeState(state),
        visibleInstalled,
        addable,
        selected,
        statuses,
        primary: primary(state, selected, check, working, installingOpencode, adding, probingAddable),
        installable: installableDistros,
        filtered,
        catalogTarget: target,
        installingCatalog,
    };
};

// The probe the dialog needs next (`addServerProbePlan`).
model.plan = function plan(state, view, busy, selected, addable) {
    if (!state) {
        return null;
    }
    if (!busy && !state.pendingRestart) {
        if (!state.runtime) {
            return { kind: "auto", key: "auto:runtime", action: "probeRuntime" };
        }
        if (state.runtime.available && state.installed.length === 0 && state.online.length === 0) {
            return { kind: "auto", key: "auto:distros", action: "refreshDistros" };
        }
    }
    if (!(state.runtime && state.runtime.available) || state.pendingRestart || view !== "main" || busy || dialogJobRunning(state)) {
        return null;
    }
    const ordered = [];
    for (const i of addable) {
        if (i.name === selected) {
            ordered.push(i);
        }
    }
    for (const i of addable) {
        if (i.name !== selected) {
            ordered.push(i);
        }
    }
    const pending = [];
    const distros = [];
    for (const i of ordered) {
        if (i.version !== 1) {
            distros.push(i.name);
            if (!hasOwn(state.distroProbes, i.name) || !state.distroProbes[i.name]) {
                pending.push(`distro:${i.name}`);
            } else if (ready(state, i.name) && (!hasOwn(state.opencodeChecks, i.name) || !state.opencodeChecks[i.name])) {
                pending.push(`opencode:${i.name}`);
            }
        }
    }
    if (pending.length === 0) {
        return null;
    }
    return { kind: "addable", key: "addable:" + pending.join("|"), distros };
};

// A configured distro's row (`wslRowView`): its OpenCode version, its install or update button,
// whether Retry start and Remove are offered.
model.row = function row(state, distro) {
    const job = state && hasOwn(state.distroJobs, distro) ? state.distroJobs[distro] : null;
    const check = state && hasOwn(state.opencodeChecks, distro) ? state.opencodeChecks[distro] : null;
    let action = null;
    if (check) {
        if (!check.resolvedPath) {
            action = "onboarding.installOpencode";
        }
    }
    let runtime = null;
    let error = null;
    for (const s of state ? state.servers : []) {
        if (s.config.distro === distro) {
            runtime = s.runtime.kind;
            error =
                s.runtime.kind === "failed" && typeof s.runtime.message === "string"
                    ? s.runtime.message.trim() || null
                    : null;
        }
    }
    const free = job == null || job === "starting";
    return {
        version: check ? check.version ?? null : null,
        button: action ? { label: job === "updating" ? "server.updating" : action, disabled: !free } : null,
        retry: job == null && (runtime === "failed" || runtime === "stopped"),
        removable: free,
        runtime,
        error,
    };
};

module.exports = model;
