// Workspace architecture guardrails for anomalyco/opencode-rune.
// Runs on Bun or Node >= 18 (no Python dependency). Usage: scripts/arch-check.sh
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import {
  extractBraceStructs,
  gitLsFiles,
  isSafeLocalPatch,
  lockKey,
  parseCargoLock,
  parseStructFields,
  parseWorkspaceCargoToml,
  readRegularText,
  resolveLockRef,
  stripRust,
} from "./rust-scan.mjs";

const root = join(fileURLToPath(new URL("../..", import.meta.url)));

// Ratchet ceiling for effective fields on `pub struct App` in apps/desktop/src/app.rs,
// expanding plain field-cluster wrappers in apps/desktop/src/shell/app_state.rs (and any
// other apps/desktop/src struct whose fields hold `Tracked<...>`).
// Ceilings only go down; new feature state belongs in opencode_kernel::StateSlots or JS plugins.
const APP_FIELD_CEILING = 94;
const DESKTOP_ROOT_MAX_FILES = 10;
const HARD_LINE_CAP = 800;

const CORE_FORBID_UNSAFE = [
  "crates/opencode-kernel/src/lib.rs",
  "crates/opencode-pickers/src/lib.rs",
  "crates/opencode-platform/src/lib.rs",
  "crates/opencode-plugin-spec/src/lib.rs",
  "crates/opencode-runtime/src/lib.rs",
  "crates/opencode-search/src/lib.rs",
  "crates/opencode-ui/src/lib.rs",
];

const FEATURE_UNSAFE_ALLOWLIST = new Set(["egg", "office", "open-in"]);

const CORE_ISOLATION = {
  "opencode-kernel": new Set([
    "session-view",
    "terminal",
    "browser-pane",
    "office-preview",
    "opencode-storage",
  ]),
  "opencode-runtime": new Set([
    "session-view",
    "terminal",
    "browser-pane",
    "office-preview",
    "opencode-storage",
  ]),
  "opencode-ui": new Set([
    "session-view",
    "opencode-storage",
    "terminal",
    "browser-pane",
    "office-preview",
    "opencode-runtime",
  ]),
  "opencode-code-view": new Set([
    "session-view",
    "opencode-storage",
    "terminal",
    "browser-pane",
    "office-preview",
    "opencode-runtime",
  ]),
  "opencode-pickers": new Set([
    "session-view",
    "rune-parts",
    "opencode-storage",
    "terminal",
    "browser-pane",
    "office-preview",
    "opencode-runtime",
  ]),
  "session-view": new Set([
    "opencode-pickers",
  ]),
  "opencode-search": new Set([
    "session-view",
    "opencode-ui",
    "opencode-code-view",
    "opencode-pickers",
    "opencode-storage",
    "terminal",
    "browser-pane",
    "office-preview",
    "opencode-runtime",
  ]),
  "opencode-plugin-runtime": new Set([
    "session-view",
    "opencode-storage",
    "terminal",
    "browser-pane",
    "office-preview",
  ]),
};

const EXCLUDED_MANIFESTS = new Set(["apps/browser-engine/Cargo.toml", "apps/office-engine/Cargo.toml", "crates/office-preview/Cargo.toml"]);
const EXCEPTIONS_FILE = "scripts/arch-check-exceptions.txt";

const errors = [];
const warnings = [];
const notes = [];

function readText(relPath) {
  return readFileSync(join(root, relPath), "utf8");
}

function readOptionalText(relPath) {
  try {
    return readText(relPath);
  } catch (err) {
    if (err?.code === "ENOENT") return null;
    throw err;
  }
}

function tierOf(relDir) {
  if (relDir.startsWith("crates/")) return { tier: "crate", rank: 1 };
  if (relDir.startsWith("features/")) return { tier: "feature", rank: 2 };
  if (relDir.startsWith("apps/")) return { tier: "app", rank: 3 };
  return { tier: "other", rank: 0 };
}

function loadExceptions() {
  const map = new Map(); // key: `${rule}|${src}|${dst}` -> { line, raw, used }
  const full = join(root, EXCEPTIONS_FILE);
  if (!existsSync(full)) return map;
  const lines = readFileSync(full, "utf8").split(/\r?\n/);
  lines.forEach((raw, idx) => {
    const clean = raw.split("#")[0].trim();
    if (!clean) return;
    const m = clean.match(/^([a-z0-9_-]+)\s+([a-z0-9_-]+)\s*->\s*([a-z0-9_-]+)$/);
    if (!m) {
      errors.push(`${EXCEPTIONS_FILE}:${idx + 1}: invalid exception syntax (${clean})`);
      return;
    }
    const key = `${m[1]}|${m[2]}|${m[3]}`;
    map.set(key, { line: idx + 1, raw: clean, used: false });
  });
  return map;
}

function checkException(exceptions, rule, src, dst, detail) {
  const key = `${rule}|${src}|${dst}`;
  const entry = exceptions.get(key);
  if (entry) {
    entry.used = true;
    notes.push(`temporary exception (${EXCEPTIONS_FILE}:${entry.line}): ${detail}`);
    return true;
  }
  return false;
}

// ── Rule 11c (pre-flight): single anomalyco/rune rev pin in root Cargo.toml ──
// Check this before `cargo metadata` so a mismatched rev fails fast without a git fetch.
{
  const rootToml = readText("Cargo.toml");
  const runeRevs = new Map(); // rev -> line numbers
  rootToml.split(/\r?\n/).forEach((line, idx) => {
    const clean = line.split("#")[0];
    const m = clean.match(/github\.com\/anomalyco\/rune"\s*,[^}]*\brev\s*=\s*"([^"]+)"/);
    if (m) {
      const list = runeRevs.get(m[1]) ?? [];
      list.push(idx + 1);
      runeRevs.set(m[1], list);
    }
  });
  if (runeRevs.size > 1) {
    const summary = [...runeRevs.entries()].map(([rev, ls]) => `${rev} (lines ${ls.join(",")})`).join("; ");
    console.error(`  ERROR  Cargo.toml: mismatched anomalyco/rune revs across workspace deps/patches: ${summary}`);
    console.error("arch check: 1 error(s)");
    process.exit(1);
  }
}

// ── Dependency graph via `cargo metadata --no-deps` (+ Cargo.lock check) ────

const RUNE_CRATE_RE = /^rune(?:-|$)/;
const exceptions = loadExceptions();

function normalizePath(p) {
  const abs = resolve(p);
  return process.platform === "win32" ? abs.toLowerCase() : abs;
}

function loadCargoMetadata(extraArgs) {
  try {
    const raw = execFileSync(
      "cargo",
      ["metadata", "--format-version", "1", ...extraArgs, "--manifest-path", join(root, "Cargo.toml")],
      { cwd: root, maxBuffer: 64 * 1024 * 1024 },
    ).toString("utf8");
    return JSON.parse(raw);
  } catch (err) {
    console.error(`  ERROR  failed to run \`cargo metadata --format-version 1 ${extraArgs.join(" ")}\`: ${err.message}`);
    process.exit(1);
  }
}


function buildWorkspaceIndex(meta) {
  const pkgById = new Map(meta.packages.map((p) => [p.id, p]));
  const wsMeta = new Map(); // pkgId -> { id, name, relDir, manifestRel, tier, rank }
  const wsByName = new Map();
  const wsByDir = new Map();
  for (const id of meta.workspace_members) {
    const pkg = pkgById.get(id);
    const manifestRel = relative(root, pkg.manifest_path).replace(/\\/g, "/");
    const relDir = dirname(manifestRel).replace(/\\/g, "/");
    const { tier, rank } = tierOf(relDir);
    const info = { id, name: pkg.name, version: pkg.version, relDir, manifestRel, tier, rank };
    wsMeta.set(id, info);
    wsByName.set(pkg.name, info);
    wsByDir.set(normalizePath(dirname(pkg.manifest_path)), info);
  }
  return { pkgById, wsMeta, wsByName, wsByDir };
}

// Builds deduplicated normal/build adjacency lists from `meta.resolve` (when present) or
// declared `pkg.dependencies` (under `--no-deps`, which covers all targets and optional deps
// and uses `dep.name` — the real package name — even when renamed via `package = "..."`).
function buildEdges(meta, pkgById, wsMeta, wsByDir, wsByName) {
  const adj = new Map();
  if (meta.resolve) {
    for (const node of meta.resolve.nodes) {
      const list = [];
      for (const dep of node.deps) {
        const kinds = new Set(dep.dep_kinds.map((k) => k.kind ?? "normal").filter((k) => k === "normal" || k === "build"));
        if (kinds.size === 0) continue;
        list.push({ key: dep.pkg, name: pkgById.get(dep.pkg).name, wsId: wsMeta.has(dep.pkg) ? dep.pkg : null, kinds });
      }
      adj.set(node.id, list);
    }
    return adj;
  }
  for (const id of wsMeta.keys()) {
    const byKey = new Map();
    for (const dep of pkgById.get(id).dependencies) {
      const kind = dep.kind ?? "normal";
      if (kind !== "normal" && kind !== "build") continue;
      const wsDst = dep.source === null ? (dep.path ? wsByDir.get(normalizePath(dep.path)) : wsByName.get(dep.name)) : undefined;
      const key = wsDst ? wsDst.id : `ext:${dep.name}`;
      let entry = byKey.get(key);
      if (!entry) {
        entry = { key, name: wsDst ? wsDst.name : dep.name, wsId: wsDst ? wsDst.id : null, isLocalPath: false, kinds: new Set() };
        byKey.set(key, entry);
      }
      if (!wsDst && dep.source === null) entry.isLocalPath = true;
      entry.kinds.add(kind);
    }
    adj.set(id, [...byKey.values()]);
  }
  return adj;
}

// `--no-deps` omits external crates' transitive deps. Verify every workspace member's non-dev
// external closure in Cargo.lock (plus [patch.*]/[replace] and excluded path deps), falling
// back to `--all-features` on any missing/ambiguous entry, unsafe patch, or edge reaching a
// workspace member (or `rune`/`rune-*` from opencode-search).
function needsFullResolve(adj, pkgById, wsMeta, wsByName, wsByDir) {
  const lockText = readRegularText(root, "Cargo.lock");
  const tomlText = readRegularText(root, "Cargo.toml");
  if (lockText === null || tomlText === null) return true;
  const lock = parseCargoLock(lockText);
  const wsToml = parseWorkspaceCargoToml(tomlText);
  if (!lock || !wsToml || wsToml.hasReplace) return true;
  for (const patch of wsToml.patches) {
    const wsFeats = [...wsMeta.keys()].flatMap((id) => pkgById.get(id).dependencies.filter((d) => (d.kind ?? "normal") !== "dev" && d.name === patch.pkgName).flatMap((d) => d.features ?? []));
    if (!isSafeLocalPatch(root, patch, lock, wsByName, wsByDir, RUNE_CRATE_RE, wsFeats)) return true;
  }
  const searchWs = new Set();
  const search = wsByName.get("opencode-search");
  if (search) {
    searchWs.add(search.id);
    for (let i = 0, q = [search.id]; i < q.length; i++) {
      for (const dep of adj.get(q[i]) ?? []) {
        if (dep.wsId && !searchWs.has(dep.wsId)) { searchWs.add(dep.wsId); q.push(dep.wsId); }
      }
    }
  }
  const allSeeds = [], searchSeeds = [];
  for (const info of wsMeta.values()) {
    const extDeps = (adj.get(info.id) ?? []).filter((d) => !d.wsId);
    if (extDeps.length === 0) continue;
    const inSearch = searchWs.has(info.id);
    const lockEntry = lock.byKey.get(lockKey(info.name, info.version, null));
    if (!lockEntry) return true;
    for (const dep of extDeps) {
      if (dep.isLocalPath) return true;
      const refs = lockEntry.dependencies.filter((r) => r.split(" ")[0] === dep.name);
      if (refs.length === 0) {
        // Direct `rune*` dep on opencode-search is already reported under `--no-deps`.
        if (inSearch && RUNE_CRATE_RE.test(dep.name)) continue;
        return true;
      }
      for (const ref of refs) {
        const target = resolveLockRef(lock, ref);
        if (!target) return true;
        allSeeds.push(target);
        if (inSearch) searchSeeds.push(target);
      }
    }
  }
  const walk = (seeds, forbidRune) => {
    const seen = new Set();
    const q = [...seeds];
    for (let i = 0; i < q.length; i++) {
      const pkg = q[i];
      if (seen.has(pkg.key)) continue;
      seen.add(pkg.key);
      if (wsByName.has(pkg.name) || (forbidRune && RUNE_CRATE_RE.test(pkg.name))) return true;
      for (const ref of pkg.dependencies) {
        const next = resolveLockRef(lock, ref);
        if (!next) return true;
        q.push(next);
      }
    }
    return false;
  };
  return walk(allSeeds, false) || walk(searchSeeds, true);
}

let meta = loadCargoMetadata(["--no-deps"]);
let { pkgById, wsMeta, wsByName, wsByDir } = buildWorkspaceIndex(meta);
let adj = buildEdges(meta, pkgById, wsMeta, wsByDir, wsByName);
if (needsFullResolve(adj, pkgById, wsMeta, wsByName, wsByDir)) {
  meta = loadCargoMetadata(["--all-features"]);
  ({ pkgById, wsMeta, wsByName, wsByDir } = buildWorkspaceIndex(meta));
  adj = buildEdges(meta, pkgById, wsMeta, wsByDir, wsByName);
}

function resolveReachable(startId, startName) {
  const visited = new Map();
  const queue = [{ id: startId, path: [startName], viaBuild: false }];
  for (let i = 0; i < queue.length; i++) {
    const { id, path, viaBuild } = queue[i];
    for (const dep of adj.get(id) ?? []) {
      if (visited.has(dep.key)) continue;
      const edgeIsBuildOnly = !dep.kinds.has("normal");
      const nextViaBuild = viaBuild || edgeIsBuildOnly;
      const label = edgeIsBuildOnly ? `[build] ${dep.name}` : dep.name;
      const nextPath = [...path, label];
      visited.set(dep.key, { name: dep.name, wsId: dep.wsId, path: nextPath, viaBuild: nextViaBuild });
      // Inside a build-dependency, its own normal deps are needed at build time too.
      if (adj.has(dep.key)) {
        queue.push({ id: dep.key, path: nextPath, viaBuild: nextViaBuild });
      }
    }
  }
  return visited;
}

// Rules 1, 2, 2b: Transitive downward layers, zero cross-feature deps, and core-crate isolation.
for (const src of [...wsMeta.values()].sort((a, b) => a.name.localeCompare(b.name))) {
  for (const info of resolveReachable(src.id, src.name).values()) {
    const chain = info.path.join(" -> ");

    if (info.wsId) {
      const dst = wsMeta.get(info.wsId);

      // Rule 1: Strict downward layer dependencies
      if (dst.rank > src.rank) {
        const msg = `${src.manifestRel}: upward dependency ${src.name} (${src.tier}) -> ${dst.name} (${dst.tier}) via ${chain}`;
        if (!checkException(exceptions, "layer", src.name, dst.name, msg)) {
          errors.push(msg);
        }
      }

      // Rule 2: Zero cross-feature crate dependencies
      if (src.tier === "feature" && dst.tier === "feature" && dst.id !== src.id) {
        const msg = `${src.manifestRel}: cross-feature dependency ${src.name} -> ${dst.name} via ${chain}; decouple via opencode-kernel`;
        if (!checkException(exceptions, "cross-feature", src.name, dst.name, msg)) {
          errors.push(msg);
        }
      }

      // Rule 2b: Core-crate isolation (transitive)
      const forbidden = CORE_ISOLATION[src.name];
      if (forbidden && forbidden.has(dst.name)) {
        const msg = `${src.manifestRel}: ${src.name} must not depend on ${dst.name} (resolved via ${chain})`;
        if (!checkException(exceptions, "isolation", src.name, dst.name, msg)) {
          errors.push(msg);
        }
      }
    }

    // Rule 2b (external): opencode-search must stay strictly free of rune / rune-* crates
    if (src.name === "opencode-search" && RUNE_CRATE_RE.test(info.name)) {
      const msg = `${src.manifestRel}: opencode-search must stay free of rune/UI dependencies (found ${info.name} via ${chain})`;
      if (!checkException(exceptions, "isolation", src.name, info.name, msg)) {
        errors.push(msg);
      }
    }
  }
}

// Rule 1b: Full workspace DFS cycle check (normal + build edges between workspace members)
{
  const WHITE = 0, GRAY = 1, BLACK = 2;
  const color = new Map([...wsMeta.keys()].map((id) => [id, WHITE]));
  const stack = [];

  function dfs(u) {
    color.set(u, GRAY);
    stack.push(u);
    for (const dep of adj.get(u) ?? []) {
      if (!dep.wsId) continue;
      const v = dep.wsId;
      if (color.get(v) === GRAY) {
        const cycleIds = [...stack.slice(stack.indexOf(v)), v];
        const cycle = cycleIds.map((id) => wsMeta.get(id).name).join(" -> ");
        errors.push(`circular workspace crate dependency: ${cycle}`);
      } else if (color.get(v) === WHITE) {
        dfs(v);
      }
    }
    stack.pop();
    color.set(u, BLACK);
  }

  for (const id of [...wsMeta.keys()].sort()) {
    if (color.get(id) === WHITE) dfs(id);
  }
}

// Warn on stale exceptions whose edge no longer exists
for (const entry of exceptions.values()) {
  if (!entry.used) {
    warnings.push(`${EXCEPTIONS_FILE}:${entry.line}: stale exception "${entry.raw}" (edge no longer exists; delete this entry)`);
  }
}

// ── Rule 3: Core crates forbid unsafe_code ────────────────────────────────────

const FORBID_UNSAFE_RE = /^\s*#!\[forbid\(unsafe_code\)\]/m;

for (const coreLib of CORE_FORBID_UNSAFE) {
  if (!existsSync(join(root, coreLib))) {
    errors.push(`${coreLib}: missing core crate`);
    continue;
  }
  const clean = stripRust(readText(coreLib), { blankStrings: true });
  if (!FORBID_UNSAFE_RE.test(clean)) {
    errors.push(`${coreLib}: must declare #![forbid(unsafe_code)]`);
  }
}

// Collect tracked files once for Rules 4, 5, 7, 8, 9, 10, 11
const allTracked = gitLsFiles(root);
const trackedRs = allTracked.filter((f) => /^(apps|crates|features)\//.test(f) && f.endsWith(".rs"));

// ── Rule 4: apps/desktop/src/ root breadth ────────────────────────────────────

const desktopRootRs = trackedRs.filter((f) => /^apps\/desktop\/src\/[^/]+\.rs$/.test(f));
if (desktopRootRs.length > DESKTOP_ROOT_MAX_FILES) {
  errors.push(
    `apps/desktop/src/: ${desktopRootRs.length} root .rs files (max ${DESKTOP_ROOT_MAX_FILES}); ` +
      "group into domain folders (shell, session, workspace, surfaces, dialogs, plugin_host, stories)",
  );
}

// ── Single-pass tracked Rust scan (Rules 5, 7, 8, 9, 10, and raw #hex) ────────
// `stripRust` drops `//` through `\n` and replaces `/*...*/` with whitespace, never splicing
// adjacent non-whitespace tokens. Pre-filters skip `stripRust` unless a file holds the rule's
// required verbatim tokens (retaining `/*` files when a comment can separate regex tokens).
// Per-rule diagnostics are buffered and emitted below in their original order.

const appRs = "apps/desktop/src/app.rs";
const appStateRs = "apps/desktop/src/shell/app_state.rs";
const hasAppRs = existsSync(join(root, appRs));
const wrapperStructs = new Map(); // structName -> fields[]
let appRaw = null, appClean = null, appStateRaw = null, appStateClean = null;
if (hasAppRs) {
  if (existsSync(join(root, appStateRs))) {
    appStateRaw = readText(appStateRs);
    appStateClean = stripRust(appStateRaw, { blankStrings: true });
    for (const [name, body] of extractBraceStructs(appStateClean)) wrapperStructs.set(name, parseStructFields(body));
  }
  appRaw = readText(appRs);
  appClean = stripRust(appRaw, { blankStrings: true });
}

const TEST_PATH_RE = /(^|\/)(tests\.rs|[^/]+_tests?\.rs|tests\/)/;
const TEST_ATTR_RE = /#\[\s*(?:test\b|cfg\s*\([^)]*\btest\b)/;
const TEST_ATTR_PRE_RE = /#\[(?:\s|\/\/[^\n]*\n)*(?:test\b|cfg(?:\s|\/\/[^\n]*\n)*\()/;
const WORD_TEST_RE = /\btest\b/;
const CRATE_WILDCARD_RE = /(?:^|[;\n{}])\s*(?:pub(?:\([^)]*\))?\s+)?use\s+crate\s*::\s*\*\s*;/;
const CRATE_WILDCARD_PRE_RE = /\buse(?:\s|\/\/[^\n]*\n)+crate(?:\s|\/\/[^\n]*\n)*::(?:\s|\/\/[^\n]*\n)*\*(?:\s|\/\/[^\n]*\n)*;/;
const FEATURE_LIB_RE = /^features\/[^/]+\/src\/lib\.rs$/;
const RAW_HEX_COLOR_RE = /format!\(\s*"#\{:02[xX]\}\{:02[xX]\}\{:02[xX]\}(?:\{:02[xX]\})?"[^;\n]*\.[rgb]\b/g;

function countLinesFast(text) {
  let lines = 1, pos = -1;
  while ((pos = text.indexOf("\n", pos + 1)) !== -1) lines++;
  return text.charCodeAt(text.length - 1) === 10 ? lines - 1 : lines;
}

const scanErrors = [], featureResults = [], hexErrors = [];
for (const f of trackedRs) {
  const isApp = f === appRs && appRaw !== null;
  const isAppState = f === appStateRs && appStateRaw !== null;
  const raw = isApp ? appRaw : isAppState ? appStateRaw : readOptionalText(f);
  if (raw === null) continue;
  const isDesktopSrc = f.startsWith("apps/desktop/src/");
  let blockCmt;
  const hasBlockCmt = () => (blockCmt ??= raw.includes("/*"));
  let cleanBlank = isApp ? appClean : isAppState ? appStateClean : null;
  const getCleanBlank = () => (cleanBlank ??= stripRust(raw, { blankStrings: true }));

  if (hasAppRs && isDesktopSrc && f !== appRs && f !== appStateRs && raw.includes("Tracked<") && raw.includes("struct")) {
    for (const [name, body] of extractBraceStructs(getCleanBlank())) {
      const fields = parseStructFields(body);
      if (fields.some((fld) => /\bTracked</.test(fld.ty))) wrapperStructs.set(name, fields);
    }
  }
  if (TEST_PATH_RE.test(f)) scanErrors.push(`${f}: test file path forbidden by AGENTS.md (no automated tests)`);
  if (raw.includes("test") && raw.includes("#[") && WORD_TEST_RE.test(raw) && (hasBlockCmt() || TEST_ATTR_PRE_RE.test(raw)) && TEST_ATTR_RE.test(getCleanBlank())) {
    scanErrors.push(`${f}: contains #[test] or #[cfg(...test...)] (forbidden by AGENTS.md)`);
  }
  const inHardCapScope =
    f.startsWith("apps/desktop/") ||
    f.startsWith("features/") ||
    (f.startsWith("crates/") && !f.startsWith("crates/opencode-plugin-spec/src/generated/") && !f.startsWith("crates/browser-pane/"));
  if (inHardCapScope && raw.length > HARD_LINE_CAP) {
    const lines = countLinesFast(raw);
    if (lines > HARD_LINE_CAP) scanErrors.push(`${f}: ${lines} lines exceeds hard ceiling of ${HARD_LINE_CAP}`);
  }
  if (FEATURE_LIB_RE.test(f)) {
    featureResults.push([f, raw.includes("#![forbid(unsafe_code)]") && FORBID_UNSAFE_RE.test(getCleanBlank())]);
  }
  if (
    isDesktopSrc && raw.includes("*") && raw.includes("crate") && raw.includes("::") && raw.includes("use") && raw.includes(";") &&
    (hasBlockCmt() || CRATE_WILDCARD_PRE_RE.test(raw)) && CRATE_WILDCARD_RE.test(getCleanBlank())
  ) {
    scanErrors.push(`${f}: contains \`use crate::*;\` wildcard import; use explicit imports instead`);
  }
  if (raw.includes("#{:02") && raw.includes("format!(")) {
    const code = stripRust(raw);
    RAW_HEX_COLOR_RE.lastIndex = 0;
    for (let m; (m = RAW_HEX_COLOR_RE.exec(code)) !== null; ) {
      if (m[0].includes("srgb_encode")) continue;
      const line = code.slice(0, m.index).split("\n").length;
      hexErrors.push(`${f}:${line}: do not format rune::Color linear channels directly into #hex; call Color::hex() instead`);
    }
  }
}

// ── Rule 5: struct App effective field-count ratchet (counting through wrappers) ──

let appFieldStats = { direct: 0, wrappers: 0, wrapperSubfields: 0, effective: 0 };
{
  if (!hasAppRs) {
    errors.push(`${appRs}: missing App definition for field-count ratchet`);
  } else {
    const appStructs = extractBraceStructs(appClean);
    const appBody = appStructs.get("App");
    if (!appBody) {
      errors.push(`${appRs}: failed to parse \`pub struct App\` for field-count ratchet`);
    } else {
      const directFields = parseStructFields(appBody);

      function unwrapOuterBoxOption(ty) {
        let cur = ty.trim();
        for (;;) {
          const m = cur.match(/^(?:(?:std::boxed::)?Box|(?:std::option::)?Option)\s*<([\s\S]+)>$/);
          if (!m) break;
          cur = m[1].trim();
        }
        return cur;
      }

      function wrapperNameFor(ty) {
        // A field wrapped in `Tracked<...>` is a single reactive cell, not a plain cluster wrapper.
        if (/\bTracked</.test(ty)) return null;
        const inner = unwrapOuterBoxOption(ty);
        // Strip generic args if any, then take final path segment
        const base = inner.replace(/<[\s\S]*>$/, "").trim();
        const seg = base.split("::").pop();
        return seg && wrapperStructs.has(seg) ? seg : null;
      }

      function countExpanded(fields, seen) {
        let total = 0;
        for (const fld of fields) {
          const w = wrapperNameFor(fld.ty);
          if (w && !seen.has(w)) {
            const nextSeen = new Set(seen);
            nextSeen.add(w);
            total += countExpanded(wrapperStructs.get(w), nextSeen);
          } else {
            total += 1;
          }
        }
        return total;
      }

      let wrappers = 0;
      let wrapperSubfields = 0;
      let nonWrapperDirect = 0;
      for (const fld of directFields) {
        const w = wrapperNameFor(fld.ty);
        if (w) {
          wrappers++;
          wrapperSubfields += countExpanded(wrapperStructs.get(w), new Set([w]));
        } else {
          nonWrapperDirect++;
        }
      }
      const effective = nonWrapperDirect + wrapperSubfields;
      appFieldStats = { direct: directFields.length, wrappers, wrapperSubfields, effective };

      if (effective > APP_FIELD_CEILING) {
        errors.push(
          `${appRs}: struct App has ${effective} effective fields ` +
            `(${directFields.length} direct, ${wrappers} wrapper(s) expanding to ${wrapperSubfields} subfields; ` +
            `ceiling ${APP_FIELD_CEILING}); store new feature state in opencode_kernel::StateSlots or build a JS plugin`,
        );
      }
    }
  }
}

// ── Rule 6: Unified web library (resolved from cargo metadata) ────────────────

{
  const web = wsByName.get("opencode-web");
  if (!web) {
    errors.push("apps/web/Cargo.toml: opencode-web missing from workspace members");
  } else {
    const webDeps = adj.get(web.id) ?? [];
    const hasDesktopNormal = webDeps.some(
      (d) => wsMeta.get(d.wsId)?.name === "opencode-desktop" && d.kinds.has("normal"),
    );
    if (!hasDesktopNormal) {
      errors.push(`${web.manifestRel}: must have a normal dependency on opencode-desktop`);
    }
    const dupFeatures = webDeps
      .filter((d) => wsMeta.get(d.wsId)?.tier === "feature")
      .map((d) => wsMeta.get(d.wsId).name)
      .sort();
    if (dupFeatures.length > 0) {
      errors.push(
        `${web.manifestRel}: duplicates features/* dependencies (${dupFeatures.join(", ")}); depend on opencode-desktop instead`,
      );
    }
  }
}

// ── Rules 7, 8, 10: Flush tracked Rust source scan errors ─────────────────────

errors.push(...scanErrors);

// ── Rule 9: Pure feature crates forbid unsafe_code ────────────────────────────

featureResults.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
const seenAllowlistedFeatures = new Set();
for (const [lib, forbids] of featureResults) {
  const feat = lib.split("/")[1];
  if (FEATURE_UNSAFE_ALLOWLIST.has(feat)) {
    seenAllowlistedFeatures.add(feat);
    if (forbids) {
      warnings.push(`${lib}: listed in FEATURE_UNSAFE_ALLOWLIST but already declares #![forbid(unsafe_code)]; remove from allowlist`);
    }
    continue;
  }
  if (!forbids) {
    errors.push(`${lib}: pure feature crate must declare #![forbid(unsafe_code)]`);
  }
}
for (const feat of FEATURE_UNSAFE_ALLOWLIST) {
  if (!seenAllowlistedFeatures.has(feat)) {
    errors.push(`FEATURE_UNSAFE_ALLOWLIST contains nonexistent feature "${feat}"`);
  }
}

// ── Rule 11: Structural workspace conventions ─────────────────────────────────

// 11a: Feature crates follow `opencode-feature-<dir>` naming
for (const info of wsMeta.values()) {
  if (info.tier === "feature") {
    const dirName = info.relDir.split("/")[1];
    const expected = `opencode-feature-${dirName}`;
    if (info.name !== expected) {
      errors.push(`${info.manifestRel}: feature crate name "${info.name}" must match "${expected}"`);
    }
  }
}

// 11b: Every tracked Cargo.toml under apps/, crates/, features/ (except excluded sidecars) is in workspace.members
const wsManifestSet = new Set([...wsMeta.values()].map((m) => m.manifestRel));
for (const m of allTracked.filter((f) => /^(apps|crates|features)\/[^/]+\/Cargo\.toml$/.test(f))) {
  if (EXCLUDED_MANIFESTS.has(m)) continue;
  if (!wsManifestSet.has(m)) {
    errors.push(`${m}: crate manifest is missing from root Cargo.toml [workspace.members]`);
  }
}

// 11d: Built-in Psychoscript JS plugins (directories with plugin.toml) use CommonJS (no ESM import/export)
{
  const stripJsCommentsAndStrings = (src) => {
    let out = "";
    let i = 0;
    while (i < src.length) {
      const c = src[i];
      const next = src[i + 1];
      if (c === "/" && next === "/") {
        const end = src.indexOf("\n", i);
        const stop = end < 0 ? src.length : end;
        out += " ".repeat(stop - i);
        i = stop;
        continue;
      }
      if (c === "/" && next === "*") {
        const end = src.indexOf("*/", i + 2);
        const stop = end < 0 ? src.length : end + 2;
        out += src.slice(i, stop).replace(/[^\n]/g, " ");
        i = stop;
        continue;
      }
      if (c === '"' || c === "'" || c === "`") {
        let j = i + 1;
        while (j < src.length && src[j] !== c) {
          j += src[j] === "\\" ? 2 : 1;
        }
        const stop = j < src.length ? j + 1 : j;
        out += c + src.slice(i + 1, Math.max(i + 1, stop - 1)).replace(/[^\n]/g, " ") + (j < src.length ? c : "");
        i = stop;
        continue;
      }
      out += c;
      i++;
    }
    return out;
  };
  const pluginDirs = new Set(
    allTracked
      .filter((f) => /^plugins\/[^/]+\/plugin\.toml$/.test(f))
      .map((f) => f.split("/")[1]),
  );
  const esmStmt = /(?:^|[;\n])[ \t]*(export\s+(?:default\b|const\b|let\b|var\b|function\b|async\b|class\b|\{|\*)|import\s+(?:[A-Za-z_$*{]|["']))/;
  for (const f of allTracked.filter((p) => /^plugins\/[^/]+\/.*\.js$/.test(p))) {
    const dir = f.split("/")[1];
    if (!pluginDirs.has(dir)) continue;
    const raw = readOptionalText(f);
    if (raw === null) continue;
    const text = raw.replace(/^\uFEFF/, "");
    const code = stripJsCommentsAndStrings(text);
    const m = esmStmt.exec(code);
    if (m) {
      const line = code.slice(0, m.index).split("\n").length;
      errors.push(`${f}:${line}: Psychoscript JS plugins must use CommonJS (\`require\` / \`module.exports\`), not ESM \`${m[1].trim()}\``);
    }
  }
}

// ── Prevent hand-rolled linear rune::Color -> #RRGGBB[AA] hex formatting ──────
errors.push(...hexErrors);

// ── Report ────────────────────────────────────────────────────────────────────

for (const n of notes) console.log(`  NOTE   ${n}`);
for (const w of warnings) console.log(`  WARN   ${w}`);
if (errors.length > 0) {
  for (const e of errors) console.error(`  ERROR  ${e}`);
  console.error(`arch check: ${errors.length} error(s)`);
  process.exit(1);
}

const featCount = [...wsMeta.values()].filter((m) => m.tier === "feature").length;
const crateCount = [...wsMeta.values()].filter((m) => m.tier === "crate").length;
console.log(
  `arch check: ok ` +
    `(${featCount} features, ${crateCount} crates, ${desktopRootRs.length} apps/desktop/src root files, ` +
    `${appFieldStats.effective}/${APP_FIELD_CEILING} effective App fields ` +
    `[${appFieldStats.direct} direct, ${appFieldStats.wrappers} wrappers -> ${appFieldStats.wrapperSubfields} subfields], ` +
    `0 cycles, 0 files >${HARD_LINE_CAP} in desktop/features/crates, 0 crate::* wildcards)`,
);
