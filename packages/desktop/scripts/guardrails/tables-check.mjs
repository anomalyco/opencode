// Checks hand-maintained tables and generated bindings for drift:
//   1. apps/desktop/src/stories/order.rs <-> STORY_LIST story registrations
//   2. apps/desktop/src/shell/commands/order.rs <-> built-in CommandEntry registrations
//   3. crates/opencode-i18n/locales/rune/*.json coverage + unknown keys vs rune/en.json
//   3b. plugins/*/locales/{,fill/}*.json schema, keys, placeholders + context/updater 100% coverage
//   3c. prebaked dormant plugin records <-> dormant::VERSION + FNV-1a-64 plugin hashes
//   4. crates/opencode-plugin-spec generated files <-> contract.json (`--check`)
// Runs on Bun or Node >= 18. Usage: scripts/tables-check.sh
import { execFileSync, spawnSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  extractBalanced,
  gitLsFiles,
  hashPluginSpecDigest,
  splitTopLevel,
  stripRust,
} from "./rust-scan.mjs";

const root = join(fileURLToPath(new URL("../..", import.meta.url)));
const errors = [];
const summaries = [];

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

function unescapeRustString(raw) {
  return raw
    .replace(/\\n/g, "\n")
    .replace(/\\r/g, "\r")
    .replace(/\\t/g, "\t")
    .replace(/\\"/g, '"')
    .replace(/\\\\/g, "\\");
}

const desktopRs = gitLsFiles(root, "apps/desktop/src/*.rs");

// ── 1. Stories: apps/desktop/src/stories/order.rs <-> STORY_LIST ──────────────

{
  const orderPath = "apps/desktop/src/stories/order.rs";
  const orderClean = stripRust(readText(orderPath));
  const arrM = orderClean.match(/\bORDER\s*:\s*&\[&str\]\s*=\s*&\[([\s\S]*?)\]\s*;/);
  if (!arrM) {
    errors.push(`${orderPath}: failed to parse \`ORDER: &[&str]\``);
  } else {
    const ordered = [...arrM[1].matchAll(/"((?:\\.|[^"\\])*)"/g)].map((m) => unescapeRustString(m[1]));
    const registered = [];

    for (const f of desktopRs) {
      const raw = readOptionalText(f);
      if (raw === null) continue;
      if (!raw.includes("STORY_LIST")) continue;
      const clean = stripRust(raw);
      const regRe = /\bregister!\s*\([^;]*?\bSTORY_LIST\b[^=]*=\s*\[/g;
      let m;
      while ((m = regRe.exec(clean)) !== null) {
        const openIdx = m.index + m[0].length - 1;
        const bal = extractBalanced(clean, openIdx, "[", "]");
        if (!bal) {
          errors.push(`${f}: unbalanced brackets in STORY_LIST register! block`);
          continue;
        }
        const body = bal.content;
        const found = [];
        for (const sm of body.matchAll(/Story::(?:session|composer)\s*\(\s*"((?:\\.|[^"\\])*)"/g)) {
          found.push(unescapeRustString(sm[1]));
        }
        for (const pm of body.matchAll(/\bpath\s*:\s*"((?:\\.|[^"\\])*)"/g)) {
          found.push(unescapeRustString(pm[1]));
        }

        // Resolve indexed helper registrations such as `[story(0), story(1), ...]` backed by `const PATHS: [&str; N]`.
        if (found.length === 0) {
          const calls = [...body.matchAll(/\b[a-z_][a-z0-9_]*\s*\(\s*(\d+)\s*\)/g)];
          const pathsArr = clean.match(/\bconst\s+PATHS\s*:\s*\[&str;\s*\d+\]\s*=\s*\[([\s\S]*?)\]\s*;/);
          if (calls.length > 0 && pathsArr) {
            const ps = [...pathsArr[1].matchAll(/"((?:\\.|[^"\\])*)"/g)].map((x) => unescapeRustString(x[1]));
            for (const c of calls) {
              const idx = Number.parseInt(c[1], 10);
              if (idx < ps.length) found.push(ps[idx]);
              else errors.push(`${f}: STORY_LIST helper index ${idx} out of bounds for PATHS (len ${ps.length})`);
            }
          } else {
            errors.push(`${f}: could not extract story paths from STORY_LIST register! block`);
          }
        }

        for (const p of found) registered.push({ path: p, file: f });
      }
    }

    // Duplicate entries in order.rs
    const seenOrder = new Set();
    for (const p of ordered) {
      if (seenOrder.has(p)) errors.push(`${orderPath}: duplicate story "${p}"`);
      seenOrder.add(p);
    }

    // Duplicate registrations across files
    const seenReg = new Map();
    for (const { path, file } of registered) {
      if (seenReg.has(path)) {
        errors.push(`${file}: duplicate story registration "${path}" (also in ${seenReg.get(path)})`);
      } else {
        seenReg.set(path, file);
      }
    }

    // Stale entries in order.rs
    for (const p of ordered) {
      if (!seenReg.has(p)) {
        errors.push(`${orderPath}: story "${p}" is listed in ORDER but not registered in STORY_LIST`);
      }
    }

    // Registered stories missing from order.rs
    for (const { path, file } of registered) {
      if (!seenOrder.has(path)) {
        errors.push(`${file}: story "${path}" is registered in STORY_LIST but missing from ${orderPath}`);
      }
    }

    summaries.push(`stories: ${registered.length} registered, ${ordered.length} ordered`);
  }
}

// ── 2. Commands: apps/desktop/src/shell/commands/order.rs <-> CommandEntry ────

{
  const cmdOrderPath = "apps/desktop/src/shell/commands/order.rs";
  const orderClean = stripRust(readText(cmdOrderPath));
  const consts = new Map(); // NAME -> value
  const valToNames = new Map();

  for (const m of orderClean.matchAll(/\bpub\s+const\s+([A-Z0-9_]+)\s*:\s*u16\s*=\s*(\d+)\s*;/g)) {
    const name = m[1];
    const val = Number.parseInt(m[2], 10);
    if (consts.has(name)) {
      errors.push(`${cmdOrderPath}: duplicate order constant ${name}`);
    }
    consts.set(name, val);
    const list = valToNames.get(val) ?? [];
    list.push(name);
    valToNames.set(val, list);
  }

  for (const [val, names] of valToNames) {
    if (names.length > 1) {
      errors.push(`${cmdOrderPath}: duplicate order value ${val} shared by ${names.join(", ")}`);
    }
  }

  const usedConsts = new Map(); // constName -> [source]
  const cmdIds = new Map(); // idExpr -> [source]
  let registeredCmds = 0;

  for (const f of desktopRs) {
    const raw = readOptionalText(f);
    if (raw === null) continue;
    if (!raw.includes("CommandEntry")) continue;
    const clean = stripRust(raw);
    const re = /\bCommandEntry(?:::<[^>]+>)?::(from_key|new)\s*\(/g;
    let m;
    while ((m = re.exec(clean)) !== null) {
      const openIdx = m.index + m[0].length - 1;
      const bal = extractBalanced(clean, openIdx, "(", ")");
      if (!bal) {
        errors.push(`${f}: unbalanced parens in CommandEntry::${m[1]}(...)`);
        continue;
      }
      const args = splitTopLevel(bal.content);
      const idArg = args[0] ?? "";
      const orderArg = args[2] ?? "";
      registeredCmds++;

      const idList = cmdIds.get(idArg) ?? [];
      idList.push(f);
      cmdIds.set(idArg, idList);

      const ordM = orderArg.match(/^(?:(?:crate::(?:shell::)?)?commands::)?order::([A-Z0-9_]+)$/);
      if (!ordM) {
        errors.push(`${f}: command ${idArg} must pass a \`commands::order::*\` constant (found \`${orderArg}\`)`);
      } else {
        const constName = ordM[1];
        if (!consts.has(constName)) {
          errors.push(`${f}: command ${idArg} references unknown order constant \`order::${constName}\``);
        }
        const uses = usedConsts.get(constName) ?? [];
        uses.push(`${f} (${idArg})`);
        usedConsts.set(constName, uses);
      }
    }
  }

  for (const [idArg, files] of cmdIds) {
    if (files.length > 1) {
      errors.push(`duplicate built-in command id ${idArg} registered in: ${files.join(", ")}`);
    }
  }
  for (const [constName, uses] of usedConsts) {
    if (uses.length > 1) {
      errors.push(`${cmdOrderPath}: order::${constName} is shared by multiple commands: ${uses.join(", ")}`);
    }
  }
  for (const name of consts.keys()) {
    if (!usedConsts.has(name)) {
      errors.push(`${cmdOrderPath}: order::${name} is defined but unused by any registered command`);
    }
  }

  summaries.push(`commands: ${registeredCmds} registered, ${consts.size} unique order slots`);
}

// ── 3. i18n: crates/opencode-i18n/locales/rune/*.json coverage + extra keys ───

{
  const runeDirRel = "crates/opencode-i18n/locales/rune";
  const runeDir = join(root, runeDirRel);
  const enPath = join(runeDir, "en.json");
  if (!existsSync(enPath)) {
    errors.push(`${runeDirRel}/en.json: missing source locale`);
  } else {
    let enObj;
    try {
      enObj = JSON.parse(readFileSync(enPath, "utf8"));
    } catch (err) {
      errors.push(`${runeDirRel}/en.json: invalid JSON (${err.message})`);
      enObj = null;
    }

    if (enObj && typeof enObj === "object" && !Array.isArray(enObj)) {
      const enKeys = Object.keys(enObj);
      const enSet = new Set(enKeys);
      const PLURAL_SUFFIX = /\.(zero|one|two|few|many|other)$/;
      const enPluralStems = new Set(
        enKeys.filter((k) => PLURAL_SUFFIX.test(k)).map((k) => k.replace(PLURAL_SUFFIX, "")),
      );

      const files = readdirSync(runeDir)
        .filter((f) => f.endsWith(".json") && f !== "en.json")
        .sort();

      const coverages = [];
      let minCov = { pct: 100, count: enKeys.length, file: "" };
      let maxCov = { pct: 0, count: 0, file: "" };

      for (const lf of files) {
        const rel = `${runeDirRel}/${lf}`;
        let obj;
        try {
          obj = JSON.parse(readFileSync(join(runeDir, lf), "utf8"));
        } catch (err) {
          errors.push(`${rel}: invalid JSON (${err.message})`);
          continue;
        }
        if (!obj || typeof obj !== "object" || Array.isArray(obj)) {
          errors.push(`${rel}: expected a JSON object`);
          continue;
        }

        let present = 0;
        for (const [k, v] of Object.entries(obj)) {
          if (typeof v !== "string") {
            errors.push(`${rel}: key "${k}" must have a string value`);
          }
          if (enSet.has(k)) {
            present++;
          } else {
            const pm = k.match(PLURAL_SUFFIX);
            const validPluralSibling = pm !== null && enPluralStems.has(k.slice(0, -pm[0].length));
            if (!validPluralSibling) {
              errors.push(`${rel}: unknown key "${k}" not present in ${runeDirRel}/en.json`);
            }
          }
        }

        const pct = enKeys.length > 0 ? Math.round((present / enKeys.length) * 100) : 100;
        coverages.push(pct);
        if (present < minCov.count || (present === minCov.count && !minCov.file)) {
          minCov = { pct, count: present, file: lf };
        }
        if (present > maxCov.count) {
          maxCov = { pct, count: present, file: lf };
        }
      }

      coverages.sort((a, b) => a - b);
      const median = coverages.length ? coverages[Math.floor(coverages.length / 2)] : 100;
      summaries.push(
        `rune i18n: ${files.length} locales vs en.json (${enKeys.length} keys), ` +
          `coverage ${minCov.pct}%-${maxCov.pct}% (median ${median}%, lowest ${minCov.file} ${minCov.count}/${enKeys.length})`,
      );
    }
  }
}

// ── 3b. Plugin i18n: plugins/*/locales/{,fill/}*.json vs en.json ────────────

{
  const PLURAL_SUFFIX = /\.(zero|one|two|few|many|other)$/;
  const COUNT_OPTIONAL_PLURAL = /\.(zero|one|two)$/;
  const PLACEHOLDER_RE = /\{\{([^{}]+)\}\}/g;
  const placeholdersOf = (text) => new Set([...text.matchAll(PLACEHOLDER_RE)].map((m) => m[1]));

  const localesMetaRel = "crates/opencode-i18n/locales/locales.json";
  let nonEnLocales = [];
  try {
    const meta = JSON.parse(readText(localesMetaRel));
    nonEnLocales = Array.isArray(meta?.locales)
      ? meta.locales.map((l) => l?.id).filter((id) => typeof id === "string" && id !== "en")
      : [];
    if (nonEnLocales.length === 0) {
      errors.push(`${localesMetaRel}: expected non-empty \`locales\` array`);
    }
  } catch (err) {
    errors.push(`${localesMetaRel}: invalid JSON (${err.message})`);
  }

  const pluginsDir = join(root, "plugins");
  const pluginNames = existsSync(pluginsDir)
    ? readdirSync(pluginsDir, { withFileTypes: true })
        .filter((d) => d.isDirectory() && existsSync(join(pluginsDir, d.name, "locales", "en.json")))
        .map((d) => d.name)
        .sort()
    : [];

  const REQUIRED_COMPLETE = new Set(["context", "updater"]);
  let catalogFiles = 0;
  const completeSummaries = [];

  for (const plugin of pluginNames) {
    const locRel = `plugins/${plugin}/locales`;
    const locDir = join(root, locRel);
    const enRel = `${locRel}/en.json`;
    let enObj;
    try {
      enObj = JSON.parse(readFileSync(join(locDir, "en.json"), "utf8"));
    } catch (err) {
      errors.push(`${enRel}: invalid JSON (${err.message})`);
      continue;
    }
    if (!enObj || typeof enObj !== "object" || Array.isArray(enObj)) {
      errors.push(`${enRel}: expected a JSON object`);
      continue;
    }

    const enKeys = Object.keys(enObj);
    const enSet = new Set(enKeys);
    const enPlaceholders = new Map();
    for (const [k, v] of Object.entries(enObj)) {
      if (typeof v !== "string") {
        errors.push(`${enRel}: key "${k}" must have a string value`);
      } else {
        enPlaceholders.set(k, placeholdersOf(v));
      }
    }
    const enPluralStems = new Set(
      enKeys
        .filter((k) => k.endsWith(".one"))
        .map((k) => k.slice(0, -4))
        .filter((stem) => enSet.has(`${stem}.other`)),
    );

    const mergedByLocale = new Map();
    const recordKey = (id, key) => {
      let set = mergedByLocale.get(id);
      if (!set) {
        set = new Set();
        mergedByLocale.set(id, set);
      }
      set.add(key);
    };

    const dirs = [
      { dir: locDir, relPrefix: locRel, skipEn: true },
      ...(existsSync(join(locDir, "fill"))
        ? [{ dir: join(locDir, "fill"), relPrefix: `${locRel}/fill`, skipEn: false }]
        : []),
    ];

    for (const { dir, relPrefix, skipEn } of dirs) {
      const files = readdirSync(dir)
        .filter((f) => f.endsWith(".json") && !(skipEn && f === "en.json"))
        .sort();
      for (const lf of files) {
        catalogFiles++;
        const rel = `${relPrefix}/${lf}`;
        const localeId = lf.slice(0, -5);
        let obj;
        try {
          obj = JSON.parse(readFileSync(join(dir, lf), "utf8"));
        } catch (err) {
          errors.push(`${rel}: invalid JSON (${err.message})`);
          continue;
        }
        if (!obj || typeof obj !== "object" || Array.isArray(obj)) {
          errors.push(`${rel}: expected a JSON object`);
          continue;
        }

        for (const [k, v] of Object.entries(obj)) {
          if (typeof v !== "string") {
            errors.push(`${rel}: key "${k}" must have a string value`);
            continue;
          }
          let refKey = enSet.has(k) ? k : null;
          const pm = k.match(PLURAL_SUFFIX);
          if (!refKey) {
            if (pm !== null) {
              const stem = k.slice(0, -pm[0].length);
              if (enPluralStems.has(stem)) {
                refKey = `${stem}.other`;
              }
            }
            if (!refKey) {
              errors.push(`${rel}: unknown key "${k}" not present in ${enRel}`);
              continue;
            }
          } else {
            recordKey(localeId, k);
          }

          const expected = enPlaceholders.get(refKey);
          if (expected) {
            const got = placeholdersOf(v);
            const allowOmitCount =
              COUNT_OPTIONAL_PLURAL.test(k) &&
              pm !== null &&
              enPluralStems.has(k.slice(0, -pm[0].length));
            const missing = [...expected].filter(
              (t) => !got.has(t) && !(allowOmitCount && t === "count"),
            );
            const extra = [...got].filter((t) => !expected.has(t));
            if (missing.length > 0 || extra.length > 0) {
              const parts = [];
              if (missing.length > 0) parts.push(`missing ${missing.map((t) => `{{${t}}}`).join(", ")}`);
              if (extra.length > 0) parts.push(`unexpected ${extra.map((t) => `{{${t}}}`).join(", ")}`);
              errors.push(`${rel}: key "${k}" placeholder mismatch (${parts.join("; ")})`);
            }
          }
        }
      }
    }

    if (REQUIRED_COMPLETE.has(plugin)) {
      let complete = 0;
      for (const id of nonEnLocales) {
        const merged = mergedByLocale.get(id) ?? new Set();
        const missing = enKeys.filter((k) => !merged.has(k)).sort();
        if (missing.length > 0) {
          const preview = missing.slice(0, 8).join(", ") + (missing.length > 8 ? `, … (+${missing.length - 8})` : "");
          errors.push(
            `${locRel}: locale "${id}" is missing ${missing.length}/${enKeys.length} key(s) in merged (fill + own): ${preview}`,
          );
        } else {
          complete++;
        }
      }
      completeSummaries.push(`${plugin} ${complete}/${nonEnLocales.length} locales at 100% (${enKeys.length} keys)`);
    }
  }

  const completeSuffix = completeSummaries.length > 0 ? `, ${completeSummaries.join(", ")}` : "";
  summaries.push(`plugin i18n: ${pluginNames.length} plugins, ${catalogFiles} catalog files${completeSuffix}`);
}

// ── 3c. Prebaked dormant plugin records <-> dormant::VERSION + FNV-1a-64 ──────

{
  const FNV1A_64_OFFSET = 0xcbf29ce484222325n;
  const FNV1A_64_PRIME = 0x100000001b3n;
  const FNV1A_64_MASK = (1n << 64n) - 1n;
  const fnv1a64Update = (hash, bytes) => {
    let h = hash;
    for (let i = 0; i < bytes.length; i++) {
      h = ((h ^ BigInt(bytes[i])) * FNV1A_64_PRIME) & FNV1A_64_MASK;
    }
    return h;
  };
  const fnv1a64Entry = (hash, relBytes, content) => {
    let h = (fnv1a64Update(hash, relBytes) * FNV1A_64_PRIME) & FNV1A_64_MASK;
    return (fnv1a64Update(h, content) * FNV1A_64_PRIME) & FNV1A_64_MASK;
  };
  const isScript = (name) =>
    name.endsWith(".js") ||
    name.endsWith(".jsx") ||
    name.endsWith(".tsx") ||
    (name.endsWith(".ts") && !name.endsWith(".d.ts"));
  const statKind = (fullPath) => {
    try {
      const st = statSync(fullPath);
      return st.isDirectory() ? "dir" : st.isFile() ? "file" : "other";
    } catch {
      return "missing";
    }
  };
  const walkPluginFiles = (dir, relDir, out) => {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const name = entry.name;
      const full = join(dir, name);
      if (entry.isDirectory() || (entry.isSymbolicLink() && statKind(full) === "dir")) {
        if (!name.startsWith(".")) {
          walkPluginFiles(full, relDir ? `${relDir}/${name}` : name, out);
        }
        continue;
      }
      const under = (suffix, ext) =>
        name.endsWith(ext) && (relDir === suffix || relDir.endsWith(`/${suffix}`));
      const keep =
        isScript(name) ||
        name === "plugin.toml" ||
        under("locales", ".json") ||
        under("locales/fill", ".json") ||
        under("icons", ".svg");
      if (keep) {
        const rel = (relDir ? `${relDir}/${name}` : name).replace(/\\/g, "/");
        out.push({ rel, relBytes: Buffer.from(rel, "utf8"), full });
      }
    }
  };
  const isWasmIncludedLocale = (rel) => {
    if (!rel.startsWith("locales/") || !rel.endsWith(".json")) return true;
    const inner = rel.slice("locales/".length, -".json".length);
    return inner === "en" || inner === "fill/en";
  };
  // Extracts top-level `os = [...]` from `plugin.toml` (matching `manifest.os` in `embed_plugins.rs`).
  const parseManifestOs = (src) => {
    const topLines = [];
    let brackets = 0;
    for (const raw of src.replace(/^\uFEFF/, "").split(/\r?\n/)) {
      let line = "";
      let quote = null;
      let escaped = false;
      for (let i = 0; i < raw.length; i++) {
        const ch = raw[i];
        if (quote) {
          line += ch;
          if (escaped) escaped = false;
          else if (quote === '"' && ch === "\\") escaped = true;
          else if (ch === quote) quote = null;
        } else if (ch === '"' || ch === "'") {
          quote = ch;
          line += ch;
        } else if (ch === "#") {
          break;
        } else {
          if (ch === "[") brackets++;
          else if (ch === "]") brackets = Math.max(0, brackets - 1);
          line += ch;
        }
      }
      if (brackets === 0 && line.trim().startsWith("[")) break;
      topLines.push(line);
    }
    const m = topLines.join("\n").match(/(?:^|\n)\s*os\s*=\s*\[([\s\S]*?)\]/);
    if (!m) return [];
    return [...m[1].matchAll(/"((?:\\.|[^"\\])*)"|'([^']*)'/g)].map((x) =>
      x[1] !== undefined ? unescapeRustString(x[1]) : x[2],
    );
  };
  const cmpUtf8 = (a, b) => Buffer.compare(Buffer.from(a, "utf8"), Buffer.from(b, "utf8"));

  const dormantPath = "crates/opencode-plugin-runtime/src/dormant.rs";
  const dormantClean = stripRust(readText(dormantPath));
  const verM = dormantClean.match(/\bconst\s+VERSION\s*:\s*u32\s*=\s*(\d+)\s*;/);

  const embedPath = "apps/desktop/embed_plugins.rs";
  const embedClean = stripRust(readText(embedPath));
  const exclM = embedClean.match(
    /\bconst\s+WASM_EXCLUDED_PLUGINS\s*:\s*&\[&str\]\s*=\s*&\[([\s\S]*?)\]\s*;/,
  );
  if (!exclM) {
    errors.push(`${embedPath}: failed to parse \`const WASM_EXCLUDED_PLUGINS: &[&str]\``);
  }
  const wasmExcluded = new Set(
    exclM
      ? [...exclM[1].matchAll(/"((?:\\.|[^"\\])*)"/g)].map((x) => unescapeRustString(x[1]))
      : [],
  );

  const pluginsDir = join(root, "plugins");
  const nativeIds = existsSync(pluginsDir)
    ? readdirSync(pluginsDir, { withFileTypes: true })
        .filter(
          (d) =>
            (d.isDirectory() || (d.isSymbolicLink() && statKind(join(pluginsDir, d.name)) === "dir")) &&
            statKind(join(pluginsDir, d.name, "plugin.toml")) === "file",
        )
        .map((d) => d.name)
        .sort(cmpUtf8)
    : [];
  // `apps/web/Cargo.toml` builds `opencode-desktop` without the `office` feature (`embed_plugins.rs`).
  const webIds = exclM
    ? nativeIds.filter((id) => {
        if (wasmExcluded.has(id) || id === "microsoft-office") return false;
        const osList = parseManifestOs(readFileSync(join(pluginsDir, id, "plugin.toml"), "utf8"));
        return osList.length === 0 || osList.includes("web");
      })
    : [];
  const webIdSet = new Set(webIds);

  const nativeHashes = new Map();
  const webHashes = new Map();
  for (const id of nativeIds) {
    const files = [];
    walkPluginFiles(join(pluginsDir, id), "", files);
    files.sort((a, b) => Buffer.compare(a.relBytes, b.relBytes));
    const needWeb = webIdSet.has(id);
    let hNative = FNV1A_64_OFFSET;
    let hWeb = FNV1A_64_OFFSET;
    for (const { rel, relBytes, full } of files) {
      const content = readFileSync(full);
      hNative = fnv1a64Entry(hNative, relBytes, content);
      if (needWeb && isWasmIncludedLocale(rel)) {
        hWeb = fnv1a64Entry(hWeb, relBytes, content);
      }
    }
    nativeHashes.set(id, hNative.toString(16).padStart(16, "0"));
    if (needWeb) {
      webHashes.set(id, hWeb.toString(16).padStart(16, "0"));
    }
  }

  if (!verM) {
    errors.push(`${dormantPath}: failed to parse \`const VERSION: u32\``);
  } else {
    const expectedVersion = Number.parseInt(verM[1], 10);
    const targets = [
      {
        label: "native",
        rel: "apps/desktop/src/plugin_host/runtime/prebaked_en.json",
        expectedIds: nativeIds,
        hashes: nativeHashes,
      },
      {
        label: "web",
        rel: "apps/desktop/assets/web-plugin-records-en.json",
        expectedIds: webIds,
        hashes: webHashes,
      },
    ];
    let checked = 0;
    const hashSummaries = [];
    for (const { label, rel, expectedIds, hashes } of targets) {
      const raw = readOptionalText(rel);
      if (raw === null) {
        errors.push(`${rel}: missing prebaked records file`);
        continue;
      }
      let data;
      try {
        data = JSON.parse(raw);
      } catch (err) {
        errors.push(`${rel}: invalid JSON (${err.message})`);
        continue;
      }
      if (!data || typeof data !== "object" || Array.isArray(data)) {
        errors.push(`${rel}: expected a JSON object`);
        continue;
      }
      if (data.version !== expectedVersion) {
        errors.push(
          `${rel}: version is ${JSON.stringify(data.version)}, expected ${expectedVersion} (${dormantPath} VERSION)`,
        );
        continue;
      }
      if (!data.plugins || typeof data.plugins !== "object" || Array.isArray(data.plugins)) {
        errors.push(`${rel}: expected a \`plugins\` JSON object`);
        continue;
      }
      checked++;
      if (label === "web" && !exclM) continue;
      const expectedSet = new Set(expectedIds);
      for (const id of Object.keys(data.plugins).sort(cmpUtf8)) {
        if (!expectedSet.has(id)) {
          errors.push(`${rel}: unexpected ${label} plugin entry "${id}" (not in expected plugin set)`);
        }
      }
      let matched = 0;
      for (const id of expectedIds) {
        if (!Object.hasOwn(data.plugins, id)) {
          errors.push(`${rel}: missing ${label} plugin entry "${id}" (present under plugins/${id}/)`);
          continue;
        }
        const rec = data.plugins[id];
        if (!rec || typeof rec !== "object" || Array.isArray(rec)) {
          errors.push(`${rel}: plugin "${id}" record must be a JSON object`);
          continue;
        }
        if (rec.locale !== "en") {
          errors.push(`${rel}: plugin "${id}" locale is ${JSON.stringify(rec.locale)}, expected "en"`);
        }
        const expectedHash = hashes.get(id);
        if (rec.hash !== expectedHash) {
          errors.push(
            `${rel}: plugin "${id}" ${label} hash is ${JSON.stringify(rec.hash)}, expected ${expectedHash} (drift vs plugins/${id}/)`,
          );
          continue;
        }
        if (rec.locale === "en") matched++;
      }
      hashSummaries.push(`${label} ${matched}/${expectedIds.length}`);
    }
    const hashSuffix = hashSummaries.length > 0 ? `, hashes ${hashSummaries.join(", ")}` : "";
    summaries.push(
      `prebaked records: ${checked}/${targets.length} match dormant::VERSION (${expectedVersion})${hashSuffix}`,
    );
  }
}

// ── 4. Plugin contract bindings: opencode-plugin-spec -- --check ──────────────

// The one step here that starts cargo, and so a compiler whenever the spec crate or its contract
// changed since its last run. OPENCODE_GUARDRAILS_NO_CARGO=1 skips it on a machine that must not
// compile; CI never sets it, so the check on a pull request's head always runs.
// Canonical SHA-256 of opencode-plugin-spec inputs/outputs (plus optional build.rs and
// rust-toolchain.toml), its sorted Cargo.lock closure, [workspace.package], and matched
// [workspace.dependencies]. Any mismatch/symlink/ambiguous lockfile runs `--check`.
const PLUGIN_SPEC_SHA256 = "b321edd786ac15aa9d2b0fc18477778bb4aaaec30a8935d3eb7f840745eafa26";
const PLUGIN_SPEC_PATHS = [
  "crates/opencode-plugin-spec/Cargo.toml",
  "crates/opencode-plugin-spec/build.rs",
  "crates/opencode-plugin-spec/contract.json",
  "crates/opencode-plugin-spec/docs/api.md",
  "crates/opencode-plugin-spec/src",
  "crates/opencode-plugin-runtime/src/generated",
  "plugins/opencode.d.ts",
  "plugins/plugin.schema.json",
  "plugins/tsconfig.json",
  "plugins/types/plugin.d.ts",
  "plugins/types/ui.d.ts",
  "rust-toolchain.toml",
];
const skipCargo = process.env.OPENCODE_GUARDRAILS_NO_CARGO === "1";

if (skipCargo) {
  console.log("  SKIP   step 4 skipped locally (plugin-spec check runs in CI)");
} else {
  const digest = hashPluginSpecDigest(root, "opencode-plugin-spec", PLUGIN_SPEC_PATHS);
  if (digest === PLUGIN_SPEC_SHA256) {
    summaries.push(`plugin spec: ok (sha256 ${digest.slice(0, 12)} unchanged)`);
  } else {
    const res = spawnSync("cargo", ["run", "-q", "-p", "opencode-plugin-spec", "--", "--check"], {
      cwd: root,
      encoding: "utf8",
      maxBuffer: 16 * 1024 * 1024,
    });
    if (res.error) {
      errors.push(`opencode-plugin-spec --check: failed to run cargo (${res.error.message})`);
    } else if (res.status !== 0) {
      const detail = (res.stderr || res.stdout || "").trim().replace(/\r?\n/g, " | ");
      errors.push(`opencode-plugin-spec --check failed (exit ${res.status}): ${detail}`);
    } else {
      const out = (res.stdout || "").trim();
      const hint = digest ? ` (update PLUGIN_SPEC_SHA256 to ${digest} to skip cargo)` : "";
      summaries.push(`plugin spec: ${out || "ok"}${hint}`);
    }
  }
}

// ── Report ────────────────────────────────────────────────────────────────────

for (const s of summaries) console.log(`  INFO   ${s}`);
if (errors.length > 0) {
  for (const e of errors) console.error(`  ERROR  ${e}`);
  console.error(`tables check: ${errors.length} error(s)`);
  process.exit(1);
}

console.log(skipCargo ? "tables check: ok for 3 of 4 steps (step 4 not run)" : "tables check: ok");
