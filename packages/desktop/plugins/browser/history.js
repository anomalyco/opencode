// Browsing history helpers, omnibox suggestion merging, completion suffix, and multi-word
// match highlighting matching upstream `UP-106` (`#65073`,
// `packages/gui-plugins/src/browser/history/{page.ts,match.ts,suggest.ts}`).

const history = {};

const MAX_VISITS = 30;
const MAX_URL_LENGTH = 2048;

const SENSITIVE_AUTH_PARAMS = new Set([
    "code",
    "token",
    "access_token",
    "refresh_token",
    "id_token",
    "state",
    "samlrequest",
    "samlresponse",
    "samlart",
    "relaystate",
    "oauth_token",
    "oauth_token_secret",
    "oauth_verifier",
    "session_token",
    "session_state",
    "client_secret",
    "api_key",
    "apikey",
    "auth_token",
    "csrf_token",
    "xsrf_token",
    "code_verifier",
    "jwt",
    "password",
    "passwd",
    "secret",
    "x-amz-signature",
    "x-amz-security-token",
    "x-amz-credential",
]);

const MAX_NESTED_URL_DEPTH = 3;

function percentDecodeSafe(input) {
    if (!input.includes("%")) {
        return input;
    }
    try {
        return decodeURIComponent(input);
    } catch (_) {
        return input.replace(/%([0-9a-fA-F]{2})/g, (m, hex) => {
            const code = parseInt(hex, 16);
            return code <= 0x7f ? String.fromCharCode(code) : m;
        });
    }
}

function isSensitiveKey(key) {
    return SENSITIVE_AUTH_PARAMS.has(percentDecodeSafe(key).trim().toLowerCase());
}

function isSensitivePair(part, requireEquals) {
    const eq = part.indexOf("=");
    if (eq === -1) {
        return !requireEquals && isSensitiveKey(part);
    }
    return isSensitiveKey(part.slice(0, eq));
}

function hasQueryOrFragKv(s) {
    const q = s.indexOf("?");
    const h = s.indexOf("#");
    if (q === -1 && h === -1) {
        return false;
    }
    const pos = q === -1 ? h : h === -1 ? q : Math.min(q, h);
    return s.indexOf("=", pos + 1) !== -1;
}

function isNestedUrl(decoded) {
    return /^https?:\/\//i.test(decoded) || hasQueryOrFragKv(decoded);
}

function sanitizeNestedValue(val, depth) {
    if (depth >= MAX_NESTED_URL_DEPTH || val.length < 2) {
        return null;
    }
    const hasPct = val.includes("%");
    if (!hasPct && !hasQueryOrFragKv(val)) {
        return null;
    }
    const decoded = hasPct ? percentDecodeSafe(val) : val;
    if (!isNestedUrl(decoded)) {
        return null;
    }
    const clean = sanitizeUrlDepth(decoded, depth + 1);
    if (clean === decoded) {
        return null;
    }
    return hasPct ? encodeURIComponent(clean) : clean;
}

function stripSensitivePairs(raw, requireEquals, depth) {
    if (raw === "") {
        return raw;
    }
    const parts = raw.split("&");
    let changed = false;
    const kept = [];
    for (const part of parts) {
        if (part === "") {
            continue;
        }
        if (isSensitivePair(part, requireEquals)) {
            changed = true;
            continue;
        }
        const eq = part.indexOf("=");
        if (eq !== -1) {
            const cleanVal = sanitizeNestedValue(part.slice(eq + 1), depth);
            if (cleanVal !== null) {
                changed = true;
                kept.push(`${part.slice(0, eq)}=${cleanVal}`);
                continue;
            }
        }
        kept.push(part);
    }
    return changed ? kept.join("&") : raw;
}

function sanitizeFragment(frag, depth) {
    const q = frag.indexOf("?");
    if (q !== -1 && (frag.indexOf("=") === -1 || frag.indexOf("=") > q)) {
        const before = frag.slice(0, q);
        const after = frag.slice(q + 1);
        const clean = stripSensitivePairs(after, false, depth);
        if (clean === after) {
            return frag;
        }
        return clean === "" ? before : `${before}?${clean}`;
    }
    if (frag.indexOf("=") === -1) {
        return frag;
    }
    return stripSensitivePairs(frag, true, depth);
}

function sanitizeUrlDepth(url, depth) {
    const q = url.indexOf("?");
    const h = url.indexOf("#");
    if (q === -1 && h === -1) {
        return url;
    }
    const qfStart = q === -1 ? h : h === -1 ? q : Math.min(q, h);
    const prefix = url.slice(0, qfStart);
    const qf = url.slice(qfStart);
    let query = null;
    let frag = null;
    if (qf.startsWith("?")) {
        const fh = qf.indexOf("#");
        if (fh !== -1) {
            query = qf.slice(1, fh);
            frag = qf.slice(fh + 1);
        } else {
            query = qf.slice(1);
        }
    } else if (qf.startsWith("#")) {
        frag = qf.slice(1);
    }
    const cleanQ = query !== null ? stripSensitivePairs(query, false, depth) : null;
    const cleanF = frag !== null ? sanitizeFragment(frag, depth) : null;
    if (cleanQ === query && cleanF === frag) {
        return url;
    }
    let out = prefix;
    if (cleanQ !== null && cleanQ !== "") {
        out += `?${cleanQ}`;
    }
    if (cleanF !== null && cleanF !== "") {
        out += `#${cleanF}`;
    }
    return out;
}

// Strips sensitive OAuth/SAML/auth query & fragment params (including percent-encoded keys and
// nested redirect URLs) matching Rust `history::page::sanitize_url`.
history.sanitizeUrl = function (url) {
    return sanitizeUrlDepth(url, 0);
};

function sanitizeTitle(title, rawUrl) {
    if (typeof title !== "string" || title === "") {
        return title;
    }
    const trimmed = title.trim();
    const rawNoScheme = rawUrl.replace(/^https?:\/\//i, "");
    const rawBare = history.bare(rawUrl);
    const urlShaped = /^https?:\/\//i.test(trimmed)
        || ((trimmed.includes("?") || trimmed.includes("#"))
            && (rawUrl.startsWith(trimmed) || rawNoScheme.startsWith(trimmed) || rawBare.startsWith(trimmed)));
    return urlShaped ? history.sanitizeUrl(trimmed) : title;
}

// The pages the history records: web pages only, never blank pages, internal URLs, or isolated
// workspace/artifact previews (`file://`, `workspace://`, `artifact://`, `oc-preview://`).
history.recordable = function (url) {
    return /^https?:\/\//i.test(url);
};

// Canonical web-page deduplication key matching Rust `history::page::page_key`.
history.pageKey = function (url) {
    const clean = history.sanitizeUrl(url);
    if (clean.length === 0 || clean.length > MAX_URL_LENGTH) {
        return null;
    }
    const restMatch = /^https?:\/\/([\s\S]+)$/i.exec(clean);
    if (!restMatch) {
        return null;
    }
    const rest = restMatch[1];
    const authMatch = /^([^/?#]*)/.exec(rest);
    const auth = authMatch ? authMatch[1] : "";
    if (auth === "" || auth.includes("@")) {
        return null;
    }
    const host = auth.toLowerCase().replace(/^www\./, "");
    const tail = rest.slice(auth.length);
    const tailMatch = /^([^?#]*)([\s\S]*)$/.exec(tail);
    const pathPart = tailMatch ? tailMatch[1] : "";
    const qfPart = tailMatch ? tailMatch[2] : "";
    const cleanPath = pathPart.replace(/\/+$/, "");
    return `${host}${cleanPath}${qfPart}`;
};

history.remember = function (visits, visit) {
    const cleanUrl = history.sanitizeUrl(visit.url);
    let title = sanitizeTitle(visit.title, visit.url);
    let icon = visit.icon;
    for (const v of visits) {
        if (v.url === cleanUrl) {
            if (title === "") {
                title = v.title;
            }
            if ((icon == null || icon === "") && v.icon != null && v.icon !== "") {
                icon = v.icon;
            }
        }
    }
    const out = [{ url: cleanUrl, title, icon }];
    for (const v of visits) {
        if (v.url !== cleanUrl && out.length < MAX_VISITS) {
            out.push({ url: v.url, title: v.title, icon: v.icon });
        }
    }
    return out;
};

history.forget = function (visits, url) {
    const targetKey = history.pageKey(url);
    const out = [];
    for (const v of visits) {
        const k = history.pageKey(v.url);
        if (v.url !== url && (targetKey == null || k !== targetKey)) {
            out.push(v);
        }
    }
    return out;
};

// The address without its web scheme or a leading `www.`, as people type it.
history.bare = function (url) {
    return url.replace(/^https?:\/\//i, "").replace(/^www\./i, "");
};

// Strips trailing slash on a bare host (`https://github.com/` -> `https://github.com`).
function hostOnly(url) {
    return url.replace(/^([A-Za-z][A-Za-z0-9+.-]*:\/\/[^/?#]+)\/$/, "$1");
}

// What a chosen history row fills into the address field (`page.ts::filled`):
// strips `http://` and trailing slash on a bare host; keeps `https://`.
history.filled = function (url) {
    return hostOnly(url).replace(/^http:\/\//i, "");
};

// Inline completion suffix after `text`, when `url` begins with `text` (`page.ts::completion`).
// Returns `""` when `text` is the whole address, `null` when `url` doesn't begin with `text` or
// `text` contains spaces.
history.completion = function (text, url) {
    if (text === "" || /\s/.test(text)) {
        return null;
    }
    const typed = text.toLowerCase();
    const hOnly = hostOnly(url);
    const forms = [
        history.bare(hOnly),
        hOnly.replace(/^https?:\/\//i, ""),
        hOnly,
        history.bare(url),
        url.replace(/^https?:\/\//i, ""),
        url,
    ];
    for (const form of forms) {
        if (form.toLowerCase().startsWith(typed)) {
            return form.slice(text.length);
        }
    }
    return null;
};

function queryWords(query) {
    const out = [];
    const matches = query.toLowerCase().match(/\S+/g);
    if (!matches) {
        return out;
    }
    for (const word of matches) {
        const b = history.bare(word);
        if (b !== "") {
            out.push(b);
        }
    }
    return out;
}

// Quality matching `match.ts::matchQuality`: 2 = all words at word start, 1 = inside, 0 = miss.
function matchQuality(words, url, title) {
    if (words.length === 0) {
        return 0;
    }
    const hay = `${history.bare(url)}\n${title}`.toLowerCase();
    let quality = 2;
    for (const w of words) {
        let pos = hay.indexOf(w);
        if (pos === -1) {
            return 0;
        }
        let atStart = false;
        while (pos !== -1) {
            if (pos === 0) {
                atStart = true;
                break;
            }
            const prev = hay[pos - 1];
            if (!/[A-Za-z0-9]/.test(prev)) {
                atStart = true;
                break;
            }
            pos = hay.indexOf(w, pos + 1);
        }
        if (!atStart) {
            quality = 1;
        }
    }
    return quality;
}

// Merges SQLite `answer` pages (frecency-scored) with the window's recent `visits` list
// (`suggest.ts::suggestPages`), returning up to `limit` suggestions with completion suffixes.
history.suggestMerged = function (text, visits, answer, limit) {
    const words = queryWords(text);
    if (words.length === 0) {
        return [];
    }
    const leadTrimmed = text.replace(/^\s+/, "");
    const listed = new Map();
    for (const v of visits) {
        if (history.recordable(v.url)) {
            const k = history.pageKey(v.url) || v.url;
            if (!listed.has(k)) {
                listed.set(k, v);
            }
        }
    }

    const answered = new Set();
    const cands = [];

    for (const page of answer) {
        if (!history.recordable(page.url)) {
            continue;
        }
        const k = history.pageKey(page.url) || page.url;
        answered.add(k);
        const known = listed.get(k);
        const v = {
            url: page.url,
            title: page.title !== "" ? page.title : known ? known.title : "",
            icon: known ? known.icon : null,
        };
        const q = matchQuality(words, v.url, v.title);
        if (q > 0) {
            cands.push({ visit: v, quality: q, score: page.score });
        }
    }

    for (let idx = 0; idx < visits.length; idx++) {
        const v = visits[idx];
        if (!history.recordable(v.url)) {
            continue;
        }
        const k = history.pageKey(v.url) || v.url;
        if (!answered.has(k)) {
            const q = matchQuality(words, v.url, v.title);
            if (q > 0) {
                cands.push({ visit: v, quality: q, score: 1 - idx / 1000 });
            }
        }
    }

    cands.sort((a, b) => {
        if (a.quality !== b.quality) {
            return b.quality - a.quality;
        }
        return b.score - a.score;
    });

    const out = [];
    const count = Math.min(limit, cands.length);
    for (let i = 0; i < count; i++) {
        const v = cands[i].visit;
        out.push({
            url: v.url,
            title: v.title,
            icon: v.icon,
            completion: history.completion(leadTrimmed, v.url),
        });
    }
    return out;
};

// Legacy single-list suggestion helper kept for callers without a SQLite answer.
history.suggest = function (visits, query, limit) {
    const merged = history.suggestMerged(query, visits, [], limit);
    const out = [];
    for (const s of merged) {
        out.push({ url: s.url, title: s.title });
    }
    return out;
};

history.completes = function (visit, query) {
    return history.completion(query.replace(/^\s+/, ""), visit.url) !== null;
};

// Splits `text` around all case-insensitive occurrences of the query's words (`match.ts::markMatches`).
history.highlight = function (text, query) {
    const words = queryWords(query);
    if (words.length === 0 || text === "") {
        return [{ text, match: false }];
    }
    const lower = text.toLowerCase();
    const ranges = [];
    for (const w of words) {
        let at = 0;
        while (true) {
            const s = lower.indexOf(w, at);
            if (s === -1) {
                break;
            }
            const e = s + w.length;
            ranges.push([s, e]);
            at = e;
        }
    }
    if (ranges.length === 0) {
        return [{ text, match: false }];
    }
    ranges.sort((a, b) => a[0] - b[0]);
    const merged = [];
    for (const r of ranges) {
        const last = merged[merged.length - 1];
        if (!last || r[0] > last[1]) {
            merged.push([r[0], r[1]]);
        } else if (r[1] > last[1]) {
            last[1] = r[1];
        }
    }
    const out = [];
    let cur = 0;
    for (const r of merged) {
        if (r[0] > cur) {
            out.push({ text: text.slice(cur, r[0]), match: false });
        }
        out.push({ text: text.slice(r[0], r[1]), match: true });
        cur = r[1];
    }
    if (cur < text.length) {
        out.push({ text: text.slice(cur), match: false });
    }
    return out;
};

module.exports = history;
