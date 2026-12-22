// Shared low-level helpers for guardrail scripts (plain ESM; runs on Bun or Node >= 18).
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { lstatSync, readdirSync, readFileSync, realpathSync } from "node:fs";
import { join, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";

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
  const worktree = patterns[0] === "--cached" && patterns[1] === "--others" && patterns[2] === "--exclude-standard";
  const cached = worktree ? readCachedSlice(root, "worktree.nul") : readCachedFiles(root);
  if (cached !== null) {
    const rest = worktree ? patterns.slice(3) : patterns;
    if (rest.length === 0) return cached.slice();
    const matchers = compilePatterns(rest);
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

const cmpUtf8 = (a, b) => Buffer.compare(Buffer.from(a, "utf8"), Buffer.from(b, "utf8"));
const PROFILE_HDR = "profile\\.[A-Za-z0-9_-]+(?:\\.build-override|\\.package\\.(?:[A-Za-z0-9_-]+|\"\\*\"))?";
const WS_SAFE_HDR_RE = new RegExp(`^(?:workspace(?:\\.lints\\.[A-Za-z0-9_-]+|\\.lints|\\.metadata(?:\\.[A-Za-z0-9_-]+)*)?|${PROFILE_HDR})$`);
const PATCH_HDR_RE = /^patch\.(?:[A-Za-z0-9_-]+|"[^"\\\s]+"|'[^'\s]+')$/;
const TGT_PFX = "(?:target\\.(?:[A-Za-z0-9_-]+|'[^'\\r\\n]+'|\"[^\"\\\\\\r\\n]+\")\\.)?";
const DEP_SEC_RE = new RegExp(`^${TGT_PFX}(?:build-)?dependencies(?:\\.([A-Za-z0-9_-]+))?$`);
const PKG_SAFE_HDR_RE = new RegExp(`^(?:package(?:\\.metadata(?:\\.[A-Za-z0-9_-]+)*)?|lib|features|badges|lints(?:\\.[A-Za-z0-9_-]+)?|${PROFILE_HDR}|${TGT_PFX}dev-dependencies(?:\\.[A-Za-z0-9_-]+)?)$`);
const BARE_KV_RE = /^([A-Za-z0-9_-]+)\s*=\s*(.+)$/;
const UNSAFE_PATCH_DEP_KEY = /^(?:path|git|workspace|package)$/;
const linesOf = (text) => text.replace(/^\uFEFF/, "").split(/\r?\n/);

function checkCanonicalPath(root, realRoot, rel) {
  const parts = rel.split("/");
  for (let i = 1; i < parts.length; i++) {
    try { if (lstatSync(join(root, ...parts.slice(0, i))).isSymbolicLink()) return null; }
    catch (err) { return err?.code === "ENOENT" ? "missing" : null; }
  }
  const full = join(root, rel), expected = resolve(realRoot, rel);
  let st;
  try { st = lstatSync(full); } catch (err) { return err?.code === "ENOENT" ? "missing" : null; }
  const inside = expected === realRoot || expected.startsWith(realRoot.endsWith(sep) ? realRoot : `${realRoot}${sep}`);
  if (!inside || st.isSymbolicLink() || normalizeRoot(realpathSync(full)) !== normalizeRoot(expected)) return null;
  return { full, st };
}

export function readRegularText(root, rel, realRoot) {
  try {
    const res = checkCanonicalPath(root, realRoot ?? realpathSync(root), rel);
    return res && res !== "missing" && res.st.isFile() ? readFileSync(res.full, "utf8") : null;
  } catch { return null; }
}

function collectRegularFiles(root, realRoot, rel, out) {
  const res = checkCanonicalPath(root, realRoot, rel);
  if (!res) return false;
  if (res === "missing") return true;
  if (res.st.isDirectory()) return readdirSync(res.full, { withFileTypes: true }).every((e) => !e.isSymbolicLink() && collectRegularFiles(root, realRoot, `${rel}/${e.name}`, out));
  return res.st.isFile() ? (out.push(rel), true) : false;
}

// Canonical SHA-256 over sorted relative paths (path + NUL + byte length + NUL + raw bytes).
// Rejects leaf and intermediate directory symlinks; returns null on any symlink or I/O error.
export function hashPathsSha256(root, relPaths, extra = []) {
  try {
    const realRoot = realpathSync(root);
    const files = [];
    for (const rel of relPaths) if (!collectRegularFiles(root, realRoot, rel, files)) return null;
    files.sort(cmpUtf8);
    const hash = createHash("sha256");
    for (const rel of files) { const d = readFileSync(join(root, rel)); hash.update(`${rel}\0${d.length}\0`, "utf8").update(d); }
    for (const [label, val] of extra) { const b = Buffer.from(val, "utf8"); hash.update(`\0${label}\0${b.length}\0`, "utf8").update(b); }
    return hash.digest("hex");
  } catch { return null; }
}

export const lockKey = (name, version, source) => `${name}\0${version}\0${source === null ? "" : `s:${source}`}`;

function unquoteToml(raw) {
  const s = raw.trim();
  if (s.startsWith("'") && s.endsWith("'") && s.length >= 2 && !s.slice(1, -1).includes("'")) return s.slice(1, -1);
  if (s.startsWith('"') && s.endsWith('"') && s.length >= 2) {
    try { return JSON.parse(s); } catch { return null; }
  }
  return null;
}

function stripTomlComment(line) {
  let quote = "";
  for (let i = 0; i < line.length; i++) {
    const ch = line[i];
    if (quote) { if (quote === '"' && ch === "\\") i++; else if (ch === quote) quote = ""; }
    else if (ch === '"' || ch === "'") { if (line[i + 1] === ch && line[i + 2] === ch) return null; quote = ch; }
    else if (ch === "#") return line.slice(0, i).trim();
  }
  return quote ? null : line.trim();
}

function parseInlineTable(raw) {
  const s = raw.trim();
  if (!s.startsWith("{") || !s.endsWith("}")) return null;
  const inner = s.slice(1, -1).trim(), map = new Map();
  if (!inner) return map;
  let start = 0, dp = 0, db = 0, quote = "";
  const push = (seg) => { const m = BARE_KV_RE.exec(seg.trim()); return m && !map.has(m[1]) ? (map.set(m[1], m[2].trim()), true) : false; };
  for (let i = 0; i < inner.length; i++) {
    const ch = inner[i];
    if (quote) { if (quote === '"' && ch === "\\") i++; else if (ch === quote) quote = ""; }
    else if (ch === '"' || ch === "'") quote = ch;
    else if (ch === "{") dp++; else if (ch === "}" && --dp < 0) return null;
    else if (ch === "[") db++; else if (ch === "]" && --db < 0) return null;
    else if (ch === "," && !dp && !db) { if (!push(inner.slice(start, i))) return null; start = i + 1; }
  }
  return quote || dp || db || !push(inner.slice(start)) ? null : map;
}

function parseTomlStringArray(raw, nonEmpty = false) {
  const s = raw.trim();
  if (!s.startsWith("[") || !s.endsWith("]")) return null;
  const inner = s.slice(1, -1).trim(), out = [];
  let i = 0, needComma = false;
  while (i < inner.length) {
    while (i < inner.length && /\s/.test(inner[i])) i++;
    if (i >= inner.length) break;
    if (needComma) { if (inner[i++] !== ",") return null; needComma = false; continue; }
    const q = inner[i]; if (q !== '"' && q !== "'") return null;
    let j = i + 1;
    while (j < inner.length && inner[j] !== q) j += q === '"' && inner[j] === "\\" ? 2 : 1;
    const val = j < inner.length ? unquoteToml(inner.slice(i, j + 1)) : null;
    if (val === null || (nonEmpty && !val)) return null;
    out.push(val); i = j + 1; needComma = true;
  }
  return out;
}

// Strict Cargo.lock parser keyed by (name, version, source); returns null on duplicates/errors.
export function parseCargoLock(text) {
  const byKey = new Map(), byName = new Map(), byNameVer = new Map();
  let cur = null, inDeps = false, depsEnd = false, sawVer = false;
  const add = (m, k, v) => { const l = m.get(k); if (l) l.push(v); else m.set(k, [v]); };
  const commit = () => {
    if (!cur) return true;
    if (!cur.name || !cur.version) return false;
    cur.key = lockKey(cur.name, cur.version, cur.source);
    if (byKey.has(cur.key)) return false;
    byKey.set(cur.key, cur); add(byName, cur.name, cur); add(byNameVer, `${cur.name}\0${cur.version}`, cur);
    cur = null; return true;
  };
  for (const raw of linesOf(text)) {
    const line = stripTomlComment(raw); if (line === null) return null; if (!line) continue;
    if (inDeps) {
      if (line === "]") { inDeps = false; depsEnd = false; continue; }
      if (depsEnd) return null;
      const comma = line.endsWith(","), item = unquoteToml(comma ? line.slice(0, -1) : line);
      if (!item) return null;
      cur.dependencies.push(item); depsEnd = !comma; continue;
    }
    if (line === "[[package]]") { if (!commit()) return null; cur = { name: null, version: null, source: null, checksum: null, dependencies: [], hasDeps: false }; continue; }
    if (line.startsWith("[")) return null;
    if (!cur) { if (/^version\s*=\s*[1-4]$/.test(line) && !sawVer) { sawVer = true; continue; } return null; }
    const m = /^(name|version|source|checksum|dependencies)\s*=\s*(.+)$/.exec(line); if (!m) return null;
    const [, k, v] = m;
    if (k === "dependencies") {
      if (cur.hasDeps || !v.startsWith("[")) return null;
      cur.hasDeps = true;
      if (v === "[") { inDeps = true; depsEnd = false; continue; }
      const arr = parseTomlStringArray(v, true); if (!arr) return null;
      cur.dependencies.push(...arr);
    } else { const val = cur[k] === null ? unquoteToml(v) : null; if (val === null) return null; cur[k] = val; }
  }
  return !inDeps && commit() && byKey.size > 0 ? { byKey, byName, byNameVer } : null;
}

// Resolves a Cargo.lock dependency string uniquely, preserving optional source qualifiers.
export function resolveLockRef(lock, ref) {
  const m = /^([^\s()]+)(?:\s+([^\s()]+))?(?:\s+\(([^()]+)\))?$/.exec(ref);
  if (!m) return null;
  const [, name, version, source] = m;
  if (version && source) return lock.byKey.get(lockKey(name, version, source)) ?? null;
  if (version) { const c = lock.byNameVer.get(`${name}\0${version}`); return c?.length === 1 ? c[0] : null; }
  const c = source ? (lock.byName.get(name) ?? []).filter((p) => p.source === source) : lock.byName.get(name); return c?.length === 1 ? c[0] : null;
}

export function parseWorkspaceCargoToml(text) {
  const wsPackage = [], wsDeps = new Map(), patches = [], patchKeys = new Set();
  let sec = "", hasReplace = false, sawPkg = false, sawDeps = false;
  for (const raw of linesOf(text)) {
    const line = stripTomlComment(raw);
    if (line === null) return null;
    if (!line) continue;
    if (line.startsWith("[")) {
      const hm = /^\[([^\[\]]+)\]$/.exec(line);
      if (!hm) return null;
      sec = hm[1];
      if (sec === "workspace.package") { if (sawPkg) return null; sawPkg = true; }
      else if (sec === "workspace.dependencies") { if (sawDeps) return null; sawDeps = true; }
      else if (sec === "replace" || sec.startsWith("replace.")) hasReplace = true;
      else if (!WS_SAFE_HDR_RE.test(sec) && !PATCH_HDR_RE.test(sec)) return null;
      continue;
    }
    if (!sec || (sec === "workspace" && /^["']?(?:package|dependencies)["']?\s*[.=]/.test(line))) return null;
    if (sec === "workspace.package") { wsPackage.push(line); continue; }
    if (sec === "workspace.dependencies" || sec.startsWith("patch.")) {
      const kv = BARE_KV_RE.exec(line);
      if (!kv) return null;
      const [, key, rhs] = kv;
      const tbl = rhs.startsWith("{") ? parseInlineTable(rhs) : null;
      if ((rhs.startsWith("{") && !tbl) || (!tbl && unquoteToml(rhs) === null)) return null;
      const pkgName = tbl?.has("package") ? unquoteToml(tbl.get("package")) : key;
      if (!pkgName) return null;
      if (sec === "workspace.dependencies") { if (wsDeps.has(key)) return null; wsDeps.set(key, { key, pkgName, raw: line }); }
      else {
        const pk = `${sec}\0${key}`, pVal = tbl?.has("path") ? unquoteToml(tbl.get("path")) : null;
        if (!tbl || patchKeys.has(pk)) return null;
        patchKeys.add(pk);
        patches.push({ header: sec, key, pkgName, path: pVal, pathOnly: tbl.size === 1 && pVal !== null });
      }
    }
  }
  return { wsPackage, wsDeps, patches, hasReplace };
}

// Verifies a `[patch.*]` entry is a simple local path patch already locked with `source = null`.
export function isSafeLocalPatch(root, patch, lock, wsByName, wsByDir, forbidRe, wsFeatures = []) {
  if (!patch.pathOnly || patch.key !== patch.pkgName || wsByName.has(patch.key) || forbidRe.test(patch.key)) return false;
  const relDir = patch.path.replace(/\\/g, "/").replace(/\/+$/, "");
  if (!relDir || relDir.startsWith("/") || relDir.split("/").includes("..")) return false;
  let realRoot; try { realRoot = realpathSync(root); } catch { return false; }
  const dirRes = checkCanonicalPath(root, realRoot, relDir), cands = lock.byName.get(patch.pkgName);
  if (!dirRes || dirRes === "missing" || !dirRes.st.isDirectory() || wsByDir.has(normalizeRoot(dirRes.full)) || cands?.length !== 1 || cands[0].source !== null) return false;
  const lockEntry = cands[0], lockDeps = new Set(lockEntry.dependencies.map((d) => d.split(" ")[0]));
  const manifest = readRegularText(root, `${relDir}/Cargo.toml`, realRoot); if (manifest === null) return false;
  let sec = null, pkgName = null, pkgVer = null, subDep = null, subOpt = false, sawPkg = false, sawFeat = false;
  const features = new Map(), optDeps = new Set(), optMissing = new Set(), depHidden = new Set();
  const recordDep = (name, opt) => { if (opt) optDeps.add(name); return lockDeps.has(name) ? true : (opt ? (optMissing.add(name), true) : false); };
  const flush = () => { const ok = !subDep || recordDep(subDep, subOpt); subDep = null; subOpt = false; return ok; };
  for (const raw of linesOf(manifest)) {
    const line = stripTomlComment(raw); if (line === null) return false; if (!line) continue;
    if (line.startsWith("[")) {
      if (!flush()) return false;
      if (/^\[\[(?:bin|example|test|bench)\]\]$/.test(line)) { sec = ""; continue; }
      const hm = /^\[([^\[\]]+)\]$/.exec(line); if (!hm) return false;
      sec = hm[1]; const dm = DEP_SEC_RE.exec(sec);
      if (!dm && !PKG_SAFE_HDR_RE.test(sec)) return false;
      if (sec === "package") { if (sawPkg) return false; sawPkg = true; }
      else if (sec === "features") { if (sawFeat) return false; sawFeat = true; }
      if (dm?.[1]) { if (wsByName.has(dm[1]) || forbidRe.test(dm[1])) return false; subDep = dm[1]; }
      continue;
    }
    if (sec === null) return false;
    if (sec === "package") { const kv = BARE_KV_RE.exec(line); if (kv?.[1] === "name") pkgName = unquoteToml(kv[2]); else if (kv?.[1] === "version") pkgVer = unquoteToml(kv[2]); }
    else if (sec === "features") { const kv = BARE_KV_RE.exec(line), arr = kv ? parseTomlStringArray(kv[2], true) : null; if (!arr || features.has(kv[1])) return false; features.set(kv[1], arr); for (const it of arr) if (it.startsWith("dep:")) depHidden.add(it.slice(4)); }
    else if (subDep) { const kv = BARE_KV_RE.exec(line); if (!kv || UNSAFE_PATCH_DEP_KEY.test(kv[1])) return false; if (kv[1] === "optional" && kv[2].trim() === "true") subOpt = true; }
    else if (DEP_SEC_RE.test(sec)) {
      const kv = BARE_KV_RE.exec(line); if (!kv || wsByName.has(kv[1]) || forbidRe.test(kv[1])) return false;
      const tbl = kv[2].startsWith("{") ? parseInlineTable(kv[2]) : null;
      if ((kv[2].startsWith("{") && !tbl) || (tbl && [...tbl.keys()].some((k) => UNSAFE_PATCH_DEP_KEY.test(k)))) return false;
      if (!recordDep(kv[1], tbl?.get("optional") === "true")) return false;
    }
  }
  if (!flush() || pkgName !== lockEntry.name || pkgVer !== lockEntry.version) return false;
  const enabled = new Set(features.has("default") ? ["default"] : []);
  const isImplicitFeat = (f) => optDeps.has(f) && !depHidden.has(f) && lockDeps.has(f);
  for (const f of wsFeatures) { if (!features.has(f) && !isImplicitFeat(f)) return false; enabled.add(f); }
  for (let i = 0, q = [...enabled]; i < q.length; i++) for (const item of features.get(q[i]) ?? []) {
    const target = item.replace(/^dep:/, "").split("/")[0].replace(/\?$/, "");
    if (optMissing.has(target) || (item.startsWith("dep:") && !optDeps.has(target))) return false;
    if (!item.includes("/") && !item.startsWith("dep:")) { if (!features.has(target) && !isImplicitFeat(target)) return false; if (!enabled.has(target)) { enabled.add(target); q.push(target); } }
  }
  return true;
}

// Plugin-spec SHA-256 over direct files plus its sorted Cargo.lock transitive closure,
// [workspace.package], and matched [workspace.dependencies] (failing closed to null).
export function hashPluginSpecDigest(root, crateName, relPaths) {
  let realRoot; try { realRoot = realpathSync(root); } catch { return null; }
  const lockText = readRegularText(root, "Cargo.lock", realRoot), tomlText = readRegularText(root, "Cargo.toml", realRoot);
  const lock = lockText !== null ? parseCargoLock(lockText) : null;
  const ws = tomlText !== null ? parseWorkspaceCargoToml(tomlText) : null;
  if (!lock || !ws || ws.hasReplace) return null;
  const roots = (lock.byName.get(crateName) ?? []).filter((p) => p.source === null);
  if (roots.length !== 1) return null;
  const seen = new Map([[roots[0].key, roots[0]]]);
  for (let i = 0, q = [roots[0]]; i < q.length; i++) for (const ref of q[i].dependencies) {
    const next = resolveLockRef(lock, ref);
    if (!next || next.source === null) return null;
    if (!seen.has(next.key)) { seen.set(next.key, next); q.push(next); }
  }
  const names = new Set([...seen.values()].map((p) => p.name));
  if (ws.patches.some((p) => names.has(p.key) || names.has(p.pkgName))) return null;
  const lockLines = [...seen.values()].sort((a, b) => cmpUtf8(a.key, b.key)).map((p) =>
    JSON.stringify([p.name, p.version, p.source, p.checksum, [...p.dependencies].sort(cmpUtf8)]),
  );
  const deps = [...ws.wsDeps.values()].filter((d) => names.has(d.key) || names.has(d.pkgName)).sort((a, b) => cmpUtf8(a.key, b.key)).map((d) => d.raw);
  return hashPathsSha256(root, relPaths, [["cargo-lock-closure", lockLines.join("\n")], ["workspace-package", ws.wsPackage.join("\n")], ["workspace-dependencies", deps.join("\n")]]);
}

export function isMain(url) {
  try { return Boolean(process.argv[1]) && normalizeRoot(realpathSync(fileURLToPath(url))) === normalizeRoot(realpathSync(process.argv[1])); } catch { return false; }
}
export function countLines(text) {
  if (text.length === 0) return 0;
  let lines = 1, pos = -1;
  while ((pos = text.indexOf("\n", pos + 1)) !== -1) lines++;
  return text.charCodeAt(text.length - 1) === 10 ? lines - 1 : lines;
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
