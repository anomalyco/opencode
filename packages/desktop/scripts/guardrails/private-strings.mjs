// Prevents private machine hostnames, tailnet literals, CGNAT/Tailscale IPv4 literals, personal
// `/Users/<name>` or `C:\Users\<name>` paths, and machine-specific `hostname` guards from landing
// in script, config, and TypeScript/JavaScript files (`*.sh`, `*.json`, `*.jsonl`, `*.ts`, `*.tsx`,
// `*.mjs`, `*.cjs`, `*.js`, `*.ps1`, `*.py`, and extensionless scripts under `scripts/` or `*/scripts/`).
//
// Allowed generic placeholders:
//   - `*.example.ts.net` (per AGENTS.md convention)
//   - `/Users/demo`, `/Users/runner`, `/Users/Shared`, `C:\Users\Public`, `C:\Users\Default`,
//     `C:\Users\runneradmin` (fixture data, CI runners, OS shared/default dirs)
//
// Runs on Bun or Node >= 18. Usage: node scripts/guardrails/private-strings.mjs
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { gitLsFiles, gitPrefix } from "./rust-scan.mjs";

const root = join(fileURLToPath(new URL("../..", import.meta.url)));
const SELF = "scripts/guardrails/private-strings.mjs";

const SKIP_DIR_RE = /^(?:vendor|target|captures|node_modules)\/|\/(?:node_modules|target)\//;
const TARGET_FILE_RE = /\.(?:sh|json|jsonl|ts|tsx|mjs|cjs|js|ps1|py)$|(?:^|\/)scripts\/[^/]+$/;
const NON_SCRIPT_ASSET_RE = /\.(?:txt|profdata|png|icns|ico|ttf|otf|wav|woff2)$/;
const DATA_FILE_RE = /\.(?:json|jsonl)$/;

const ALLOWED_USER_DIRS = new Set(["demo", "runner", "shared", "public", "default", "runneradmin"]);

// 1. Tailnet hostnames (`<host>.ts.net`, except `*.example.ts.net`).
const TAILNET_RE = /\b[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.ts\.net\b/gi;

// 2. CGNAT / Tailscale `100.64.0.0/10` IPv4 literals (`100.64.0.0` - `100.127.255.255`, excluding `100.64.0.0/10` CIDR prose).
const CGNAT_IPV4_RE =
  /(?<![.\d])100\.(?:6[4-9]|[7-9][0-9]|1[01][0-9]|12[0-7])\.(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)(?![.\d]|\/10\b)/g;

// 3. Personal `/Users/<name>` or `C:\Users\<name>` home paths.
const USERS_PATH_RE =
  /(?:(?<![A-Za-z0-9_.-])\/Users\/|\b[A-Za-z]:(?:\/|\\+)[Uu]sers(?:\/|\\+))([A-Za-z0-9_][A-Za-z0-9._-]*)(?![A-Za-z0-9._$%{-])/g;

// 4. Machine-specific `hostname` / host-identity checks across shell, JS/TS, Python, and PowerShell.
const HOSTNAME_SCUTIL_RE = /\bscutil\s+--get\s+(?:ComputerName|LocalHostName|HostName)\b/;
const HOSTNAME_DOLLAR_SUBST_RE =
  /\$\(\s*(?:(?:\/usr\/bin\/|\/bin\/)?hostname(?:\.exe)?(?:\s+-[A-Za-z0-9-]+)*|(?:\/usr\/bin\/|\/bin\/)?uname\s+-n)\s*\)/;
const HOSTNAME_SH_GUARD_RE =
  /`\s*(?:(?:\/usr\/bin\/|\/bin\/)?hostname(?:\s+-[A-Za-z0-9-]+)*|(?:\/usr\/bin\/|\/bin\/)?uname\s+-n)\s*`|\bcase\s+(?:\\?["'])?\$(?:HOST(?:NAME)?\b|\{HOST(?:NAME)?(?::?[-+?][^}]*)?\})(?:\\?["'])?\s+in\b|\[\[?\s*(?:!\s+)?(?:\\?["'])?\$(?:HOST(?:NAME)?\b|\{HOST(?:NAME)?(?::?[-+?][^}]*)?\})(?:\\?["'])?\s*(?:==|!=|=~|=)/;
const HOSTNAME_SH_CMD_RE =
  /(?:^|[;|&(])\s*(?:(?:if|elif)\s+)?(?:!\s*)?(?:\/usr\/bin\/|\/bin\/)?(?:hostname(?:\s+-[A-Za-z0-9-]+)*|uname\s+-n)\s*(?:$|[|;&><)])/;
const JS_OS_IMPORT_RE = /\b(?:from|require\s*\()\s*["'](?:node:)?os["']/;
const HOSTNAME_JS_RE =
  /\bos\.hostname\s*\(\s*\)|\bimport\s*\{[^}]*\bhostname\b[^}]*\}\s*from\s*["'](?:node:)?os["']|\{[^}]*\bhostname\b[^}]*\}\s*=\s*require\s*\(\s*["'](?:node:)?os["']\s*\)|\b(?:process|Bun)\.env\.HOSTNAME\b|\b(?:spawn|spawnSync|exec|execSync|execFile|execFileSync)\s*\(\s*\[?\s*["'](?:\/usr\/bin\/|\/bin\/)?hostname(?:\.exe)?(?:\s+-[A-Za-z0-9-]+)*["']|\$`\s*hostname\b/;
const HOSTNAME_JS_BARE_CALL_RE = /(?<![.\w$])hostname\s*\(\s*\)/;
const HOSTNAME_PY_RE = /\bsocket\.gethostname\s*\(|\bplatform\.node\s*\(|\.nodename\b/;
const HOSTNAME_PS1_RE =
  /\$env:COMPUTERNAME\b|\[\s*(?:System\.)?Net\.Dns\s*\]::GetHostName\s*\(|\[\s*(?:System\.)?Environment\s*\]::MachineName\b|(?:^|[;|&(=])\s*hostname(?:\.exe)?\s*(?:$|[|;&)])/i;

// Sound file-level pre-filters: every rule above requires at least one matching token,
// and `stripLineComment` only returns a prefix of a line (never splicing characters).
const DATA_PREFILTER_RE = /\.ts\.net|100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.|users[/\\]/i;
const SERS_SLASH = Buffer.from("sers/");
const SERS_BACK = Buffer.from("sers\\");
const CGNAT_PFX = Buffer.from("100.");
const TS_LL = Buffer.from(".ts.");
const TS_UU = Buffer.from(".TS.");
const TS_UL = Buffer.from(".Ts.");
const TS_LU = Buffer.from(".tS.");

// Sound ASCII pre-check on raw UTF-8 `.json`/`.jsonl` bytes: every data rule is a non-Unicode JS
// RegExp (no `/u`, so Unicode characters like `İ`/`ſ` never fold to ASCII) requiring `sers/`,
// `sers\`, `100.`, or an ASCII case variant of `.ts.`, and UTF-8 multibyte bytes are all >= 0x80.
function mayMatchDataBuf(buf) {
  return (
    buf.includes(SERS_SLASH) ||
    buf.includes(SERS_BACK) ||
    buf.includes(CGNAT_PFX) ||
    buf.includes(TS_LL) ||
    buf.includes(TS_UU) ||
    buf.includes(TS_UL) ||
    buf.includes(TS_LU)
  );
}

function readOptional(full, encoding) {
  try {
    return encoding ? readFileSync(full, encoding) : readFileSync(full);
  } catch (err) {
    if (err?.code === "ENOENT") return null;
    throw err;
  }
}
const PS1_PREFILTER_RE = /computername|hostname|machinename/i;

function mayMatchScript(text, isShell, isJsTs, isPy, isPs1) {
  if (DATA_PREFILTER_RE.test(text)) return true;
  if (text.includes("hostname") || text.includes("scutil")) return true;
  if ((!isJsTs || isShell) && text.includes("uname")) return true;
  if (isShell && (text.includes("$HOST") || text.includes("${HOST"))) return true;
  if (isJsTs && text.includes("HOSTNAME")) return true;
  if (isPy && (text.includes("platform.node") || text.includes(".nodename"))) return true;
  return isPs1 && PS1_PREFILTER_RE.test(text);
}

function findRegexEnd(line, start) {
  let inClass = false;
  for (let j = start + 1; j < line.length; j++) {
    const c = line[j];
    if (c === "\\") {
      j++;
      continue;
    }
    if (c === "[") inClass = true;
    else if (c === "]") inClass = false;
    else if (c === "/" && !inClass) return j;
  }
  return -1;
}

function stripLineComment(line, mode) {
  let quote = "";
  let prevNonSpace = "";
  const esc = mode === "ps1" ? "`" : "\\";
  for (let i = 0; i < line.length; i++) {
    const ch = line[i];
    if (quote) {
      if (ch === esc && (quote !== "'" || mode === "slash" || mode === "py")) {
        i++;
        continue;
      }
      if (ch === quote) quote = "";
      continue;
    }
    if (ch === '"' || ch === "'" || (mode === "slash" && ch === "`")) {
      quote = ch;
      prevNonSpace = ch;
      continue;
    }
    if (mode === "slash") {
      if (ch === "/" && line[i + 1] === "/") {
        return line.slice(0, i);
      }
      if (ch === "/" && (!prevNonSpace || /[=(,[!&|?:;{}~^+*%<>-]/.test(prevNonSpace))) {
        const end = findRegexEnd(line, i);
        if (end > i) {
          i = end;
          prevNonSpace = "/";
          continue;
        }
      }
    } else if (ch === "#") {
      if (mode === "py" || mode === "ps1" || i === 0 || /[\s;|&()]/.test(line[i - 1])) {
        return line.slice(0, i);
      }
    }
    if (!/\s/.test(ch)) prevNonSpace = ch;
  }
  return line;
}

const allFiles = gitLsFiles(root, "--cached", "--others", "--exclude-standard");

const targetFiles = allFiles
  .filter(
    (f) =>
      f !== SELF &&
      !SKIP_DIR_RE.test(f) &&
      TARGET_FILE_RE.test(f) &&
      !NON_SCRIPT_ASSET_RE.test(f),
  )
  .sort();

const gh = process.env.GITHUB_ACTIONS === "true";
const ghPrefix = gh ? gitPrefix(root) : "";
let scanned = 0;
let errors = 0;

function report(file, lineNo, kind, matched, detail, rawLine) {
  const compact = rawLine.trim().replace(/\s+/g, " ").slice(0, 160);
  const msg = `[${kind}] ${detail} (${matched}): ${compact}`;
  console.error(`  ERROR  ${file}:${lineNo}  ${msg}`);
  if (gh) console.log(`::error file=${ghPrefix}${file},line=${lineNo}::${msg}`);
  errors++;
}

function emitOnce(seen, file, lineNo, kind, matched, detail, rawLine) {
  const key = kind === "hostname-guard" ? kind : `${kind}|${matched}`;
  if (seen === null) seen = new Set();
  else if (seen.has(key)) return seen;
  seen.add(key);
  report(file, lineNo, kind, matched, detail, rawLine);
  return seen;
}

for (const file of targetFiles) {
  const full = join(root, file);
  const isData = DATA_FILE_RE.test(file);
  let text;
  if (isData) {
    const buf = readOptional(full);
    if (buf === null) continue;
    scanned++;
    if (!mayMatchDataBuf(buf)) continue;
    text = buf.toString("utf8");
    if (!DATA_PREFILTER_RE.test(text)) continue;
  } else {
    text = readOptional(full, "utf8");
    if (text === null) continue;
    scanned++;
  }
  const isShell = !isData && (file.endsWith(".sh") || /^#!.*\b(?:sh|bash|zsh)\b/.test(text));
  const isJsTs = !isData && (/\.(?:ts|tsx|mjs|cjs|js)$/.test(file) || /^#!.*\b(?:node|bun|deno|tsx)\b/.test(text));
  const isPy = !isData && (file.endsWith(".py") || /^#!.*\bpython[0-9.]*\b/.test(text));
  const isPs1 = !isData && (file.endsWith(".ps1") || /^#!.*\b(?:pwsh|powershell)\b/i.test(text));
  if (!isData && !mayMatchScript(text, isShell, isJsTs, isPy, isPs1)) continue;
  const isSlashComment = !isData && (isJsTs || /\.(?:swift|c|cc|cpp|h|rs|go|java|kt)$/.test(file));
  const commentMode = isSlashComment ? "slash" : isPy ? "py" : isPs1 ? "ps1" : "hash";
  const hasOsImport = isJsTs && JS_OS_IMPORT_RE.test(text);

  const lines = text.split(/\r?\n/);
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const lineNo = i + 1;
    let seenOnLine = null;

    for (const m of line.matchAll(TAILNET_RE)) {
      const host = m[0];
      if (/(?:^|\.)example\.ts\.net$/i.test(host)) continue;
      seenOnLine = emitOnce(seenOnLine, file, lineNo, "tailnet", host, "do not commit private *.ts.net hostnames (use *.example.ts.net for placeholders)", line);
    }

    for (const m of line.matchAll(CGNAT_IPV4_RE)) {
      seenOnLine = emitOnce(seenOnLine, file, lineNo, "cgnat-ip", m[0], "do not commit Tailscale/CGNAT 100.64.0.0/10 IP literals", line);
    }

    for (const m of line.matchAll(USERS_PATH_RE)) {
      const user = m[1];
      if (ALLOWED_USER_DIRS.has(user.toLowerCase())) continue;
      seenOnLine = emitOnce(seenOnLine, file, lineNo, "personal-path", m[0], "do not commit personal /Users/<name> home paths (use $HOME, ~, or /Users/demo)", line);
    }

    if (isData) continue;

    const noComment = lineNo === 1 && line.startsWith("#!") ? "" : stripLineComment(line, commentMode);
    if (!noComment.trim()) continue;

    const scutilM = noComment.match(HOSTNAME_SCUTIL_RE);
    if (scutilM) {
      seenOnLine = emitOnce(seenOnLine, file, lineNo, "hostname-guard", scutilM[0].trim(), "do not branch on or query machine hostnames in scripts", line);
    }
    if (!isJsTs) {
      const substM = noComment.match(HOSTNAME_DOLLAR_SUBST_RE);
      if (substM) {
        seenOnLine = emitOnce(seenOnLine, file, lineNo, "hostname-guard", substM[0].trim(), "do not branch on or query machine hostnames in scripts", line);
      }
    }
    if (isShell) {
      const guardM = noComment.match(HOSTNAME_SH_GUARD_RE);
      if (guardM) {
        seenOnLine = emitOnce(seenOnLine, file, lineNo, "hostname-guard", guardM[0].trim(), "do not branch on or query machine hostnames in scripts", line);
      }
      const shM = noComment.match(HOSTNAME_SH_CMD_RE);
      if (shM) {
        seenOnLine = emitOnce(seenOnLine, file, lineNo, "hostname-guard", shM[0].trim(), "do not invoke machine hostname checks in shell scripts", line);
      }
    }
    if (isJsTs) {
      const jsM = noComment.match(HOSTNAME_JS_RE) || (hasOsImport && noComment.match(HOSTNAME_JS_BARE_CALL_RE));
      if (jsM) {
        seenOnLine = emitOnce(seenOnLine, file, lineNo, "hostname-guard", jsM[0].trim(), "do not query machine hostnames in JS/TS scripts", line);
      }
    }
    if (isPy) {
      const pyM = noComment.match(HOSTNAME_PY_RE);
      if (pyM) {
        seenOnLine = emitOnce(seenOnLine, file, lineNo, "hostname-guard", pyM[0].trim(), "do not query machine hostnames in Python scripts", line);
      }
    }
    if (isPs1) {
      const psM = noComment.match(HOSTNAME_PS1_RE);
      if (psM) {
        seenOnLine = emitOnce(seenOnLine, file, lineNo, "hostname-guard", psM[0].trim(), "do not query machine hostnames in PowerShell scripts", line);
      }
    }
  }
}

console.log(`private strings: ${scanned} files checked, errors: ${errors}`);
if (errors > 0) process.exit(1);
