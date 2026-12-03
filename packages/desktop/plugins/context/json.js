// JSON as the server wrote it: an object's member and an array's items as their own text, and
// `JSON.stringify(value, null, 2)`'s layout, both keeping the server's key order (a decoded object
// would lose it).

const json = {};

const QUOTE = 34; // '"'
const BACKSLASH = 92; // '\'
const OPEN_OBJECT = 123; // '{'
const CLOSE_OBJECT = 125; // '}'
const OPEN_ARRAY = 91; // '['
const CLOSE_ARRAY = 93; // ']'
const COMMA = 44; // ','
const COLON = 58; // ':'

function isSpace(b) {
    return b === 32 || b === 9 || b === 10 || b === 13;
}

function skipSpace(s, i) {
    const n = s.length;
    while (i < n && isSpace(s.charCodeAt(i))) {
        i += 1;
    }
    return i;
}

// The index after the string that opens at `i`.
function stringEnd(s, i) {
    i += 1;
    const n = s.length;
    while (i < n) {
        const b = s.charCodeAt(i);
        if (b === BACKSLASH) {
            i += 2;
        } else if (b === QUOTE) {
            return i + 1;
        } else {
            i += 1;
        }
    }
    return i;
}

// The index after the value that starts at `i` (after any space).
function valueEnd(s, i) {
    i = skipSpace(s, i);
    const n = s.length;
    if (i >= n) {
        return i;
    }
    const b = s.charCodeAt(i);
    if (b === QUOTE) {
        return stringEnd(s, i);
    }
    if (b === OPEN_OBJECT || b === OPEN_ARRAY) {
        let depth = 0;
        while (i < n) {
            const c = s.charCodeAt(i);
            if (c === QUOTE) {
                i = stringEnd(s, i);
                continue;
            } else if (c === OPEN_OBJECT || c === OPEN_ARRAY) {
                depth += 1;
            } else if (c === CLOSE_OBJECT || c === CLOSE_ARRAY) {
                depth -= 1;
                if (depth === 0) {
                    return i + 1;
                }
            }
            i += 1;
        }
        return i;
    }
    while (i < n) {
        const c = s.charCodeAt(i);
        if (c === COMMA || c === CLOSE_OBJECT || c === CLOSE_ARRAY || isSpace(c)) {
            break;
        }
        i += 1;
    }
    return i;
}

// The text of member `key` of the object `obj`.
json.member = function (obj, key) {
    let i = skipSpace(obj, 0);
    if (obj.charCodeAt(i) !== OPEN_OBJECT) {
        return null;
    }
    i += 1;
    const n = obj.length;
    while (i < n) {
        i = skipSpace(obj, i);
        if (obj.charCodeAt(i) !== QUOTE) {
            return null;
        }
        const stop = stringEnd(obj, i);
        const name = obj.slice(i + 1, stop - 1);
        i = skipSpace(obj, stop);
        if (obj.charCodeAt(i) !== COLON) {
            return null;
        }
        const start = skipSpace(obj, i + 1);
        const finish = valueEnd(obj, start);
        if (name === key) {
            return obj.slice(start, finish);
        }
        i = skipSpace(obj, finish);
        if (obj.charCodeAt(i) !== COMMA) {
            return null;
        }
        i += 1;
    }
    return null;
};

// The text of each item of the array `arr`.
json.items = function (arr) {
    const out = [];
    let i = skipSpace(arr, 0);
    if (arr.charCodeAt(i) !== OPEN_ARRAY) {
        return out;
    }
    i = skipSpace(arr, i + 1);
    if (arr.charCodeAt(i) === CLOSE_ARRAY) {
        return out;
    }
    const n = arr.length;
    while (i < n) {
        const start = skipSpace(arr, i);
        const finish = valueEnd(arr, start);
        out.push(arr.slice(start, finish));
        i = skipSpace(arr, finish);
        if (arr.charCodeAt(i) !== COMMA) {
            break;
        }
        i += 1;
    }
    return out;
};

const INDENTS = ["\n"];

function indent(depth) {
    let s = INDENTS[depth];
    if (s == null) {
        s = "\n" + "  ".repeat(depth);
        INDENTS[depth] = s;
    }
    return s;
}

// `JSON.stringify(JSON.parse(raw), null, 2)`'s layout, in the order `raw` has.
json.pretty = function (raw) {
    const out = [];
    let depth = 0;
    let i = 0;
    const n = raw.length;
    function newline() {
        out.push(indent(depth));
    }
    while (i < n) {
        const c = raw.charCodeAt(i);
        if (c === QUOTE) {
            const stop = stringEnd(raw, i);
            out.push(raw.slice(i, stop));
            i = stop;
            continue;
        } else if (c === OPEN_OBJECT || c === OPEN_ARRAY) {
            const close = c === OPEN_OBJECT ? CLOSE_OBJECT : CLOSE_ARRAY;
            const nextAt = skipSpace(raw, i + 1);
            if (raw.charCodeAt(nextAt) === close) {
                out.push(String.fromCharCode(c, close));
                i = nextAt + 1;
                continue;
            }
            out.push(String.fromCharCode(c));
            depth += 1;
            newline();
        } else if (c === CLOSE_OBJECT || c === CLOSE_ARRAY) {
            depth = Math.max(depth - 1, 0);
            newline();
            out.push(String.fromCharCode(c));
        } else if (c === COMMA) {
            out.push(",");
            newline();
        } else if (c === COLON) {
            out.push(": ");
        } else if (!isSpace(c)) {
            const stop = valueEnd(raw, i);
            out.push(raw.slice(i, stop));
            i = stop;
            continue;
        }
        i += 1;
    }
    return out.join("");
};

const ESCAPES = Object.freeze({
    '"': '"',
    "\\": "\\",
    "/": "/",
    b: "\b",
    f: "\f",
    n: "\n",
    r: "\r",
    t: "\t",
});

// The string a JSON string literal (`raw`, quotes included) holds; null for anything else.
json.string = function (raw) {
    if (raw == null || raw.charCodeAt(0) !== QUOTE) {
        return null;
    }
    try {
        const parsed = JSON.parse(raw);
        if (typeof parsed === "string") {
            return parsed;
        }
    } catch {
        // Fall back to lenient manual unescaping below.
    }
    const body = raw.slice(1, -1);
    if (!body.includes("\\")) {
        return body;
    }
    const out = [];
    let i = 0;
    const n = body.length;
    while (i < n) {
        const at = body.indexOf("\\", i);
        if (at === -1) {
            out.push(body.slice(i));
            break;
        }
        out.push(body.slice(i, at));
        const c = body.charAt(at + 1);
        if (c === "u") {
            let code = parseInt(body.slice(at + 2, at + 6), 16);
            if (Number.isNaN(code)) code = 0xfffd;
            i = at + 6;
            // A surrogate pair is one character.
            if (code >= 0xd800 && code <= 0xdbff && body.slice(i, i + 2) === "\\u") {
                const low = parseInt(body.slice(i + 2, i + 6), 16);
                if (!Number.isNaN(low) && low >= 0xdc00 && low <= 0xdfff) {
                    code = 0x10000 + (code - 0xd800) * 0x400 + (low - 0xdc00);
                    i += 6;
                }
            }
            out.push(String.fromCodePoint(code));
        } else {
            out.push(ESCAPES[c] ?? c);
            i = at + 2;
        }
    }
    return out.join("");
};

module.exports = json;
