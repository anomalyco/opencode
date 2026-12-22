// Checks that every external open goes through `crates/harness-log` (`harness_log::open_url`,
// `harness_log::reveal`), so a proof run that records external opens never opens the person's browser
// or file manager from a call site that forgot to record. The same rule is in `clippy.toml`
// (`disallowed-methods`); this check runs it in PR CI without compiling.
// Flags, outside the wrappers: a method call `.open_url(` / `.open_url_same_tab(`; any path to them
// (`Tx::open_url(tx, …)`, `rune::Tx::open_url` passed as a value) other than `harness_log::open_url`;
// and any use of `reveal_in_file_manager`. String literals and comments are not code and are skipped.
// Runs on Bun or Node >= 18. Usage: node scripts/guardrails/external-open.mjs
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { gitLsFiles, isMain } from "./rust-scan.mjs";

const defaultRoot = join(fileURLToPath(new URL("../..", import.meta.url)));

// The wrappers themselves, and the definition of `reveal_in_file_manager`.
const ALLOWED = ["crates/harness-log/", "crates/browser-policy/"];
const accepts = (f) => !ALLOWED.some((p) => f.startsWith(p));
const RULES = [
  { re: /\.\s*open_url(_same_tab)?\s*\(/, use: "harness_log::open_url(tx, url)" },
  { re: /(?<!\bharness_log\s*)::\s*open_url(_same_tab)?\b/, use: "harness_log::open_url(tx, url)" },
  { re: /\breveal_in_file_manager\b/, use: "harness_log::reveal(path)" },
];

// The line's code only: string and char literals emptied, then a `//` comment cut off.
function code(line) {
  return line
    .replace(/r(#*)"[\s\S]*?"\1/g, '""')
    .replace(/"(\\.|[^"\\])*"/g, '""')
    .replace(/'(\\.|[^'\\])'/g, "''")
    .replace(/\/\/.*$/, "");
}

export function createExternalOpenCheck({ log = console.log, error = console.error } = {}) {
  let found = 0;
  return {
    accepts,
    visit(f, text, shared) {
      if (!accepts(f)) return;
      // Sound pre-filter: all RULES are case-sensitive and require one of these literals, and
      // inline `/*...*/` comments are replaced with `" "` (preserving Rust token boundaries).
      if (!text.includes("open_url") && !text.includes("reveal_in_file_manager")) return;
      const lines = shared ? shared.getLines() : text.split(/\r?\n/);
      let block = false;
      for (let i = 0; i < lines.length; i++) {
        let line = lines[i];
        if (block) {
          const end = line.indexOf("*/");
          if (end < 0) continue;
          line = line.slice(end + 2);
          block = false;
        }
        let c = code(line);
        for (let open = c.indexOf("/*"); open >= 0; open = c.indexOf("/*", open + 1)) {
          const close = c.indexOf("*/", open + 2);
          if (close < 0) {
            block = true;
            c = c.slice(0, open);
            break;
          }
          c = `${c.slice(0, open)} ${c.slice(close + 2)}`;
        }
        const rule = RULES.find((r) => r.re.test(c));
        if (!rule) continue;
        error(`  ERROR  ${f}:${i + 1}  call ${rule.use} instead, so a proof run records it: ${line.trim().replace(/\s+/g, " ")}`);
        found++;
      }
    },
    finish() {
      log(`external open: errors: ${found}`);
      return found > 0 ? 1 : 0;
    },
  };
}

export function runExternalOpen(options = {}) {
  const root = options.root ?? defaultRoot;
  const check = createExternalOpenCheck(options);
  for (const f of gitLsFiles(root, "apps/*.rs", "crates/*.rs", "features/*.rs")) {
    if (!accepts(f)) continue;
    let text;
    try { text = readFileSync(join(root, f), "utf8"); } catch (err) { if (err?.code === "ENOENT") continue; throw err; }
    check.visit(f, text);
  }
  return check.finish();
}

if (isMain(import.meta.url)) {
  const status = runExternalOpen();
  if (status) process.exit(status);
}
