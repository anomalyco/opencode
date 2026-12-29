// Checks that every HTTPS request and `wss://` socket trusts the roots `crates/net-trust` gives it (the
// compiled-in list and the operating system's store), so a network that inspects TLS with a company root
// in the system store works for every path, as it does in Desktop. Flags, outside the allowed files: a ureq agent not
// started from `net_trust::agent_config()` (`Agent::config_builder()`, `Agent::new_with_defaults`,
// `Agent::new_with_config`, `Agent::from`, ureq's default agent `ureq::get(…)` and the like), an
// `agent_config*` builder not paired with `net_trust::build_agent(…)` or `net_trust::connector_for(…)`,
// a hand-made `RootCerts`, and a WebSocket opened with the library's own roots
// (`tungstenite::connect(…)`, `tungstenite::client_tls(…)`, or `client_tls_with_config(…)` without
// `net_trust::rustls_client_config()` on the same line).
// String literals and comments are not code and are skipped.
// Runs on Bun or Node >= 18. Usage: node scripts/guardrails/net-trust.mjs
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { gitLsFiles, isMain } from "./rust-scan.mjs";

const defaultRoot = join(fileURLToPath(new URL("../..", import.meta.url)));

// The constructor itself; the browser shim (a page's requests are the browser's); and a build
// script's download at build time, not a request of the app.
const ALLOWED = ["crates/net-trust/", "crates/ureq-web/", "crates/terminal/build_support.rs"];
const accepts = (f) => !ALLOWED.some((p) => f.startsWith(p));
const RULES = [
  { re: /\bAgent\s*::\s*(config_builder|new_with_defaults|new_with_config|from)\s*\(/, use: "net_trust::agent_config() with net_trust::build_agent() or net_trust::connector_for()" },
  { re: /\bureq\s*::\s*(get|post|put|patch|delete|head|request|run)\s*\(/, use: "an agent from net_trust::build_agent(net_trust::agent_config()...build())" },
  { re: /\bRootCerts\s*::/, use: "net_trust::agent_config() with net_trust::build_agent() or net_trust::connector_for()" },
  { re: /\bnet_trust\s*::\s*tls_config\s*\(/, use: "net_trust::agent_config() with net_trust::build_agent() or net_trust::connector_for()" },
  { re: /\btungstenite\s*::\s*(connect|client_tls)\s*\(/, use: "client_tls_with_config(…, net_trust::rustls_client_config().map(tungstenite::Connector::Rustls))" },
  { re: /\bclient_tls_with_config\s*\((?![^\n]*net_trust\s*::\s*rustls_client_config)/, use: "net_trust::rustls_client_config() as its connector" },
];
const AGENT_CONFIG_RE = /\bnet_trust\s*::\s*agent_config(?:_for)?\s*\(/;
const SHARED_CONNECTOR_RE = /\bnet_trust\s*::\s*(build_agent|connector_for)\s*\(/;
const AGENT_COLON_OR_CMT_RE = /\bAgent[^\S\r\n]*(?:::|\/\*)/;

// The line's code only: string and char literals emptied, then a `//` comment cut off.
function code(line) {
  return line
    .replace(/r(#*)"[\s\S]*?"\1/g, '""')
    .replace(/"(\\.|[^"\\])*"/g, '""')
    .replace(/'(\\.|[^'\\])'/g, "''")
    .replace(/\/\/.*$/, "");
}

export function createNetTrustCheck({ log = console.log, error = console.error } = {}) {
  let found = 0;
  return {
    accepts,
    visit(f, text, shared) {
      if (!accepts(f)) return;
      // Sound pre-filter: inline `/*...*/` comments become `" "` (preserving token boundaries) and
      // regexes allow whitespace around `::`, so match bare identifiers plus `::` without requiring
      // contiguity; `Agent` is common in non-TLS code so require same-line `::` or `/*` after it.
      const hasNetIdent =
        text.includes("ureq") ||
        text.includes("RootCerts") ||
        text.includes("net_trust") ||
        text.includes("tungstenite") ||
        (text.includes("Agent") && AGENT_COLON_OR_CMT_RE.test(text));
      if (!text.includes("client_tls_with_config") && !(hasNetIdent && text.includes("::"))) {
        return;
      }
      const lines = shared ? shared.getLines() : text.split(/\r?\n/);
      const stripped = [];
      let block = false;
      for (let i = 0; i < lines.length; i++) {
        let line = lines[i];
        if (block) {
          const end = line.indexOf("*/");
          if (end < 0) {
            stripped.push("");
            continue;
          }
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
        stripped.push(c);
        const rule = RULES.find((r) => r.re.test(c));
        if (rule) {
          error(`  ERROR  ${f}:${i + 1}  use ${rule.use}, so the system store's roots are trusted too: ${line.trim().replace(/\s+/g, " ")}`);
          found++;
        }
      }
      // Every `net_trust::agent_config*` builder must be finalized via `net_trust::build_agent` or
      // `net_trust::connector_for` so it shares the deduplicated `rustls::ClientConfig` (never `.into()`).
      for (let i = 0; i < stripped.length; i++) {
        if (!AGENT_CONFIG_RE.test(stripped[i])) continue;
        const lo = Math.max(0, i - 2);
        const hi = Math.min(stripped.length - 1, i + 25);
        let paired = false;
        for (let j = lo; j <= hi; j++) {
          if (SHARED_CONNECTOR_RE.test(stripped[j])) {
            paired = true;
            break;
          }
        }
        if (!paired) {
          error(`  ERROR  ${f}:${i + 1}  pair net_trust::agent_config*() with net_trust::build_agent() or net_trust::connector_for(): ${lines[i].trim().replace(/\s+/g, " ")}`);
          found++;
        }
      }
    },
    finish() {
      log(`net trust: errors: ${found}`);
      return found > 0 ? 1 : 0;
    },
  };
}

export function runNetTrust(options = {}) {
  const root = options.root ?? defaultRoot;
  const check = createNetTrustCheck(options);
  for (const f of gitLsFiles(root, "apps/*.rs", "crates/*.rs", "features/*.rs")) {
    if (!accepts(f)) continue;
    let text;
    try { text = readFileSync(join(root, f), "utf8"); } catch (err) { if (err?.code === "ENOENT") continue; throw err; }
    check.visit(f, text);
  }
  return check.finish();
}

if (isMain(import.meta.url)) {
  const status = runNetTrust();
  if (status) process.exit(status);
}
