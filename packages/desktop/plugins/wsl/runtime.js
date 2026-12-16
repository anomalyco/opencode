// WSL's commands and what they print (Desktop's `runtime.ts`, `remote-cli.ts`): `wsl.exe`'s
// arguments, the scripts run inside a distro, and the parsers for `--list --verbose`,
// `--list --online` and `opencode --version`.

const runtime = {};

// How long a `wsl.exe` command may take: long enough for a cold start, short enough to fail
// fast on a wedged distro.
runtime.TIMEOUT = 20;
// Installs (WSL, a distro, OpenCode).
runtime.INSTALL_TIMEOUT = 15 * 60;
// How long a started server has to answer `/api/info`.
runtime.HEALTH_TIMEOUT = 30;

// `wslArgs`: `--exec` runs the command itself; `--` would hand it to the distro's shell, which
// expands `$VAR` before `sh -lc` runs the script.
runtime.inDistro = function inDistro(args, distro) {
    const out = [];
    if (distro) {
        out.push("-d", distro);
    }
    out.push("--exec", ...args);
    return out;
};

runtime.sh = function sh(script, distro) {
    return runtime.inDistro(["sh", "-lc", script], distro);
};

// Single quotes for a POSIX shell.
runtime.quote = function quote(value) {
    return "'" + value.replace(/'/g, "'\"'\"'") + "'";
};

// Format-split sentinel so shell startup echoing the command line cannot forge a match.
const PATH_PROBE_CMD = "printf '\\n__OC_%s__=%s\\n' PATH \"$PATH\"";
const FISH_PATH_PROBE_CMD = "printf '\\n__OC_%s__=%s\\n' PATH (string join : -- $PATH)";

// Extracts string entries from the top-level `"env"` object of `service.json` as NUL-delimited
// `KEY=VALUE` records. Emits nothing on missing, non-object, or malformed JSON.
const SERVICE_ENV_PY = [
    "import json, sys",
    "try:",
    '    data = json.loads(sys.stdin.buffer.read().decode("utf-8"))',
    '    env = data.get("env") if isinstance(data, dict) else None',
    "    if isinstance(env, dict):",
    "        out = bytearray()",
    "        for k, v in env.items():",
    '            if isinstance(k, str) and isinstance(v, str) and "\\0" not in k and "\\0" not in v:',
    '                out.extend((k + "=" + v + "\\0").encode("utf-8"))',
    "        sys.stdout.buffer.write(out)",
    "except Exception:",
    "    pass",
].join("\n");

const SERVICE_ENV_NODE = [
    'const fs = require("fs");',
    "try {",
    '  const d = JSON.parse(fs.readFileSync(0, "utf8"));',
    '  const e = d && typeof d === "object" && !Array.isArray(d) ? d.env : null;',
    '  if (e && typeof e === "object" && !Array.isArray(e)) {',
    '    let out = "";',
    "    for (const [k, v] of Object.entries(e)) {",
    '      if (typeof v === "string" && !k.includes("\\0") && !v.includes("\\0")) out += k + "=" + v + "\\0";',
    "    }",
    "    process.stdout.write(out);",
    "  }",
    "} catch {}",
].join("\n");

const SERVICE_ENV_JQ =
    'if length == 1 and (.[0] | type) == "object" and (.[0].env | type) == "object" then .[0].env | to_entries[] | select((.value | type) == "string") | select((.key | contains("\\u0000") | not) and (.value | contains("\\u0000") | not)) | "\\(.key)=\\(.value)\\u0000" else empty end';

// POSIX-awk fallback for minimal distros without python3, node, or jq. Run under LC_ALL=C so
// `%c` emits raw UTF-8 bytes consistently across gawk, mawk, nawk, and busybox awk. Buffers
// entries until the full root JSON object validates so truncated or malformed files emit nothing.
const SERVICE_ENV_AWK = [
    '{ s = s (NR > 1 ? "\\n" : "") $0 }',
    "function ws() { while (p <= n && substr(s, p, 1) ~ /[ \\t\\r\\n]/) p++ }",
    'function hx(c) { return index("0123456789abcdef", tolower(c)) - 1 }',
    "function h4(  a, b, d, f) {",
    "  if (p + 3 > n) return -1",
    "  a = hx(substr(s, p, 1)); b = hx(substr(s, p + 1, 1))",
    "  d = hx(substr(s, p + 2, 1)); f = hx(substr(s, p + 3, 1))",
    "  if (a < 0 || b < 0 || d < 0 || f < 0) return -1",
    "  p += 4; return a * 4096 + b * 256 + d * 16 + f",
    "}",
    "function u8(cp) {",
    '  if (cp < 128) return sprintf("%c", cp)',
    '  if (cp < 2048) return sprintf("%c%c", 192 + int(cp / 64), 128 + (cp % 64))',
    '  if (cp < 65536) return sprintf("%c%c%c", 224 + int(cp / 4096), 128 + (int(cp / 64) % 64), 128 + (cp % 64))',
    '  return sprintf("%c%c%c%c", 240 + int(cp / 262144), 128 + (int(cp / 4096) % 64), 128 + (int(cp / 64) % 64), 128 + (cp % 64))',
    "}",
    "function rs(  c, e, u, v) {",
    '  if (p > n || substr(s, p, 1) != "\\"") return 0',
    '  p++; tok = ""; zn = 0',
    "  while (p <= n) {",
    "    c = substr(s, p, 1); p++",
    '    if (c == "\\"") return 1',
    '    if (c == "\\n" || c == "\\r") return 0',
    '    if (c == "\\\\") {',
    "      if (p > n) return 0",
    "      e = substr(s, p, 1); p++",
    '      if (e == "\\"" || e == "\\\\" || e == "/") tok = tok e',
    '      else if (e == "b") tok = tok "\\b"',
    '      else if (e == "f") tok = tok "\\f"',
    '      else if (e == "n") tok = tok "\\n"',
    '      else if (e == "r") tok = tok "\\r"',
    '      else if (e == "t") tok = tok "\\t"',
    '      else if (e == "u") {',
    "        u = h4(); if (u < 0) return 0",
    "        if (u >= 55296 && u <= 56319) {",
    '          if (p + 1 > n || substr(s, p, 2) != "\\\\u") return 0',
    "          p += 2; v = h4(); if (v < 56320 || v > 57343) return 0",
    "          u = 65536 + (u - 55296) * 1024 + (v - 56320)",
    "        } else if (u >= 56320 && u <= 57343) return 0",
    "        if (u == 0) zn = 1; else tok = tok u8(u)",
    "      } else return 0",
    "    } else tok = tok c",
    "  }",
    "  return 0",
    "}",
    "function sk(  c) {",
    "  ws(); if (p > n) return 0",
    "  c = substr(s, p, 1)",
    '  if (c == "\\"") return rs()',
    '  if (c == "{" || c == "[") {',
    '    p++; ws(); if (substr(s, p, 1) == (c == "{" ? "}" : "]")) { p++; return 1 }',
    "    while (1) {",
    '      if (c == "{") { ws(); if (!rs()) return 0; ws(); if (substr(s, p, 1) != ":") return 0; p++ }',
    "      if (!sk()) return 0",
    '      ws(); if (substr(s, p, 1) == (c == "{" ? "}" : "]")) { p++; return 1 }',
    '      if (substr(s, p, 1) != ",") return 0',
    "      p++",
    "    }",
    "  }",
    '  if (substr(s, p, 4) == "true" || substr(s, p, 4) == "null") { p += 4; return 1 }',
    '  if (substr(s, p, 5) == "false") { p += 5; return 1 }',
    "  if (match(substr(s, p), /^-?(0|[1-9][0-9]*)(\\.[0-9]+)?([eE][+-]?[0-9]+)?/)) { p += RLENGTH; return 1 }",
    "  return 0",
    "}",
    "function pe(  k, kz) {",
    '  m = 0; p++; ws(); if (substr(s, p, 1) == "}") { p++; return 1 }',
    "  while (1) {",
    '    ws(); if (!rs()) return 0; k = tok; kz = zn',
    '    ws(); if (substr(s, p, 1) != ":") return 0; p++; ws()',
    '    if (substr(s, p, 1) == "\\"") { if (!rs()) return 0; if (!kz && !zn) { m++; ks[m] = k; vs[m] = tok } }',
    "    else if (!sk()) return 0",
    '    ws(); if (substr(s, p, 1) == "}") { p++; return 1 }',
    '    if (substr(s, p, 1) != ",") return 0; p++',
    "  }",
    "}",
    "END {",
    '  n = length(s); p = 1; m = 0; ws(); if (substr(s, p, 1) != "{") exit 0',
    '  p++; ws(); if (substr(s, p, 1) == "}") { p++ } else {',
    "    while (1) {",
    '      ws(); if (!rs()) exit 0; rk = tok',
    '      ws(); if (substr(s, p, 1) != ":") exit 0; p++; ws()',
    '      if (rk == "env" && !zn) m = 0',
    '      if (rk == "env" && !zn && substr(s, p, 1) == "{") { if (!pe()) exit 0 } else if (!sk()) exit 0',
    '      ws(); if (substr(s, p, 1) == "}") { p++; break }',
    '      if (substr(s, p, 1) != ",") exit 0; p++',
    "    }",
    "  }",
    "  ws(); if (p <= n) exit 0",
    '  for (i = 1; i <= m; i++) printf "%s=%s%c", ks[i], vs[i], 0',
    "}",
].join("\n");

// The CLI's path: PATH first (skipping Windows `/mnt/*` mounts), then standard user bin dirs.
runtime.DISCOVER_SCRIPT = [
    "cli=$(command -v opencode 2>/dev/null || true)",
    'case "$cli" in /mnt/*) cli="" ;; /*) [ -f "$cli" ] && [ -x "$cli" ] || cli="" ;; *) cli="" ;; esac',
    'if [ -n "${HOME:-}" ]; then',
    '  for candidate in "$HOME/.opencode/bin/opencode" "$HOME/.local/bin/opencode" "$HOME/.bun/bin/opencode"; do',
    '    if [ -z "$cli" ] && [ -f "$candidate" ] && [ -x "$candidate" ]; then cli="$candidate"; fi',
    "  done",
    "fi",
    'if [ -n "$cli" ]; then printf \'%s\\n\' "$cli"; fi',
    "",
].join("\n");

runtime.versionScript = function versionScript(command) {
    return `if [ -x ${command} ]; then ${command} --version 2>/dev/null || true; fi\n`;
};

function validVersion(version) {
    return version === "local" || (/^\d/.test(version) && /^[A-Za-z0-9.+-]+$/.test(version));
}

// The managed CLI installer, which also puts it on the shell's PATH, then a check that what it
// installed runs.
runtime.installScript = function installScript(version) {
    if (!validVersion(version)) {
        return null;
    }
    return (
        "set -eu\ncurl -fsSL https://raw.githubusercontent.com/anomalyco/opencode/v2/install | bash -s -- --version " +
        runtime.quote(version) +
        '\n"$HOME/.opencode/bin/opencode" --version >/dev/null\n'
    );
};

// The server's script: bounded login-shell PATH probe (merged ahead of inherited PATH and
// deduplicated), standard user bin dirs, Windows `/mnt/*` stripped, saved `opencode service set
// env` applied before loopback `NO_PROXY`/`no_proxy` merge and sidecar-authoritative overrides,
// then `serve` on `port`.
runtime.sidecarScript = function sidecarScript(opencode, password, port, packaged) {
    const serviceFile = packaged ? "service.json" : "service-local.json";
    return [
        "set -euo pipefail",
        'cd "${HOME:-/}" || cd /',
        "__oc_user=$(id -un 2>/dev/null || true)",
        '__oc_shell=""',
        'if [ -n "$__oc_user" ]; then',
        '  __oc_shell=$(getent passwd "$__oc_user" 2>/dev/null | head -n 1 | cut -d: -f7 || true)',
        "fi",
        'if [ -z "$__oc_shell" ]; then',
        '  __oc_shell="${SHELL:-/bin/bash}"',
        "fi",
        '__oc_shell_name="${__oc_shell##*/}"',
        'if [ -n "$__oc_shell" ] && [ -f "$__oc_shell" ] && [ -x "$__oc_shell" ]; then',
        '  case "$__oc_shell_name" in',
        '    ""|nu|nu.exe) ;;',
        "    *)",
        `      __oc_probe_cmd=${runtime.quote(PATH_PROBE_CMD)}`,
        '      if [ "$__oc_shell_name" = "fish" ]; then',
        `        __oc_probe_cmd=${runtime.quote(FISH_PATH_PROBE_CMD)}`,
        "      fi",
        "      for __oc_probe_flag in -ilc -lc; do",
        "        __oc_probe_rc=0",
        "        if command -v timeout >/dev/null 2>&1; then",
        '          __oc_probe_out=$(timeout 5 "$__oc_shell" "$__oc_probe_flag" "$__oc_probe_cmd" </dev/null 2>/dev/null) || __oc_probe_rc=$?',
        "        else",
        '          __oc_probe_out=$("$__oc_shell" "$__oc_probe_flag" "$__oc_probe_cmd" </dev/null 2>/dev/null) || __oc_probe_rc=$?',
        "        fi",
        '        __oc_probed_path=$(printf \'%s\\n\' "$__oc_probe_out" | awk \'/^__OC_PATH__=/{sub(/^__OC_PATH__=/, ""); val=$0} END{printf "%s", val}\' || true)',
        '        if [ -n "$__oc_probed_path" ]; then',
        '          PATH="${__oc_probed_path}${PATH:+:$PATH}"',
        "          break",
        "        fi",
        '        if [ "$__oc_probe_rc" -eq 124 ]; then',
        "          break",
        "        fi",
        "      done",
        "      ;;",
        "  esac",
        "fi",
        'PATH="${PATH:-}"',
        'if [ -n "${HOME:-}" ]; then',
        '  for __oc_dir in "$HOME/.local/bin" "$HOME/.opencode/bin"; do',
        '    case ":$PATH:" in',
        '      *":$__oc_dir:"*) ;;',
        '      *) PATH="${__oc_dir}${PATH:+:$PATH}" ;;',
        "    esac",
        "  done",
        "fi",
        '__oc_clean=""',
        '__oc_rest="${PATH}:"',
        'while [ -n "$__oc_rest" ]; do',
        '  __oc_entry="${__oc_rest%%:*}"',
        '  __oc_rest="${__oc_rest#*:}"',
        '  case "$__oc_entry" in',
        '    ""|/mnt|/mnt/*) continue ;;',
        "  esac",
        '  case ":$__oc_clean:" in',
        '    *":$__oc_entry:"*) ;;',
        '    *) __oc_clean="${__oc_clean:+$__oc_clean:}$__oc_entry" ;;',
        "  esac",
        "done",
        'PATH="$__oc_clean"',
        "export PATH",
        "export WSLENV=",
        "export OPENCODE_EXPERIMENTAL_DISABLE_FILEWATCHER=true",
        "__oc_read_env() {",
        `  if command -v python3 >/dev/null 2>&1 && python3 -c ${runtime.quote(SERVICE_ENV_PY)} <"$1" 2>/dev/null; then return 0; fi`,
        `  if command -v node >/dev/null 2>&1 && node -e ${runtime.quote(SERVICE_ENV_NODE)} <"$1" 2>/dev/null; then return 0; fi`,
        `  if command -v jq >/dev/null 2>&1 && jq -sj ${runtime.quote(SERVICE_ENV_JQ)} <"$1" 2>/dev/null; then return 0; fi`,
        `  LC_ALL=C awk ${runtime.quote(SERVICE_ENV_AWK)} <"$1" 2>/dev/null || true`,
        "}",
        '__oc_cfg_dir="${OPENCODE_CONFIG_DIR:-}"',
        'if [ -z "$__oc_cfg_dir" ]; then',
        '  if [ -n "${XDG_CONFIG_HOME:-}" ]; then',
        '    __oc_cfg_dir="$XDG_CONFIG_HOME/opencode"',
        '  elif [ -n "${HOME:-}" ]; then',
        '    __oc_cfg_dir="$HOME/.config/opencode"',
        "  fi",
        "fi",
        'if [ -n "$__oc_cfg_dir" ]; then',
        `  __oc_cfg_file="$__oc_cfg_dir/${serviceFile}"`,
        '  if [ -f "$__oc_cfg_file" ] && [ -r "$__oc_cfg_file" ]; then',
        "    while IFS= read -r -d '' __oc_entry; do",
        '      case "$__oc_entry" in *=*) ;; *) continue ;; esac',
        '      __oc_key="${__oc_entry%%=*}"',
        '      __oc_val="${__oc_entry#*=}"',
        '      case "$__oc_key" in',
        "        XDG_STATE_HOME|OPENCODE_SERVER_PASSWORD|OPENCODE_CLIENT|WSLENV|__oc_*) continue ;;",
        "      esac",
        '      if [[ "$__oc_key" =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]]; then',
        '        __oc_decl=$(declare -p "$__oc_key" 2>/dev/null || true)',
        '        __oc_attrs="${__oc_decl#declare -}"',
        '        case "${__oc_attrs%% *}" in *[raA]*) continue ;; esac',
        '        export -- "$__oc_key=$__oc_val" 2>/dev/null || true',
        "      fi",
        '    done < <(__oc_read_env "$__oc_cfg_file" 2>/dev/null || true)',
        "  fi",
        "fi",
        '__oc_no_proxy=""',
        'for __oc_np_src in "${NO_PROXY:-}" "${no_proxy:-}" "127.0.0.1,localhost,::1"; do',
        '  __oc_rest="${__oc_np_src},"',
        '  while [ -n "$__oc_rest" ]; do',
        '    __oc_entry="${__oc_rest%%,*}"',
        '    __oc_rest="${__oc_rest#*,}"',
        '    __oc_entry="${__oc_entry#"${__oc_entry%%[![:space:]]*}"}"',
        '    __oc_entry="${__oc_entry%"${__oc_entry##*[![:space:]]}"}"',
        '    [ -n "$__oc_entry" ] || continue',
        '    case ",$__oc_no_proxy," in',
        '      *",$__oc_entry,"*) ;;',
        '      *) __oc_no_proxy="${__oc_no_proxy:+$__oc_no_proxy,}$__oc_entry" ;;',
        "    esac",
        "  done",
        "done",
        'export NO_PROXY="$__oc_no_proxy"',
        'export no_proxy="$__oc_no_proxy"',
        "export OPENCODE_CLIENT=desktop",
        `export OPENCODE_SERVER_PASSWORD=${runtime.quote(password)}`,
        'export XDG_STATE_HOME="${HOME:-}/.local/state"',
        `exec ${runtime.quote(opencode)} --log-level ${packaged ? "warn" : "info"} serve --hostname 0.0.0.0 --port ${port}`,
    ].join("\n");
};

function trim(s) {
    return s.trim();
}

// Non-empty lines, trimmed, joined.
runtime.summarize = function summarize(value) {
    const lines = [];
    for (const line of value.split(/[\r\n]+/)) {
        const t = trim(line);
        if (t.length > 0) {
            lines.push(t);
        }
    }
    return lines.join("\n");
};

runtime.firstLine = function firstLine(value) {
    for (const line of value.split(/[\r\n]+/)) {
        const t = trim(line);
        if (t.length > 0) {
            return t;
        }
    }
    return null;
};

// `opencode --version`'s version: the word after its last ` v`, or the line.
// Reject error text that wsl.exe prints to stdout when a distro is missing.
runtime.parseVersion = function parseVersion(output) {
    const line = runtime.firstLine(output);
    if (!line) {
        return null;
    }
    const at = line.lastIndexOf(" v");
    const version = at !== -1 ? line.slice(at + 2) : line;
    return validVersion(version) ? version : null;
};

// A row's first column and the rest, split at the first run of two or more spaces.
function splitColumns(line) {
    const at = line.indexOf("  ");
    if (at === -1) {
        return [null, null];
    }
    const head = trim(line.slice(0, at));
    const tail = trim(line.slice(at));
    if (head.length === 0 || tail.length === 0) {
        return [null, null];
    }
    return [head, tail];
}

// `wsl --list --verbose`: `* NAME  STATE  VERSION` rows, the default marked.
// Parse VERSION from the trailing integer so localized multi-word states
// ("Wird ausgeführt", "En cours d'exécution") are never dropped.
runtime.parseInstalled = function parseInstalled(output) {
    const out = [];
    for (const raw of output.split(/[\r\n]+/)) {
        const line = trim(raw.replace(/^\uFEFF/, ""));
        if (line.length > 0) {
            const isDefault = line.startsWith("*");
            const rest = trim(line.replace(/^\*+/, ""));
            const [name, tail] = splitColumns(rest);
            if (name && tail && name.toLowerCase() !== "name") {
                const versionMatch = tail.match(/\s+(\d+)\s*$/);
                if (versionMatch) {
                    const parsed = Number(versionMatch[1]);
                    const entry = { name, isDefault };
                    if (Number.isFinite(parsed)) {
                        entry.version = parsed;
                    }
                    out.push(entry);
                }
            }
        }
    }
    return out;
};

// `wsl --list --verbose` exits non-zero when WSL is installed with 0 distributions.
runtime.isNoInstalledDistros = function isNoInstalledDistros(out) {
    if (!out || out.ok || out.timedOut || out.error) {
        return false;
    }
    const text = `${out.stdout || ""}\n${out.stderr || ""}`;
    return /no installed distributions|wsl(?:\.exe)?\s+--list\s+--online|wsl(?:\.exe)?\s+--install|aka\.ms\/wslstore/i.test(
        text
    );
};

// `wsl --list --online`: `NAME  FRIENDLY NAME` rows after the preamble.
runtime.parseOnline = function parseOnline(output) {
    const out = [];
    for (const raw of output.split(/[\r\n]+/)) {
        const [name, label] = splitColumns(trim(raw));
        if (name && label && name.toLowerCase() !== "name" && /^[A-Za-z0-9._-]+$/.test(name)) {
            out.push({ name, label });
        }
    }
    return out;
};

// Why a finished command failed, or null when it ran fine (`requireSuccess`).
runtime.failed = function failed(out, fallback) {
    if (out.ok) {
        return null;
    }
    if (out.error) {
        return out.error;
    }
    if (out.timedOut) {
        return fallback;
    }
    const text = runtime.summarize(trim(out.stderr).length === 0 ? out.stdout : out.stderr);
    return text.length > 0 ? text : fallback;
};

module.exports = runtime;
