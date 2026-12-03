// Refused-navigation notices and 500 ms input activation guard matching upstream
// `packages/gui-plugins/src/browser/activation-delay.ts`, `refusal-notice.ts`, and `refusal-bar.tsx`.

const ui = require("@opencode/ui");
const hostDisplay = require("./host_display");

const refusal = {};

// How long a guarded control ignores presses after appearing or changing (`ACTIVATION_DELAY_MS`).
refusal.ACTIVATION_DELAY_MS = 500;

// Schemes permitted to offer Open from any source (`refusal-notice.ts` `apps`).
const APPS = new Set([
    "mailto",
    "tel",
    "sms",
    "facetime",
    "slack",
    "msteams",
    "zoommtg",
    "zoomus",
    "discord",
    "spotify",
    "figma",
    "linear",
    "notion",
    "obsidian",
    "tg",
    "whatsapp",
    "x-github-client",
    "github-windows",
    "github-mac",
]);

// Editor schemes may only offer Open from a user-activated page click, never from conversation.
const PAGE_ONLY = new Set([
    "vscode",
    "vscode-insiders",
    "cursor",
    "zed",
    "jetbrains",
]);

// Never offered as external app schemes (`refusal-notice.ts` `denied`).
const DENIED = new Set([
    "http",
    "https",
    "file",
    "javascript",
    "data",
    "vbscript",
    "chrome",
    "chrome-extension",
    "oc",
    "oc-preview",
    "workspace",
    "about",
    "blob",
    "filesystem",
    "shell",
    "ms-msdt",
    "search-ms",
    "ms-officecmd",
]);

// Strict UTF-8 decoder for percent-decoded byte sequences (rejects overlong, surrogate, and
// truncated sequences, matching strict UTF-8 codepoint validation).
function decodeUtf8Strict(bytes) {
    let out = "";
    let i = 0;
    const len = bytes.length;
    while (i < len) {
        const b0 = bytes[i];
        if (b0 < 0x80) {
            out += String.fromCharCode(b0);
            i += 1;
        } else if ((b0 & 0xe0) === 0xc0) {
            if (i + 1 >= len) {
                return null;
            }
            const b1 = bytes[i + 1];
            if ((b1 & 0xc0) !== 0x80) {
                return null;
            }
            const cp = ((b0 & 0x1f) << 6) | (b1 & 0x3f);
            if (cp < 0x80) {
                return null;
            }
            out += String.fromCodePoint(cp);
            i += 2;
        } else if ((b0 & 0xf0) === 0xe0) {
            if (i + 2 >= len) {
                return null;
            }
            const b1 = bytes[i + 1];
            const b2 = bytes[i + 2];
            if ((b1 & 0xc0) !== 0x80 || (b2 & 0xc0) !== 0x80) {
                return null;
            }
            const cp = ((b0 & 0x0f) << 12) | ((b1 & 0x3f) << 6) | (b2 & 0x3f);
            if (cp < 0x800 || (cp >= 0xd800 && cp <= 0xdfff)) {
                return null;
            }
            out += String.fromCodePoint(cp);
            i += 3;
        } else if ((b0 & 0xf8) === 0xf0) {
            if (i + 3 >= len) {
                return null;
            }
            const b1 = bytes[i + 1];
            const b2 = bytes[i + 2];
            const b3 = bytes[i + 3];
            if ((b1 & 0xc0) !== 0x80 || (b2 & 0xc0) !== 0x80 || (b3 & 0xc0) !== 0x80) {
                return null;
            }
            const cp = ((b0 & 0x07) << 18) | ((b1 & 0x3f) << 12) | ((b2 & 0x3f) << 6) | (b3 & 0x3f);
            if (cp < 0x10000 || cp > 0x10ffff) {
                return null;
            }
            out += String.fromCodePoint(cp);
            i += 4;
        } else {
            return null;
        }
    }
    return out;
}

// Rejects control bytes, bidi overrides/isolates, and percent-encoded control bytes.
function hasUnsafeChars(value) {
    for (const ch of value) {
        const cp = ch.codePointAt(0);
        if (
            cp === undefined ||
            cp < 0x20 ||
            cp === 0x7f ||
            (cp >= 0x80 && cp <= 0x9f) ||
            (cp >= 0xd800 && cp <= 0xdfff) ||
            cp === 0x061c ||
            (cp >= 0x200b && cp <= 0x200f) ||
            (cp >= 0x202a && cp <= 0x202e) ||
            cp === 0x2060 ||
            (cp >= 0x2066 && cp <= 0x2069) ||
            cp === 0xfeff
        ) {
            return true;
        }
    }
    if (/%0[0-9a-f]|%1[0-9a-f]|%7f/i.test(value)) {
        return true;
    }
    return false;
}

const RFC3986_EXTRA = "-._~:/?#[]@!$&'()*+,;=";

// Strict RFC 3986 URI character check: refuses `"`, spaces/whitespace, `\`, `< > ` ^ { | }`,
// controls, non-ASCII, and malformed `%XX` / `%00`–`%1F` / `%7F` across EVERY scheme (`mailto:` included).
function isStrictRfc3986Uri(value) {
    const len = value.length;
    if (len < 1 || len > 2048) {
        return false;
    }
    let i = 0;
    while (i < len) {
        const b = value.charCodeAt(i);
        if (b === 0x25) { // '%'
            if (i + 2 >= len) {
                return false;
            }
            const hex = value.slice(i + 1, i + 3);
            if (!/^[0-9A-Fa-f]{2}$/.test(hex)) {
                return false;
            }
            const dec = parseInt(hex, 16);
            if (Number.isNaN(dec) || dec <= 0x1f || dec === 0x7f) {
                return false;
            }
            i += 3;
        } else {
            const ok =
                (b >= 0x30 && b <= 0x39) ||
                (b >= 0x41 && b <= 0x5a) ||
                (b >= 0x61 && b <= 0x7a) ||
                (b < 128 && RFC3986_EXTRA.includes(value[i]));
            if (!ok) {
                return false;
            }
            i += 1;
        }
    }
    return true;
}

function hasCredentials(value, schemeLen) {
    const rest = value.slice(schemeLen + 1);
    if (!rest.startsWith("//")) {
        return false;
    }
    const authMatch = /^([^/?#]*)/.exec(rest.slice(2));
    const authority = authMatch ? authMatch[1] : "";
    return authority.includes("@");
}

// Strict RFC 6068 allow-list of `mailto:` query keys (`to`, `cc`, `bcc`, `subject`, `body`).
// Preserves `+` verbatim (never turns `+` into space) and rejects any un-decodable key or value.
const MAILTO_ALLOWED_KEYS = new Set(["to", "cc", "bcc", "subject", "body"]);

function percentDecodeStrict(raw) {
    const bytes = [];
    let i = 0;
    const len = raw.length;
    while (i < len) {
        const ch = raw[i];
        if (ch === "%") {
            if (i + 2 >= len) {
                return null;
            }
            const hex = raw.slice(i + 1, i + 3);
            if (!/^[0-9A-Fa-f]{2}$/.test(hex)) {
                return null;
            }
            const byte = parseInt(hex, 16);
            if (Number.isNaN(byte) || byte <= 0x1f || byte === 0x7f) {
                return null;
            }
            bytes.push(byte);
            i += 3;
        } else {
            const code = raw.charCodeAt(i);
            if (code >= 128) {
                return null;
            }
            bytes.push(code);
            i += 1;
        }
    }
    const decoded = decodeUtf8Strict(new Uint8Array(bytes));
    if (decoded == null || hasUnsafeChars(decoded)) {
        return null;
    }
    return decoded;
}

function mailtoQueryAllowed(value) {
    const tail = value.slice(7);
    if (tail === "" || tail.startsWith("//") || tail.includes("#")) {
        return false;
    }
    const pathMatch = /^([^?]*)/.exec(tail);
    const pathPart = pathMatch ? pathMatch[1] : "";
    if (pathPart !== "" && percentDecodeStrict(pathPart) == null) {
        return false;
    }
    const queryMatch = /\?([\s\S]*)$/.exec(tail);
    const query = queryMatch ? queryMatch[1] : null;
    if (query == null || query === "") {
        return true;
    }
    const pairs = query.match(/[^&]+/g) || [];
    for (const pair of pairs) {
        const kv = /^([^=]*)=([\s\S]*)$/.exec(pair);
        if (!kv) {
            return false;
        }
        const keyDec = percentDecodeStrict(kv[1]);
        const valDec = percentDecodeStrict(kv[2]);
        if (keyDec == null || valDec == null) {
            return false;
        }
        if (!MAILTO_ALLOWED_KEYS.has(keyDec.toLowerCase())) {
            return false;
        }
    }
    return true;
}

// Validates an external app URL (`refusal-notice.ts::externalTarget`), returning `"open"`,
// `"copy"`, or `null` when denied. Never trims away bad characters.
refusal.externalTarget = function (value, source) {
    const src = source ?? "page";
    if (!isStrictRfc3986Uri(value) || hasUnsafeChars(value)) {
        return null;
    }
    const schemeMatch = /^([A-Za-z][A-Za-z0-9+.-]*):/.exec(value);
    if (!schemeMatch) {
        return null;
    }
    const rawScheme = schemeMatch[1];
    const scheme = rawScheme.toLowerCase();
    if (DENIED.has(scheme) || scheme.startsWith("opencode")) {
        return null;
    }
    if (hasCredentials(value, rawScheme.length)) {
        return null;
    }
    if (scheme === "mailto") {
        return mailtoQueryAllowed(value) ? "open" : "copy";
    }
    if (src === "conversation" && scheme === "obsidian") {
        const tail = value.slice(rawScheme.length + 1);
        const okObsidian = /^\/\/(?:open|search)(?:$|\?)/.test(tail);
        if (!okObsidian) {
            return "copy";
        }
    }
    const permitted = APPS.has(scheme) || (src === "page" && PAGE_ONLY.has(scheme));
    return permitted && value.length <= 200 ? "open" : "copy";
};

// Returns whether `nowMs` is past the 500 ms activation delay and not held by an agent reveal guard.
refusal.allowed = function (shownAtMs, nowMs, held) {
    return !held && nowMs >= shownAtMs + refusal.ACTIVATION_DELAY_MS;
};

// Renders the refusal notice bar (`refusal-bar.tsx::RefusalBar`). Buttons stay visually normal
// during the 500 ms activation delay while ignoring early clicks so pages cannot trick users.
refusal.renderBar = function (view, i18n, notice, nowMs, held, onAction, onDismiss) {
    const headerItems = [];
    if (notice.origin !== "") {
        headerItems.push(ui.text(notice.origin, { size: 13, weight: "regular", lineHeight: 18, color: "text-chrome", wrap: true }));
    }
    headerItems.push(ui.text(notice.text, { size: 13, weight: "regular", lineHeight: 18, color: "text-chrome", wrap: true }));

    const topItems = [
        ui.col({ role: "status", grow: 1, shrink: true, minW: 0, gap: 2 }, headerItems),
    ];
    if (notice.action != null) {
        const actionLabel = i18n.T(notice.action === "open" ? "refused.open" : "link.copy");
        topItems.push(ui.button({
            key: "browser-refusal-action",
            text: actionLabel,
            size: "small",
            variant: "neutral",
            onPress: view.Handler(() => {
                if (refusal.allowed(notice.shownAtMs, nowMs(), held)) {
                    onAction();
                }
            }),
        }));
    }
    topItems.push(ui.iconButton({
        key: "browser-refusal-dismiss",
        icon: "close",
        variant: "ghost-muted",
        size: "small",
        label: i18n.T("refused.dismiss"),
        help: i18n.T("refused.dismiss"),
        onPress: view.Handler(() => {
            if (refusal.allowed(notice.shownAtMs, nowMs(), held)) {
                onDismiss();
            }
        }),
    }));

    const rows = [
        ui.row({ w: "full", gap: 12, align: "center" }, topItems),
    ];
    if (notice.target != null && notice.target !== "") {
        const target = notice.target;
        const web = hostDisplay.parts(target);
        let targetNode;
        if (web) {
            targetNode = ui.row({ dir: "ltr", w: "full", minW: 0, align: "center" }, [
                ui.text(hostDisplay.displayHost(target), { size: 12, mono: true, lineHeight: 16, color: "text-muted", noWrap: true }),
                ui.text(web.rest, { size: 12, mono: true, lineHeight: 16, color: "text-muted", truncate: true, shrink: true, minW: 0 }),
            ]);
        } else {
            targetNode = ui.text(target, {
                dir: "ltr",
                size: 12,
                mono: true,
                lineHeight: 16,
                color: "text-muted",
                wrap: true,
            });
        }
        rows.push(ui.col({ key: "browser-refusal-target", w: "full", maxH: 80, scrollY: true }, [targetNode]));
    }
    return ui.col({ key: "browser-refusal", w: "full" }, [
        ui.col({ dir: "auto", w: "full", px: 12, py: 8, gap: 4, fill: "surface-1" }, rows),
        ui.col({ w: "full", h: 1, fill: "border-weak" }),
    ]);
};

module.exports = refusal;
