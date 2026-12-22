// Shared low-level helpers for guardrail scripts (plain ESM; runs on Bun or Node >= 18).
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { lstatSync, readdirSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";

const PLAIN_SEG = /^(?!\.\.?$)[A-Za-z0-9._-]+$/;
const STAR_EXT_RE = /^\*\.([A-Za-z0-9_]+)$/;
const DEEP_EXT_RE = /^(.+)\/\*\*\/\*\.([A-Za-z0-9_]+)$/;
const DIR_EXT_RE = /^(.+)\/\*\.([A-Za-z0-9_]+)$/;

const CANONICAL_SLICE_BY_KEY = new Map([
  ["", "all.nul"],
  ["apps/*.rs\0crates/*.rs\0features/*.rs", "rs.nul"],
  ["apps/desktop/src/*.rs", "desktop-src-rs.nul"],
  ["crates/session-view/src/*.rs", "session-view-rs.nul"],
  ["crates/session-view/src/*.rs\0crates/session-view/src/**/*.rs", "session-view-rs.nul"],
]);

let cachedFilesPath;
let cachedFiles;
let cachedSliceDir;
const cachedSlices = new Map();

function normalizeRoot(root) {
  const resolved = resolve(root);
  return process.platform === "win32" ? resolved.toLowerCase() : resolved;
}

function matchesCachedRoot(root) {
  const cachedRoot = process.env.OPENCODE_GUARDRAILS_ROOT;
  return Boolean(cachedRoot) && normalizeRoot(cachedRoot) === normalizeRoot(root);
}

function sliceNameFor(patterns) {
  const normalized = patterns[0] === "--" ? patterns.slice(1) : patterns;
  return CANONICAL_SLICE_BY_KEY.get(normalized.join("\0")) ?? null;
}

function readCachedSlice(root, sliceName) {
  if (!sliceName || !matchesCachedRoot(root)) return null;
  const sliceDir = process.env.OPENCODE_GUARDRAILS_SLICE_DIR;
  if (!sliceDir) return null;
  if (cachedSliceDir !== sliceDir) {
    cachedSliceDir = sliceDir;
    cachedSlices.clear();
  }
  const hit = cachedSlices.get(sliceName);
  if (hit !== undefined) return hit;
  try {
    const entries = readFileSync(join(sliceDir, sliceName), "utf8").split("\0").filter(Boolean);
    cachedSlices.set(sliceName, entries);
    return entries;
  } catch {
    return null;
  }
}

function readCachedFiles(root) {
  if (!matchesCachedRoot(root)) return null;
  const filesPath = process.env.OPENCODE_GUARDRAILS_FILES_PATH;
  if (!filesPath) return null;
  if (cachedFilesPath === filesPath && cachedFiles !== undefined) return cachedFiles;
  try {
    const entries = readFileSync(filesPath, "utf8").split("\0").filter(Boolean);
    cachedFilesPath = filesPath;
    cachedFiles = entries;
    return entries;
  } catch {
    return null;
  }
}

function hasSafeSegments(rel) {
  return rel.split("/").every((seg) => PLAIN_SEG.test(seg));
}

function compilePatterns(patterns) {
  const matchers = [];
  let afterSep = false;
  for (const pattern of patterns) {
    if (!afterSep && pattern === "--") {
      afterSep = true;
      continue;
    }
    if (pattern.startsWith("-")) return null;
    const starExt = STAR_EXT_RE.exec(pattern);
    if (starExt) {
      const suffix = `.${starExt[1]}`;
      matchers.push((file) => file.endsWith(suffix));
      continue;
    }
    const deepExt = DEEP_EXT_RE.exec(pattern);
    if (deepExt && hasSafeSegments(deepExt[1])) {
      const prefix = `${deepExt[1]}/`;
      const suffix = `.${deepExt[2]}`;
      // Default `git ls-files` wildmatch allows `*` to cross `/`, so
      // `dir/**/*.ext` requires at least one nested slash beneath `dir/`.
      matchers.push(
        (file) =>
          file.startsWith(prefix) &&
          file.endsWith(suffix) &&
          file.indexOf("/", prefix.length) !== -1,
      );
      continue;
    }
    const dirExt = DIR_EXT_RE.exec(pattern);
    if (dirExt && hasSafeSegments(dirExt[1])) {
      const prefix = `${dirExt[1]}/`;
      const suffix = `.${dirExt[2]}`;
      matchers.push((file) => file.startsWith(prefix) && file.endsWith(suffix));
      continue;
    }
    if (hasSafeSegments(pattern)) {
      const prefix = `${pattern}/`;
      matchers.push((file) => file === pattern || file.startsWith(prefix));
      continue;
    }
    return null;
  }
  return matchers;
}

export function gitLsFiles(root, ...patterns) {
  const slice = readCachedSlice(root, sliceNameFor(patterns));
  if (slice !== null) return slice.slice();
  const cached = readCachedFiles(root);
  if (cached !== null) {
    if (patterns.length === 0) return cached.slice();
    const matchers = compilePatterns(patterns);
    if (matchers !== null) {
      if (matchers.length === 0) return cached.slice();
      return cached.filter((file) => matchers.some((match) => match(file)));
    }
  }
  const args = ["ls-files", "-z", ...patterns];
  const out = execFileSync("git", args, {
    cwd: root,
    maxBuffer: 32 * 1024 * 1024,
  }).toString("utf8");
  return out.split("\0").filter(Boolean);
}

// Repo-root prefix for `root` (empty at repo root; e.g. `packages/desktop/` when nested in a
// monorepo) so GitHub Actions `::error`/`::warning` file annotations resolve to the right PR path.
export function gitPrefix(root) {
  if (matchesCachedRoot(root)) {
    const cached = process.env.OPENCODE_GUARDRAILS_GIT_PREFIX;
    if (cached !== undefined) return cached;
  }
  try {
    return execFileSync("git", ["rev-parse", "--show-prefix"], { cwd: root })
      .toString("utf8")
      .trim();
  } catch {
    return "";
  }
}

function collectRegularFiles(root, rel, out) {
  const full = join(root, rel);
  let st;
  try {
    st = lstatSync(full);
  } catch (err) {
    return err?.code === "ENOENT";
  }
  if (st.isDirectory()) {
    for (const entry of readdirSync(full, { withFileTypes: true })) {
      if (!collectRegularFiles(root, `${rel}/${entry.name}`, out)) return false;
    }
    return true;
  }
  if (!st.isFile()) return false;
  out.push(rel);
  return true;
}

// Canonical SHA-256 over sorted relative paths (path + NUL + byte length + NUL + raw bytes).
// Missing entries are omitted so creation/deletion changes the digest; non-regular files or
// I/O errors return null so callers fall back to the authoritative check.
export function hashPathsSha256(root, relPaths) {
  try {
    const files = [];
    for (const rel of relPaths) {
      if (!collectRegularFiles(root, rel, files)) return null;
    }
    files.sort((a, b) => Buffer.compare(Buffer.from(a, "utf8"), Buffer.from(b, "utf8")));
    const hash = createHash("sha256");
    for (const rel of files) {
      const data = readFileSync(join(root, rel));
      hash.update(rel, "utf8");
      hash.update("\0");
      hash.update(String(data.length), "utf8");
      hash.update("\0");
      hash.update(data);
    }
    return hash.digest("hex");
  } catch {
    return null;
  }
}

export function countLines(text) {
  if (text.length === 0) return 0;
  const parts = text.split(/\r?\n/);
  return parts[parts.length - 1] === "" ? parts.length - 1 : parts.length;
}

const CH_LF = 10;
const CH_QUOTE = 34; // "
const CH_HASH = 35; // #
const CH_APOS = 39; // '
const CH_STAR = 42; // *
const CH_SLASH = 47; // /
const CH_BACKSLASH = 92; // \
const CH_UNDERSCORE = 95; // _
const CH_B = 98; // b
const CH_C = 99; // c
const CH_R = 114; // r

function isIdentCode(code) {
  return (
    (code >= 65 && code <= 90) ||
    (code >= 97 && code <= 122) ||
    (code >= 48 && code <= 57) ||
    code === CH_UNDERSCORE
  );
}

function skipQuoted(src, i, n) {
  while (i < n) {
    const ch = src.charCodeAt(i);
    if (ch === CH_QUOTE) return i + 1;
    i += ch === CH_BACKSLASH ? 2 : 1;
  }
  return i;
}

function blankQuoted(src, i, n, out) {
  out.push('"');
  let spaces = 0;
  while (i < n) {
    const ch = src.charCodeAt(i);
    if (ch === CH_QUOTE) {
      i++;
      break;
    }
    if (ch === CH_BACKSLASH) {
      if (i + 1 < n && src.charCodeAt(i + 1) === CH_LF) {
        out.push(spaces > 0 ? `${" ".repeat(spaces)}\n` : "\n");
        spaces = 0;
      } else {
        spaces += 2;
      }
      i += 2;
    } else if (ch === CH_LF) {
      out.push(spaces > 0 ? `${" ".repeat(spaces)}\n` : "\n");
      spaces = 0;
      i++;
    } else {
      spaces++;
      i++;
    }
  }
  out.push(spaces > 0 ? `${" ".repeat(spaces)}"` : '"');
  return i;
}

// Strips Rust line (`//`) and nested block comments while preserving newlines and
// respecting string literals, raw strings (`r#"..."#`), byte strings, and char literals.
// When `blankStrings` is true, string/char literal bodies are replaced with spaces
// (preserving newlines) so text inside strings cannot trigger syntax regexes.
export function stripRust(src, { blankStrings = false } = {}) {
  const n = src.length;
  const out = [];
  let copyFrom = 0;
  let i = 0;

  while (i < n) {
    const c = src.charCodeAt(i);

    if (c === CH_SLASH) {
      const next = i + 1 < n ? src.charCodeAt(i + 1) : -1;
      // Line comment
      if (next === CH_SLASH) {
        if (copyFrom < i) out.push(src.slice(copyFrom, i));
        const nl = src.indexOf("\n", i + 2);
        i = nl === -1 ? n : nl;
        copyFrom = i;
        continue;
      }
      // Nested block comment
      if (next === CH_STAR) {
        if (copyFrom < i) out.push(src.slice(copyFrom, i));
        let depth = 1;
        let newlines = 0;
        i += 2;
        while (i < n && depth > 0) {
          const ch = src.charCodeAt(i);
          if (ch === CH_SLASH && i + 1 < n && src.charCodeAt(i + 1) === CH_STAR) {
            depth++;
            i += 2;
          } else if (ch === CH_STAR && i + 1 < n && src.charCodeAt(i + 1) === CH_SLASH) {
            depth--;
            i += 2;
          } else {
            if (ch === CH_LF) newlines++;
            i++;
          }
        }
        out.push(newlines > 0 ? `${"\n".repeat(newlines)} ` : " ");
        copyFrom = i;
        continue;
      }
      i++;
      continue;
    }

    // Raw string literal (`r"..."`, `r#"..."#`, `br"..."`, `cr"..."`) and prefixed string (`b"..."`, `c"..."`)
    if (c === CH_R || c === CH_B || c === CH_C) {
      if (i === 0 || !isIdentCode(src.charCodeAt(i - 1))) {
        const next = i + 1 < n ? src.charCodeAt(i + 1) : -1;
        if (c === CH_R || next === CH_R) {
          let j = c === CH_R ? i + 1 : i + 2;
          let hashes = 0;
          while (j < n && src.charCodeAt(j) === CH_HASH) {
            hashes++;
            j++;
          }
          if (j < n && src.charCodeAt(j) === CH_QUOTE) {
            const close = hashes === 0 ? '"' : `"${"#".repeat(hashes)}`;
            const bodyStart = j + 1;
            const end = src.indexOf(close, bodyStart);
            const bodyEnd = end === -1 ? n : end;
            const stop = end === -1 ? n : end + close.length;
            if (blankStrings) {
              if (copyFrom < i) out.push(src.slice(copyFrom, i));
              out.push('"');
              let pos = bodyStart;
              while (pos < bodyEnd) {
                const nl = src.indexOf("\n", pos);
                if (nl === -1 || nl >= bodyEnd) {
                  out.push(" ".repeat(bodyEnd - pos));
                  break;
                }
                out.push(nl > pos ? `${" ".repeat(nl - pos)}\n` : "\n");
                pos = nl + 1;
              }
              out.push('"');
              copyFrom = stop;
            }
            i = stop;
            continue;
          }
        } else if (next === CH_QUOTE) {
          if (blankStrings) {
            if (copyFrom < i) out.push(src.slice(copyFrom, i));
            i = blankQuoted(src, i + 2, n, out);
            copyFrom = i;
          } else {
            i = skipQuoted(src, i + 2, n);
          }
          continue;
        }
      }
      i++;
      continue;
    }

    // Normal string literal
    if (c === CH_QUOTE) {
      if (blankStrings) {
        if (copyFrom < i) out.push(src.slice(copyFrom, i));
        i = blankQuoted(src, i + 1, n, out);
        copyFrom = i;
      } else {
        i = skipQuoted(src, i + 1, n);
      }
      continue;
    }

    // Char literal (distinguish from lifetime like `'a` or `'static`)
    if (c === CH_APOS) {
      const next = i + 1 < n ? src.charCodeAt(i + 1) : -1;
      if (next === CH_BACKSLASH) {
        let j = i + 2;
        while (j < n) {
          const ch = src.charCodeAt(j);
          if (ch === CH_APOS || ch === CH_LF) break;
          j++;
        }
        if (j < n && src.charCodeAt(j) === CH_APOS) {
          if (blankStrings) {
            if (copyFrom < i) out.push(src.slice(copyFrom, i));
            out.push("' '");
            copyFrom = j + 1;
          }
          i = j + 1;
          continue;
        }
      } else if (i + 2 < n && src.charCodeAt(i + 2) === CH_APOS && next !== CH_LF) {
        if (blankStrings) {
          if (copyFrom < i) out.push(src.slice(copyFrom, i));
          out.push("' '");
          copyFrom = i + 3;
        }
        i += 3;
        continue;
      }
    }

    i++;
  }

  if (copyFrom === 0) return src;
  if (copyFrom < n) out.push(src.slice(copyFrom));
  return out.join("");
}

/**
 * Extracts all named brace structs `{ ... }` from comment-stripped Rust source.
 * Returns Map<structName, bodyText>.
 */
export function extractBraceStructs(cleanSrc) {
  const result = new Map();
  const re = /\b(?:pub(?:\([^)]*\))?\s+)?struct\s+([A-Za-z_][A-Za-z0-9_]*)\s*(?:<[^>]*>)?\s*(?:where[^{;]*)?\{/g;
  let m;
  while ((m = re.exec(cleanSrc)) !== null) {
    const name = m[1];
    const open = m.index + m[0].length - 1;
    let depth = 1;
    let i = open + 1;
    while (i < cleanSrc.length && depth > 0) {
      if (cleanSrc[i] === "{") depth++;
      else if (cleanSrc[i] === "}") depth--;
      i++;
    }
    if (depth === 0) {
      result.set(name, cleanSrc.slice(open + 1, i - 1));
    }
  }
  return result;
}

/**
 * Parses top-level fields from a comment-stripped Rust struct `{ ... }` body.
 * Handles attributes (`#[...]`) and multiline generic types.
 */
export function parseStructFields(body) {
  const chunks = [];
  let cur = "";
  let dp = 0, db = 0, dk = 0, da = 0;

  for (let i = 0; i < body.length; i++) {
    const c = body[i];
    if (c === "(") dp++;
    else if (c === ")") dp--;
    else if (c === "{") db++;
    else if (c === "}") db--;
    else if (c === "[") dk++;
    else if (c === "]") dk--;
    else if (c === "<") da++;
    else if (c === ">" && body[i - 1] !== "-" && body[i - 1] !== "=") da = Math.max(0, da - 1);

    if (c === "," && dp === 0 && db === 0 && dk === 0 && da === 0) {
      chunks.push(cur);
      cur = "";
      continue;
    }
    cur += c;
  }
  if (cur.trim()) chunks.push(cur);

  const fields = [];
  for (let chunk of chunks) {
    // Strip leading `#[...]` attributes (handling balanced `[ ... ]`)
    chunk = chunk.trim();
    while (chunk.startsWith("#[")) {
      let depth = 0;
      let j = 1;
      for (; j < chunk.length; j++) {
        if (chunk[j] === "[") depth++;
        else if (chunk[j] === "]" && --depth === 0) break;
      }
      chunk = chunk.slice(j + 1).trim();
    }
    const fm = chunk.match(/^(?:pub(?:\([^)]*\))?\s+)?(?:r#)?([a-z_][a-z0-9_]*)\s*:\s*([\s\S]+)$/);
    if (fm) {
      fields.push({ name: fm[1], ty: fm[2].replace(/\s+/g, " ").trim() });
    }
  }
  return fields;
}

/**
 * Extracts balanced content inside `(...)`, `[...]`, or `{...}` starting at `openIdx`.
 */
export function extractBalanced(src, openIdx, openChar, closeChar) {
  let depth = 1;
  let i = openIdx + 1;
  while (i < src.length && depth > 0) {
    if (src[i] === '"') {
      i++;
      while (i < src.length && src[i] !== '"') {
        if (src[i] === "\\") i += 2;
        else i++;
      }
      i++;
      continue;
    }
    if (src[i] === openChar) depth++;
    else if (src[i] === closeChar) depth--;
    i++;
  }
  if (depth !== 0) return null;
  return { content: src.slice(openIdx + 1, i - 1), endIdx: i };
}

/**
 * Splits a comma-separated argument list at top-level depth.
 */
export function splitTopLevel(str) {
  const parts = [];
  let cur = "";
  let dp = 0, db = 0, dk = 0;
  for (let i = 0; i < str.length; i++) {
    const c = str[i];
    if (c === '"') {
      cur += c;
      i++;
      while (i < str.length && str[i] !== '"') {
        if (str[i] === "\\") {
          cur += str[i] + (str[i + 1] ?? "");
          i += 2;
        } else {
          cur += str[i];
          i++;
        }
      }
      if (i < str.length) cur += str[i];
      continue;
    }
    if (c === "(") dp++;
    else if (c === ")") dp--;
    else if (c === "{") db++;
    else if (c === "}") db--;
    else if (c === "[") dk++;
    else if (c === "]") dk--;
    if (c === "," && dp === 0 && db === 0 && dk === 0) {
      parts.push(cur.trim());
      cur = "";
      continue;
    }
    cur += c;
  }
  if (cur.trim()) parts.push(cur.trim());
  return parts;
}
