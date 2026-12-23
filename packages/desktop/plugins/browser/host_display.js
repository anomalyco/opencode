// Canonical ASCII/punycode host display and left-elision matching upstream
// `packages/gui-plugins/src/browser/host-display.ts`: keeps the registrable right edge visible
// behind a leading ellipsis rather than cutting off the end, and converts non-ASCII IDN labels
// to RFC 3492 punycode (`xn--...`) so homograph domains are shown safely.

const hostDisplay = {};

// Maximum host characters shown as text in prompts, bars, and lists (`HOST_MAX`).
hostDisplay.HOST_MAX = 64;

const BASE = 36;
const TMIN = 1;
const TMAX = 26;
const SKEW = 38;
const DAMP = 700;
const INITIAL_BIAS = 72;
const INITIAL_N = 128;

function encodeDigit(d) {
    if (d < 26) {
        return String.fromCharCode(97 + d);
    }
    return String.fromCharCode(48 + (d - 26));
}

function adapt(delta, numPoints, first) {
    let d = first ? Math.floor(delta / DAMP) : Math.floor(delta / 2);
    d += Math.floor(d / numPoints);
    let k = 0;
    while (d > Math.floor(((BASE - TMIN) * TMAX) / 2)) {
        d = Math.floor(d / (BASE - TMIN));
        k += BASE;
    }
    return k + Math.floor(((BASE - TMIN + 1) * d) / (d + SKEW));
}

// Decodes string into Unicode code points, returning null on lone surrogates.
function codepoints(s) {
    const out = [];
    for (const ch of s) {
        const cp = ch.codePointAt(0);
        if (cp === undefined || (cp >= 0xd800 && cp <= 0xdfff)) {
            return null;
        }
        out.push(cp);
    }
    return out;
}

// RFC 3492 Bootstring / Punycode encoder for one non-ASCII domain label.
function encodePunycode(label) {
    const cps = codepoints(label);
    if (cps == null) {
        return null;
    }
    const out = [];
    for (const cp of cps) {
        if (cp < 128) {
            const c = cp >= 65 && cp <= 90 ? cp + 32 : cp;
            out.push(String.fromCharCode(c));
        }
    }
    const basic = out.length;
    let handled = basic;
    if (basic > 0) {
        out.push("-");
    }
    let n = INITIAL_N;
    let delta = 0;
    let bias = INITIAL_BIAS;
    while (handled < cps.length) {
        let m = null;
        for (const cp of cps) {
            if (cp >= n && (m === null || cp < m)) {
                m = cp;
            }
        }
        if (m === null) {
            return null;
        }
        delta += (m - n) * (handled + 1);
        n = m;
        for (const cp of cps) {
            if (cp < n) {
                delta += 1;
            } else if (cp === n) {
                let q = delta;
                let k = BASE;
                while (true) {
                    const t = k <= bias ? TMIN : k >= bias + TMAX ? TMAX : k - bias;
                    if (q < t) {
                        break;
                    }
                    out.push(encodeDigit(t + ((q - t) % (BASE - t))));
                    q = Math.floor((q - t) / (BASE - t));
                    k += BASE;
                }
                out.push(encodeDigit(q));
                bias = adapt(delta, handled + 1, handled === basic);
                delta = 0;
                handled += 1;
            }
        }
        delta += 1;
        n += 1;
    }
    return out.join("");
}

function isAscii(s) {
    for (let i = 0; i < s.length; i++) {
        if (s.charCodeAt(i) >= 128) {
            return false;
        }
    }
    return true;
}

// Splits a host by ASCII dot or IDNA label separators (`\u3002`, `\uFF0E`, `\uFF61`).
function splitLabels(raw) {
    const norm = raw.replace(/[\u3002\uFF0E\uFF61]/g, ".");
    return norm.split(".");
}

function canonicalAuthority(authority) {
    if (authority === "" || authority.includes("@")) {
        return null;
    }
    if (/[\x00-\x1f\x7f\s]/.test(authority)) {
        return null;
    }
    let rawHost = authority;
    let port = null;
    if (authority.startsWith("[")) {
        const close = authority.indexOf("]");
        if (close === -1) {
            return null;
        }
        rawHost = authority.slice(0, close + 1);
        const tail = authority.slice(close + 1);
        if (tail !== "") {
            const p = /^:(\d+)$/.exec(tail);
            if (!p) {
                return null;
            }
            port = p[1];
        }
        const lower = rawHost.toLowerCase();
        return port ? `${lower}:${port}` : lower;
    } else {
        const hp = /^(.*):(\d+)$/.exec(authority);
        if (hp) {
            rawHost = hp[1];
            port = hp[2];
        }
    }
    if (rawHost === "") {
        return null;
    }
    const labels = splitLabels(rawHost);
    const out = [];
    for (const label of labels) {
        if (isAscii(label)) {
            out.push(label.toLowerCase());
        } else {
            const enc = encodePunycode(label);
            if (enc == null) {
                return null;
            }
            out.push(`xn--${enc}`);
        }
    }
    const host = out.join(".");
    return port ? `${host}:${port}` : host;
}

// Left-elides `host` behind `"…"` when longer than `max` characters, preserving the registrable
// right edge (domain + port).
hostDisplay.elideLeft = function (host, max) {
    if (max <= 0 || host.length <= max) {
        return host;
    }
    const keep = Math.max(1, max - 1);
    return `…${host.slice(host.length - keep)}`;
};

// The address bar's parts of a credential-free `http:` / `https:` URL (`hostDisplay` in upstream).
hostDisplay.parts = function (address) {
    const trimmed = address.trim();
    const schemeMatch = /^(https?:\/\/)/i.exec(trimmed);
    if (!schemeMatch) {
        return null;
    }
    const rawScheme = schemeMatch[1];
    const scheme = rawScheme.toLowerCase();
    const after = trimmed.slice(rawScheme.length);
    const authMatch = /^([^/?#]*)/.exec(after);
    const authority = authMatch ? authMatch[1] : "";
    const rest = after.slice(authority.length);
    const host = canonicalAuthority(authority);
    if (host == null) {
        return null;
    }
    return {
        scheme,
        host,
        rest: rest === "" ? "/" : rest,
    };
};

// The canonical ASCII authority of `url`, left-elided at `max` (default `HOST_MAX = 64`).
hostDisplay.displayHost = function (url, max) {
    const parts = hostDisplay.parts(url);
    if (parts == null) {
        return "";
    }
    return hostDisplay.elideLeft(parts.host, max != null ? max : hostDisplay.HOST_MAX);
};

module.exports = hostDisplay;
