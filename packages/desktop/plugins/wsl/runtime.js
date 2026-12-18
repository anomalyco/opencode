// WSL's commands and what they print (Desktop's `runtime.ts`, `remote-cli.ts`): `wsl.exe`'s
// arguments, the scripts run inside a distro, and the parsers for `--list --verbose`,
// `--list --online` and `opencode --version`.

const decode = require("./decode");

const runtime = {};

// How long a `wsl.exe` command may take: long enough for a cold start, short enough to fail
// fast on a wedged distro.
runtime.TIMEOUT = 20;
// Optional `service.json` read on sidecar start: short enough that a slow login shell cannot
// stall spawning the sidecar for the full `TIMEOUT`.
runtime.SERVICE_CONFIG_TIMEOUT = 5;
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

const ENV_KEY = /^[A-Za-z_][A-Za-z0-9_]*$/;
const RESERVED_ENV_KEYS = new Set([
    "XDG_STATE_HOME",
    "OPENCODE_SERVER_PASSWORD",
    "OPENCODE_CLIENT",
    "WSLENV",
]);

function isAllowedServiceEnv(key, value) {
    return (
        typeof key === "string" &&
        typeof value === "string" &&
        ENV_KEY.test(key) &&
        !RESERVED_ENV_KEYS.has(key) &&
        !key.startsWith("__oc_") &&
        !key.includes("\0") &&
        !value.includes("\0")
    );
}

// The managed CLI's path, falling back to non-Windows-interop PATH entries and standard
// install locations (so package-managed installs like `/usr/bin/opencode` are discovered).
runtime.DISCOVER_SCRIPT = [
    'cli=""',
    'if [ -n "${HOME:-}" ] && [ -f "$HOME/.opencode/bin/opencode" ] && [ -x "$HOME/.opencode/bin/opencode" ]; then',
    '  cli="$HOME/.opencode/bin/opencode"',
    'fi',
    'if [ -z "$cli" ]; then',
    '  __oc_path=""',
    '  __oc_rest="${PATH:-}:"',
    '  while [ -n "$__oc_rest" ]; do',
    '    __oc_dir="${__oc_rest%%:*}"',
    '    __oc_rest="${__oc_rest#*:}"',
    '    case "$__oc_dir" in',
    '      ""|/mnt|/mnt/*) continue ;;',
    '    esac',
    '    __oc_path="${__oc_path:+$__oc_path:}$__oc_dir"',
    '  done',
    '  if [ -n "$__oc_path" ]; then',
    '    __oc_found=$(PATH="$__oc_path" command -v opencode 2>/dev/null || true)',
    '    case "$__oc_found" in',
    '      /*)',
    '        if [ -f "$__oc_found" ] && [ -x "$__oc_found" ]; then',
    '          cli="$__oc_found"',
    '        fi',
    '        ;;',
    '    esac',
    '  fi',
    'fi',
    'if [ -z "$cli" ]; then',
    '  if [ -n "${HOME:-}" ] && [ -f "$HOME/.local/bin/opencode" ] && [ -x "$HOME/.local/bin/opencode" ]; then',
    '    cli="$HOME/.local/bin/opencode"',
    '  elif [ -f /usr/local/bin/opencode ] && [ -x /usr/local/bin/opencode ]; then',
    '    cli=/usr/local/bin/opencode',
    '  elif [ -f /usr/bin/opencode ] && [ -x /usr/bin/opencode ]; then',
    '    cli=/usr/bin/opencode',
    '  fi',
    'fi',
    'if [ -n "$cli" ]; then printf \'%s\\n\' "$cli"; fi',
    "",
].join("\n");

// Prints the saved `service.json` (or `service-local.json` for local builds) inside a
// format-split sentinel so login-shell startup output cannot corrupt JSON parsing. Matches
// `shell_env.rs` config-dir resolution: `OPENCODE_CONFIG_DIR`, else `<XDG_CONFIG_HOME ||
// $HOME/.config>/opencode`. Prints nothing when absent or unreadable.
runtime.serviceConfigScript = function serviceConfigScript(packaged, marker) {
    const file = packaged ? "service.json" : "service-local.json";
    const lines = [
        '__oc_d="${OPENCODE_CONFIG_DIR:-}"',
        '[ -n "$__oc_d" ] || [ -z "${XDG_CONFIG_HOME:-}" ] || __oc_d="$XDG_CONFIG_HOME/opencode"',
        '[ -n "$__oc_d" ] || [ -z "${HOME:-}" ] || __oc_d="$HOME/.config/opencode"',
        `__oc_f="$__oc_d/${file}"`,
        'if [ -n "$__oc_d" ] && [ -f "$__oc_f" ] && [ -r "$__oc_f" ]; then',
    ];
    if (marker) {
        lines.push(`  printf '\\n__OC_%s__\\n' ${runtime.quote(`SVC_BEGIN_${marker}`)}`);
    }
    lines.push('  cat -- "$__oc_f" 2>/dev/null || true');
    if (marker) {
        lines.push(`  printf '\\n__OC_%s__\\n' ${runtime.quote(`SVC_END_${marker}`)}`);
    }
    lines.push("fi", "");
    return lines.join("\n");
};

// Extracts valid string-to-string entries from a `service.json` payload's top-level `env`
// object, skipping reserved sidecar keys and NUL bytes. Returns an empty map on missing,
// non-object, or malformed JSON.
runtime.parseServiceEnv = function parseServiceEnv(output, marker) {
    const out = Object.create(null);
    if (typeof output !== "string" || output.length === 0) {
        return out;
    }
    let text = output;
    if (marker) {
        const begin = `\n__OC_SVC_BEGIN_${marker}__\n`;
        const end = `\n__OC_SVC_END_${marker}__\n`;
        const normalized = text.replace(/\r\n/g, "\n");
        const start = normalized.indexOf(begin);
        if (start === -1) {
            return out;
        }
        const from = start + begin.length;
        const stop = normalized.indexOf(end, from);
        if (stop === -1) {
            return out;
        }
        text = normalized.slice(from, stop);
    }
    const parsed = decode(text);
    if (
        parsed === null ||
        typeof parsed !== "object" ||
        Array.isArray(parsed) ||
        !Object.prototype.hasOwnProperty.call(parsed, "env")
    ) {
        return out;
    }
    const env = parsed.env;
    if (env === null || typeof env !== "object" || Array.isArray(env)) {
        return out;
    }
    for (const key of Object.keys(env)) {
        const value = env[key];
        if (isAllowedServiceEnv(key, value)) {
            out[key] = value;
        }
    }
    return out;
};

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
runtime.sidecarScript = function sidecarScript(opencode, password, port, packaged, serviceEnv) {
    const envLines = [];
    if (serviceEnv !== null && typeof serviceEnv === "object" && !Array.isArray(serviceEnv)) {
        for (const key of Object.keys(serviceEnv)) {
            const value = serviceEnv[key];
            if (isAllowedServiceEnv(key, value)) {
                envLines.push(`__oc_export ${runtime.quote(key)} ${runtime.quote(value)}`);
            }
        }
    }
    if (envLines.length > 0) {
        envLines.unshift(
            "__oc_export() {",
            '  __oc_decl=$(declare -p "$1" 2>/dev/null || true)',
            '  __oc_attrs="${__oc_decl#declare -}"',
            '  case "${__oc_attrs%% *}" in *[raA]*) return 0 ;; esac',
            '  export -- "$1=$2" 2>/dev/null || true',
            "}"
        );
    }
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
        'if [ -n "$__oc_shell" ] && [ -f "$__oc_shell" ] && [ -x "$__oc_shell" ] && command -v timeout >/dev/null 2>&1; then',
        '  case "$__oc_shell_name" in',
        '    ""|nu|nu.exe) ;;',
        "    *)",
        `      __oc_probe_cmd=${runtime.quote(PATH_PROBE_CMD)}`,
        '      if [ "$__oc_shell_name" = "fish" ]; then',
        `        __oc_probe_cmd=${runtime.quote(FISH_PATH_PROBE_CMD)}`,
        "      fi",
        "      __oc_timeout_ok=0",
        "      if timeout --foreground -k 1 1 true >/dev/null 2>&1; then",
        "        __oc_timeout_args=(--foreground -k 1 5)",
        "        __oc_timeout_ok=1",
        "      elif timeout -k 1 1 true >/dev/null 2>&1; then",
        "        __oc_timeout_args=(-k 1 5)",
        "        __oc_timeout_ok=1",
        "      elif timeout -s KILL 1 true >/dev/null 2>&1; then",
        "        __oc_timeout_args=(-s KILL 5)",
        "        __oc_timeout_ok=1",
        "      fi",
        '      if [ "$__oc_timeout_ok" -eq 1 ]; then',
        "        for __oc_probe_flag in -ilc -lc; do",
        '          __oc_probe_file=$(mktemp "${TMPDIR:-/tmp}/oc-path.XXXXXX" 2>/dev/null || true)',
        '          [ -n "$__oc_probe_file" ] || break',
        "          __oc_probe_rc=0",
        '          timeout "${__oc_timeout_args[@]}" "$__oc_shell" "$__oc_probe_flag" "$__oc_probe_cmd" </dev/null >"$__oc_probe_file" 2>/dev/null || __oc_probe_rc=$?',
        '          __oc_probed_path=$(awk \'/^__OC_PATH__=/{sub(/^__OC_PATH__=/, ""); val=$0} END{printf "%s", val}\' "$__oc_probe_file" 2>/dev/null || true)',
        '          rm -f -- "$__oc_probe_file"',
        '          if [ -n "$__oc_probed_path" ]; then',
        '            PATH="${__oc_probed_path}${PATH:+:$PATH}"',
        "            break",
        "          fi",
        '          case "$__oc_probe_rc" in',
        "            124|137|143) break ;;",
        "          esac",
        "        done",
        "      fi",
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
        ...envLines,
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
        "",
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
