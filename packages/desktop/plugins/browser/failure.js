// Plain-language load and command failures matching upstream
// `packages/gui-plugins/src/browser/failure.ts` and `failure-view.tsx`.

const ui = require("@opencode/ui");

const failure = {};

// How long a transient command failure bar stays before dismissing itself (ms).
failure.NOTICE_MS = 8000;

const LOAD_COPY = {
    unreachable: { title: "failed.unreachable.title", description: "failed.unreachable.description" },
    offline: { title: "failed.offline.title", description: "failed.offline.description" },
    slow: { title: "failed.slow.title", description: "failed.slow.description" },
    insecure: { title: "failed.insecure.title", description: "failed.insecure.description" },
    redirects: { title: "failed.redirects.title", description: "failed.redirects.description" },
    blocked: { title: "failed.blocked.title", description: "failed.blocked.description" },
    crashed: { title: "failed.crashed.title", description: "failed.crashed.description" },
    generic: { title: "failed.generic.title", description: "failed.generic.description" },
};

function classifyChromium(code) {
    if (
        code.startsWith("ERR_CERT_") ||
        code.startsWith("ERR_SSL_") ||
        code.startsWith("ERR_INSECURE_RESPONSE") ||
        code.startsWith("ERR_BAD_SSL_")
    ) {
        return "insecure";
    }
    if (code === "ERR_TIMED_OUT" || code === "ERR_CONNECTION_TIMED_OUT" || code === "ERR_DNS_TIMED_OUT") {
        return "slow";
    }
    if (
        code === "ERR_INTERNET_DISCONNECTED" ||
        code === "ERR_NETWORK_CHANGED" ||
        code === "ERR_NETWORK_ACCESS_DENIED" ||
        code === "ERR_PROXY_CONNECTION_FAILED"
    ) {
        return "offline";
    }
    if (code === "ERR_TOO_MANY_REDIRECTS") {
        return "redirects";
    }
    if (
        code.startsWith("ERR_BLOCKED_BY_") ||
        code.startsWith("ERR_UNSAFE_") ||
        code.startsWith("ERR_DISALLOWED_URL_SCHEME") ||
        code.startsWith("ERR_UNKNOWN_URL_SCHEME") ||
        code.startsWith("ERR_ACCESS_DENIED")
    ) {
        return "blocked";
    }
    if (
        code.startsWith("ERR_NAME_NOT_RESOLVED") ||
        code.startsWith("ERR_NAME_RESOLUTION_FAILED") ||
        code.startsWith("ERR_CONNECTION_") ||
        code.startsWith("ERR_ADDRESS_") ||
        code.startsWith("ERR_TUNNEL_CONNECTION_FAILED") ||
        code.startsWith("ERR_SOCKS_CONNECTION_") ||
        code.startsWith("ERR_INVALID_URL")
    ) {
        return "unreachable";
    }
    return "generic";
}

// Maps a tab's `loadError` to plain-language copy, reload eligibility, and optional developer code
// (`failure.ts::loadFailure`). HTTP status lines keep ONLY the 3-digit number, never site text.
failure.load = function (errorText) {
    if (errorText === "browser.restore.outside") {
        return { kind: "unavailable", title: "failed.unavailable.title", description: "restore.outside", reload: false, code: null };
    }
    if (errorText === "browser.restore.refused") {
        return { kind: "unavailable", title: "failed.unavailable.title", description: "restore.refused", reload: false, code: null };
    }
    if (errorText === "browser.artifact.missing") {
        return { kind: "unavailable", title: "failed.unavailable.title", description: "artifact.missing", reload: true, code: null };
    }
    if (errorText === "page_crashed") {
        const c = LOAD_COPY.crashed;
        return { kind: "crashed", title: c.title, description: c.description, reload: true, code: null };
    }
    // Bare 3-digit HTTP status only; never echo text supplied by a remote site.
    const statusMatch = /^(\d{3})(?:$|[^\d])/.exec(errorText);
    if (statusMatch) {
        const c = LOAD_COPY.generic;
        return { kind: "generic", title: c.title, description: c.description, reload: true, code: statusMatch[1] };
    }
    const codeMatch = /(ERR_[A-Z0-9_]+)/.exec(errorText);
    const code = codeMatch ? codeMatch[1] : null;
    const kind = code ? classifyChromium(code) : "generic";
    const c = LOAD_COPY[kind] || LOAD_COPY.generic;
    return { kind, title: c.title, description: c.description, reload: true, code };
};

// Plain-language sentence for an address refusal code (`failure.ts::refusalText`).
failure.refusalKey = function (code) {
    if (code === "browser.address.credentials") {
        return "refused.credentials";
    } else if (code === "browser.address.home") {
        return "refused.homeWorkspace";
    } else if (code === "browser.address.broad_workspace") {
        return "refused.broadWorkspace";
    } else if (code === "browser.address.workspace") {
        return "refused.workspace";
    } else if (code === "browser.preview.restricted") {
        return "preview.restricted";
    } else if (code === "browser.preview.unsupported") {
        return "preview.unsupported";
    } else if (code === "browser.proxy.required") {
        return "refused.proxyRequired";
    } else if (code === "browser.proxy.invalid") {
        return "refused.proxyInvalid";
    } else if (code === "browser.passkeys.unrestricted") {
        return "refused.passkeysUnrestricted";
    }
    return "refused.web";
};

// Renders the failed-load page where the document would sit (`failure-view.tsx::FailurePage`).
failure.renderPage = function (view, i18n, info, actions) {
    const iconName = info.kind === "insecure" ? "outline-hexagonal-warning" : "outline-globe";
    const children = [
        ui.icon(iconName, { size: 20, color: "icon-weak", mb: 8 }),
        ui.text(i18n.T(info.title), { size: 13, weight: "medium", lineHeight: 16, color: "text-chrome", textAlign: "center" }),
        ui.text(i18n.T(info.description), { size: 13, weight: "regular", lineHeight: 20, color: "text-muted", textAlign: "center", wrap: true, maxW: 360 }),
    ];
    if (actions.length > 0) {
        const buttons = [];
        for (let idx = 0; idx < actions.length; idx++) {
            const act = actions[idx];
            buttons.push(ui.button({
                key: act.key,
                text: act.label,
                size: "small",
                variant: idx === 0 ? "neutral" : "ghost",
                onPress: view.Handler(() => {
                    act.run();
                }),
            }));
        }
        children.push(ui.row({ mt: 12, gap: 8, align: "center", justify: "center" }, buttons));
    }
    if (info.code != null && info.code !== "") {
        children.push(ui.text(info.code, {
            key: "browser-failed-code",
            dir: "ltr",
            mt: 16,
            size: 11,
            weight: "regular",
            lineHeight: 16,
            mono: true,
            color: "text-faint",
            textAlign: "center",
        }));
    }
    return ui.col({
        key: "browser-failed",
        dir: "auto",
        w: "full",
        grow: 1,
        minH: 0,
        px: 24,
        pt: 24,
        pb: 200,
        gap: 8,
        align: "center",
        justify: "center",
    }, children);
};

// Renders a single-line notice bar above the page with an optional action button and dismiss button.
failure.renderActionBar = function (view, i18n, key, words, actionLabel, action, dismiss, actionKey) {
    const rowItems = [
        ui.text(words, {
            role: "alert",
            size: 13,
            weight: "regular",
            lineHeight: 18,
            color: "text-chrome",
            wrap: true,
            grow: 1,
            shrink: true,
            minW: 0,
        }),
    ];
    if (action && actionLabel && actionLabel !== "") {
        rowItems.push(ui.button({
            key: actionKey || `${key}-action`,
            text: actionLabel,
            size: "small",
            variant: "neutral",
            onPress: view.Handler(() => {
                action();
            }),
        }));
    }
    rowItems.push(ui.iconButton({
        key: `${key}-dismiss`,
        icon: "close",
        variant: "ghost-muted",
        size: "small",
        label: i18n.T("refused.dismiss"),
        help: i18n.T("refused.dismiss"),
        onPress: view.Handler(() => {
            dismiss();
        }),
    }));
    return ui.col({ key, w: "full" }, [
        ui.row({ dir: "auto", w: "full", px: 12, py: 8, gap: 12, align: "center", fill: "surface-1" }, rowItems),
        ui.col({ w: "full", h: 1, fill: "border-weak" }),
    ]);
};

// Renders a single-line notice bar above the page (`failure-view.tsx::FailureBar`).
failure.renderBar = function (view, i18n, key, words, retry, dismiss) {
    return failure.renderActionBar(
        view,
        i18n,
        key,
        words,
        retry ? i18n.T("common.retry") : null,
        retry,
        dismiss,
        `${key}-retry`
    );
};

module.exports = failure;
