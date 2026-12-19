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
// How long an adopted WSL service has to answer `/api/info` before falling back to standalone.
runtime.SERVICE_PROBE_TIMEOUT = 3;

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
const PATH_PROBE_CMD =
    "printf '\\n__OC_%s__=%s\\n' PATH \"${PATH:-}\"; printf '\\n__OC_%s__=%s\\n' XDG_STATE_HOME \"${XDG_STATE_HOME:-}\"";
const FISH_PATH_PROBE_CMD =
    "printf '\\n__OC_%s__=%s\\n' PATH (string join : -- $PATH); printf '\\n__OC_%s__=%s\\n' XDG_STATE_HOME \"$XDG_STATE_HOME\"";

const ENV_KEY = /^[A-Za-z_][A-Za-z0-9_]*$/;
// Sidecar-authoritative keys that saved `service.json` `env` may not override.
const RESERVED_ENV_KEYS = new Set([
    "OPENCODE_SERVER_PASSWORD",
    "OPENCODE_CLIENT",
    "WSLENV",
]);

function isAllowedServiceEnv(key, value) {
    if (
        typeof key !== "string" ||
        typeof value !== "string" ||
        !ENV_KEY.test(key) ||
        RESERVED_ENV_KEYS.has(key) ||
        key.startsWith("__oc_") ||
        key.includes("\0") ||
        value.includes("\0")
    ) {
        return false;
    }
    if (key === "XDG_STATE_HOME") {
        return value.length > 0 && !value.includes("\r") && !value.includes("\n");
    }
    return true;
}

// The managed CLI's path, falling back to non-Windows-interop PATH entries and standard
// install locations (so package-managed installs like `/usr/bin/opencode` are discovered).
runtime.DISCOVER_SCRIPT = [
    'cli=""',
    'if [ -n "${HOME:-}" ] && [ -f "$HOME/.opencode/bin/opencode" ] && [ -x "$HOME/.opencode/bin/opencode" ]; then',
    '  cli="$HOME/.opencode/bin/opencode"',
    'fi',
    'if [ -z "$cli" ]; then',
    '  __oc_rest="${PATH:-}:"',
    '  while [ -n "$__oc_rest" ]; do',
    '    __oc_dir="${__oc_rest%%:*}"',
    '    __oc_rest="${__oc_rest#*:}"',
    '    case "$__oc_dir" in',
    '      /mnt|/mnt/*) continue ;;',
    '      /*) ;;',
    '      *) continue ;;',
    '    esac',
    '    __oc_dir="${__oc_dir%/}"',
    '    if [ -f "$__oc_dir/opencode" ] && [ -x "$__oc_dir/opencode" ]; then',
    '      cli="$__oc_dir/opencode"',
    '      break',
    '    fi',
    '  done',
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

// Prints the saved `service.json` (or `service-local.json` falling back to `service.json` for
// local builds) inside a format-split sentinel so login-shell startup output cannot corrupt JSON
// parsing. Matches `shell_env.rs` config-dir resolution: `OPENCODE_CONFIG_DIR`, else
// `<XDG_CONFIG_HOME || $HOME/.config>/opencode`. Prints nothing when absent or unreadable.
runtime.serviceConfigScript = function serviceConfigScript(packaged, marker) {
    const lines = [
        '__oc_d="${OPENCODE_CONFIG_DIR:-}"',
        '[ -n "$__oc_d" ] || [ -z "${XDG_CONFIG_HOME:-}" ] || __oc_d="$XDG_CONFIG_HOME/opencode"',
        '[ -n "$__oc_d" ] || [ -z "${HOME:-}" ] || __oc_d="$HOME/.config/opencode"',
        packaged ? '__oc_f="$__oc_d/service.json"' : '__oc_f="$__oc_d/service-local.json"',
    ];
    if (!packaged) {
        lines.push('if [ -n "$__oc_d" ] && { [ ! -f "$__oc_f" ] || [ ! -r "$__oc_f" ]; }; then');
        lines.push('  __oc_f="$__oc_d/service.json"');
        lines.push("fi");
    }
    lines.push('if [ -n "$__oc_d" ] && [ -f "$__oc_f" ] && [ -r "$__oc_f" ]; then');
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

// Parses a `service.json` payload into `{ env, disabled }`, keeping only valid string-to-string
// `env` entries (skipping reserved sidecar keys and NUL bytes) and `disabled === true`.
runtime.parseServiceConfig = function parseServiceConfig(output, marker) {
    const env = Object.create(null);
    const empty = { env, disabled: false };
    if (typeof output !== "string" || output.length === 0) {
        return empty;
    }
    let text = output;
    if (marker) {
        const begin = `\n__OC_SVC_BEGIN_${marker}__\n`;
        const end = `\n__OC_SVC_END_${marker}__\n`;
        const normalized = text.replace(/\r\n?/g, "\n");
        const start = normalized.indexOf(begin);
        if (start === -1) {
            return empty;
        }
        const from = start + begin.length;
        const stop = normalized.indexOf(end, from);
        if (stop === -1) {
            return empty;
        }
        text = normalized.slice(from, stop);
    }
    const parsed = decode(text);
    if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) {
        return empty;
    }
    const disabled = parsed.disabled === true;
    if (
        Object.prototype.hasOwnProperty.call(parsed, "env") &&
        parsed.env !== null &&
        typeof parsed.env === "object" &&
        !Array.isArray(parsed.env)
    ) {
        for (const key of Object.keys(parsed.env)) {
            const value = parsed.env[key];
            if (isAllowedServiceEnv(key, value)) {
                env[key] = value;
            }
        }
    }
    return { env, disabled };
};

// Extracts valid string-to-string entries from a `service.json` payload's top-level `env` object.
runtime.parseServiceEnv = function parseServiceEnv(output, marker) {
    return runtime.parseServiceConfig(output, marker).env;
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

// Shared bash environment prelude: bounded login-shell PATH probe (merged ahead of inherited
// PATH and deduplicated), standard user bin dirs, Windows `/mnt/*` stripped, saved
// `opencode service set env` applied before loopback `NO_PROXY`/`no_proxy` merge and
// sidecar-authoritative overrides.
function envPreludeLines(serviceEnv) {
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
        '__oc_probed_state=""',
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
        '          __oc_cand_state=$(awk \'/^__OC_XDG_STATE_HOME__=/{sub(/^__OC_XDG_STATE_HOME__=/, ""); val=$0} END{printf "%s", val}\' "$__oc_probe_file" 2>/dev/null || true)',
        '          if [ -z "$__oc_probed_state" ] && [ -n "$__oc_cand_state" ]; then __oc_probed_state="$__oc_cand_state"; fi',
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
        'if [ -z "${XDG_STATE_HOME:-}" ] && [ -n "$__oc_probed_state" ]; then XDG_STATE_HOME="$__oc_probed_state"; fi',
        'export XDG_STATE_HOME="${XDG_STATE_HOME:-${HOME:-}/.local/state}"',
    ];
}

// Standalone sidecar fallback script: runs `opencode serve` directly on `port`.
runtime.sidecarScript = function sidecarScript(opencode, password, port, packaged, serviceEnv) {
    return [
        ...envPreludeLines(serviceEnv),
        `export OPENCODE_SERVER_PASSWORD=${runtime.quote(password)}`,
        `exec ${runtime.quote(opencode)} --log-level ${packaged ? "warn" : "info"} serve --hostname 0.0.0.0 --port ${port}`,
        "",
    ].join("\n");
};

// Best-effort stop of the shared WSL background service (used only before replacing the CLI
// binary in `installCli`, never on app quit).
runtime.stopServiceScript = function stopServiceScript(opencode) {
    const bin = runtime.quote(opencode);
    return `if [ -x ${bin} ]; then ${bin} service stop </dev/null >/dev/null 2>&1 || true; fi\n`;
};

// Depth-tracking POSIX awk scanner (mawk/gawk compatible): reads a full JSON object across
// lines, skips nested objects/arrays and escaped strings, extracts strictly top-level `pid`
// (unquoted positive integer), `url` (string), and rejects top-level `alive` of `false` or `0`.
const AWK_PARSE_REG = [
    "function ws(   c) {",
    "  while (i <= n) {",
    "    c = substr(s, i, 1)",
    "    if (c != \" \" && c != \"\\t\" && c != \"\\r\" && c != \"\\n\") break",
    "    i++",
    "  }",
    "}",
    "function rstr(   o, c, e) {",
    "  o = \"\"; sok = 0",
    "  if (substr(s, i, 1) != \"\\\"\") return \"\"",
    "  i++",
    "  while (i <= n) {",
    "    c = substr(s, i, 1); i++",
    "    if (c == \"\\\"\") { sok = 1; return o }",
    "    if (c == \"\\\\\") {",
    "      if (i > n) return \"\"",
    "      e = substr(s, i, 1); i++",
    "      if (e == \"\\\"\" || e == \"\\\\\" || e == \"/\") o = o e",
    "      else if (e == \"b\") o = o \"\\b\"",
    "      else if (e == \"f\") o = o \"\\f\"",
    "      else if (e == \"n\") o = o \"\\n\"",
    "      else if (e == \"r\") o = o \"\\r\"",
    "      else if (e == \"t\") o = o \"\\t\"",
    "      else if (e == \"u\") { if (i + 3 > n) return \"\"; o = o \"\\\\u\" substr(s, i, 4); i += 4 }",
    "      else return \"\"",
    "    } else {",
    "      o = o c",
    "    }",
    "  }",
    "  return \"\"",
    "}",
    "function sval(   c, d) {",
    "  ws()",
    "  if (i > n) return 0",
    "  c = substr(s, i, 1)",
    "  if (c == \"\\\"\") { rstr(); return sok }",
    "  if (c == \"{\" || c == \"[\") {",
    "    d = 0",
    "    while (i <= n) {",
    "      c = substr(s, i, 1)",
    "      if (c == \"\\\"\") { rstr(); if (!sok) return 0 }",
    "      else if (c == \"{\" || c == \"[\") { d++; i++ }",
    "      else if (c == \"}\" || c == \"]\") { d--; i++; if (d == 0) return 1 }",
    "      else i++",
    "    }",
    "    return 0",
    "  }",
    "  while (i <= n) {",
    "    c = substr(s, i, 1)",
    "    if (c == \",\" || c == \"}\" || c == \"]\" || c == \" \" || c == \"\\t\" || c == \"\\r\" || c == \"\\n\") break",
    "    i++",
    "  }",
    "  return 1",
    "}",
    "{ s = (NR == 1 ? $0 : s \"\\n\" $0) }",
    "END {",
    "  n = length(s); i = 1; pid = \"\"; url = \"\"; alive = \"1\"; bad = 0",
    "  ws()",
    "  if (i > n || substr(s, i, 1) != \"{\") exit 1",
    "  i++; ws()",
    "  if (i <= n && substr(s, i, 1) == \"}\") exit 1",
    "  while (i <= n) {",
    "    ws()",
    "    if (substr(s, i, 1) != \"\\\"\") exit 1",
    "    k = rstr(); if (!sok) exit 1",
    "    ws()",
    "    if (substr(s, i, 1) != \":\") exit 1",
    "    i++; ws()",
    "    if (k == \"pid\" || k == \"alive\") {",
    "      c = substr(s, i, 1)",
    "      if (c == \"\\\"\" || c == \"{\" || c == \"[\") {",
    "        if (k == \"pid\") { pid = \"\"; bad = 1 }",
    "        else alive = \"1\"",
    "        if (!sval()) exit 1",
    "      } else {",
    "        v = \"\"",
    "        while (i <= n) {",
    "          c = substr(s, i, 1)",
    "          if (c == \",\" || c == \"}\" || c == \" \" || c == \"\\t\" || c == \"\\r\" || c == \"\\n\") break",
    "          v = v c; i++",
    "        }",
    "        if (k == \"pid\") {",
    "          if (v ~ /^[1-9][0-9]*$/) { pid = v; bad = 0 }",
    "          else { pid = \"\"; bad = 1 }",
    "        } else {",
    "          alive = (v == \"false\" || v == \"0\") ? \"0\" : \"1\"",
    "        }",
    "      }",
    "    } else if (k == \"url\") {",
    "      if (substr(s, i, 1) == \"\\\"\") {",
    "        v = rstr(); if (!sok) exit 1",
    "        url = (index(v, \"\\n\") == 0 && index(v, \"\\r\") == 0 && index(v, \"\\t\") == 0) ? v : \"\"",
    "      } else {",
    "        url = \"\"",
    "        if (!sval()) exit 1",
    "      }",
    "    } else {",
    "      if (!sval()) exit 1",
    "    }",
    "    ws()",
    "    c = substr(s, i, 1)",
    "    if (c == \",\") { i++; continue }",
    "    if (c == \"}\") { i++; break }",
    "    exit 1",
    "  }",
    "  ws()",
    "  if (i <= n || bad || alive == \"0\" || pid == \"\" || url == \"\") exit 1",
    "  printf \"%s\\t%s\\n\", pid, url",
    "}",
].join("\n");

// Adopts a running WSL `opencode serve --service` (or starts it via `service start` when none
// is live), selects a single winning `service*.json` registration per scan (avoiding re-reading
// from disk), prints `watcher_pid=<N>` and that exact payload inside format-split random sentinels,
// then holds the WSL session open while the selected daemon PID stays alive.
runtime.serviceSidecarScript = function serviceSidecarScript(opencode, marker, serviceEnv) {
    if (typeof marker !== "string" || marker.length === 0) return "exit 1\n";
    const qBegin = runtime.quote(`WSL_REG_BEGIN_${marker}`);
    const qEnd = runtime.quote(`WSL_REG_END_${marker}`);
    const qItemBegin = runtime.quote(`WSL_ITEM_BEGIN_${marker}`);
    const qItemEnd = runtime.quote(`WSL_ITEM_END_${marker}`);
    const qAwk = runtime.quote(AWK_PARSE_REG);
    return [
        ...envPreludeLines(serviceEnv),
        `__oc_bin=${runtime.quote(opencode)}`,
        '__oc_state="$XDG_STATE_HOME"',
        "__oc_tab=$(printf '\\t')",
        "__oc_norm_url() {",
        "  __oc_u=$(printf '%s' \"${1:-}\" | tr '[:upper:]' '[:lower:]')",
        '  case "$__oc_u" in http://*) __oc_u="${__oc_u#http://}" ;; *) return 0 ;; esac',
        '  __oc_u="${__oc_u%%[/?#]*}"',
        '  case "$__oc_u" in',
        '    localhost:*) __oc_h="127.0.0.1"; __oc_p="${__oc_u#localhost:}" ;;',
        '    127.0.0.1:*) __oc_h="127.0.0.1"; __oc_p="${__oc_u#127.0.0.1:}" ;;',
        '    0.0.0.0:*) __oc_h="127.0.0.1"; __oc_p="${__oc_u#0.0.0.0:}" ;;',
        '    "[::1]:"*) __oc_h="[::1]"; __oc_p="${__oc_u#*]:}" ;;',
        '    "[::]:"*) __oc_h="[::1]"; __oc_p="${__oc_u#*]:}" ;;',
        "    *) return 0 ;;",
        "  esac",
        "  case \"$__oc_p\" in ''|0*|*[!0-9]*) return 0 ;; esac",
        '  [ "${#__oc_p}" -le 5 ] && [ "$__oc_p" -ge 1 ] && [ "$__oc_p" -le 65535 ] 2>/dev/null || return 0',
        "  printf 'http://%s:%s' \"$__oc_h\" \"$__oc_p\"",
        "}",
        "__oc_scan() {",
        '  __oc_status=$("$__oc_bin" service status </dev/null 2>/dev/null | tr -d \'\\r\' | head -n 1 || true)',
        '  __oc_status_norm=$(__oc_norm_url "$__oc_status")',
        '  __oc_pid=""; __oc_sel_json=""; __oc_first_pid=""; __oc_first_json=""',
        '  for __oc_file in "$__oc_state"/opencode/service*.json; do',
        '    [ -f "$__oc_file" ] && [ -r "$__oc_file" ] || continue',
        '    __oc_raw=$(cat -- "$__oc_file" 2>/dev/null || true)',
        '    [ -n "$__oc_raw" ] || continue',
        `    __oc_parsed=$(printf '%s\\n' "$__oc_raw" | awk ${qAwk} 2>/dev/null || true)`,
        '    case "$__oc_parsed" in *"$__oc_tab"*) ;; *) __oc_raw=""; continue ;; esac',
        '    __oc_cand_pid="${__oc_parsed%%$__oc_tab*}"',
        '    __oc_cand_url="${__oc_parsed#*$__oc_tab}"',
        '    case "$__oc_cand_pid" in \'\'|0*|*[!0-9]*) __oc_raw=""; continue ;; esac',
        '    if ! { [ "${#__oc_cand_pid}" -le 15 ] && [ "$__oc_cand_pid" -gt 0 ]; } 2>/dev/null; then __oc_raw=""; continue; fi',
        '    if ! kill -0 "$__oc_cand_pid" 2>/dev/null; then __oc_raw=""; continue; fi',
        '    __oc_cand_norm=$(__oc_norm_url "$__oc_cand_url")',
        '    if [ -z "$__oc_cand_norm" ]; then __oc_raw=""; continue; fi',
        '    if [ -z "$__oc_first_pid" ]; then __oc_first_pid="$__oc_cand_pid"; __oc_first_json="$__oc_raw"; fi',
        '    if [ -n "$__oc_status_norm" ] && [ "$__oc_cand_norm" = "$__oc_status_norm" ]; then',
        '      __oc_pid="$__oc_cand_pid"; __oc_sel_json="$__oc_raw"; __oc_raw=""; break',
        "    fi",
        '    __oc_raw=""',
        "  done",
        '  if [ -z "$__oc_pid" ]; then __oc_pid="$__oc_first_pid"; __oc_sel_json="$__oc_first_json"; fi',
        "  unset __oc_raw __oc_first_json",
        "}",
        "__oc_scan",
        'if [ -z "$__oc_pid" ]; then',
        '  "$__oc_bin" service start </dev/null >/dev/null || true',
        "  __oc_scan",
        "fi",
        '[ -n "$__oc_pid" ] && [ -n "$__oc_sel_json" ] || exit 1',
        `printf '\\n__OC_%s__\\n' ${qBegin}`,
        'if [ -n "$__oc_status" ]; then printf \'STATUS=%s\\n\' "$__oc_status"; fi',
        'printf \'watcher_pid=%s\\n\' "$__oc_pid"',
        `printf '__OC_%s__ alive=1\\n' ${qItemBegin}`,
        "printf '%s\\n' \"$__oc_sel_json\"",
        "unset __oc_sel_json",
        `printf '__OC_%s__\\n' ${qItemEnd}`,
        `printf '\\n__OC_%s__\\n' ${qEnd}`,
        'while kill -0 "$__oc_pid" 2>/dev/null; do sleep 2; done',
        "",
    ].join("\n");
};

function validPort(value) {
    if (!/^[1-9]\d{0,4}$/.test(value)) return false;
    const n = Number(value);
    return Number.isFinite(n) && n >= 1 && n <= 65535;
}

function isPositiveInt(value) {
    return typeof value === "number" && Number.isFinite(value) && Math.floor(value) === value && value > 0;
}

// Normalizes a loopback `http://` URL with an explicit port (`1..65535`, no leading zeros) to
// `http://127.0.0.1:<port>` or `http://[::1]:<port>`.
function normalizeLoopbackUrl(raw) {
    if (typeof raw !== "string") return null;
    const restMatch = trim(raw).match(/^http:\/\/(.*)$/i);
    if (!restMatch) return null;
    const hpMatch = restMatch[1].match(/^[^/?#]*/);
    const hostport = hpMatch ? hpMatch[0] : "";
    const splitMatch = hostport.match(/^(.*):(\d+)$/);
    if (!splitMatch) return null;
    const host = splitMatch[1];
    const port = splitMatch[2];
    if (!validPort(port)) return null;
    const lower = host.toLowerCase();
    if (lower === "127.0.0.1" || lower === "localhost" || lower === "0.0.0.0") return `http://127.0.0.1:${Number(port)}`;
    if (lower === "[::1]" || lower === "[::]") return `http://[::1]:${Number(port)}`;
    return null;
}

// Parses the service registration block produced by `serviceSidecarScript`, preferring a
// normalized URL match with `service status`, rejecting dead PIDs (`alive=0`), and normalizing
// loopback URLs. Returns `{ url, password, pid }` or `null`.
runtime.parseServiceRegistration = function parseServiceRegistration(output, marker) {
    if (typeof output !== "string" || typeof marker !== "string" || marker.length === 0) return null;
    const normalized = "\n" + output.replace(/\r\n?/g, "\n") + "\n";
    const begin = `\n__OC_WSL_REG_BEGIN_${marker}__\n`;
    const end = `\n__OC_WSL_REG_END_${marker}__\n`;
    const start = normalized.indexOf(begin);
    if (start === -1) return null;
    const stop = normalized.indexOf(end, start + begin.length);
    if (stop === -1) return null;
    const block = "\n" + normalized.slice(start + begin.length, stop) + "\n";
    const itemBegin = `\n__OC_WSL_ITEM_BEGIN_${marker}__`;
    const itemEnd = `\n__OC_WSL_ITEM_END_${marker}__\n`;
    const firstItem = block.indexOf(itemBegin);
    let status = null;
    let watcherPid = null;
    for (const line of (firstItem === -1 ? block : block.slice(0, firstItem)).split("\n")) {
        if (line.startsWith("STATUS=")) {
            const s = trim(line.slice(7));
            if (s.length > 0) status = s;
        } else if (line.startsWith("watcher_pid=")) {
            const raw = trim(line.slice(12));
            const n = /^[1-9]\d{0,14}$/.test(raw) ? Number(raw) : 0;
            watcherPid = watcherPid === null && isPositiveInt(n) ? n : -1;
        }
    }
    if (watcherPid === -1) return null;
    const candidates = [];
    let pos = firstItem === -1 ? block.length : firstItem;
    while (pos < block.length) {
        const b = block.indexOf(itemBegin, pos);
        if (b === -1) break;
        const headerEnd = block.indexOf("\n", b + itemBegin.length);
        if (headerEnd === -1) break;
        const header = trim(block.slice(b + itemBegin.length, headerEnd));
        const aliveMatch = header.match(/^alive=(1|0|unknown)$/);
        if (header.length > 0 && !aliveMatch) {
            pos = headerEnd + 1;
            continue;
        }
        const alive = aliveMatch ? aliveMatch[1] : "unknown";
        const e = block.indexOf(itemEnd, headerEnd);
        if (e === -1) break;
        const payload = trim(block.slice(headerEnd + 1, e));
        pos = e + itemEnd.length - 1;
        if (alive === "0") continue;
        const v = decode(payload);
        const url = v !== null && typeof v === "object" && !Array.isArray(v) ? normalizeLoopbackUrl(v.url) : null;
        if (
            url !== null &&
            v.alive !== false &&
            v.alive !== 0 &&
            (v.password === undefined || v.password === null || typeof v.password === "string") &&
            isPositiveInt(v.pid)
        ) {
            candidates.push({ url, password: typeof v.password === "string" ? v.password : "", pid: v.pid, alive });
        }
    }
    const statusStopped = status !== null && status.toLowerCase() === "stopped";
    const statusUrl = status !== null && !statusStopped ? normalizeLoopbackUrl(status) : null;
    const pick = (list) => list.find((c) => c.alive === "1") || list[0] || null;
    const chosen =
        statusUrl !== null
            ? pick(candidates.filter((c) => c.url === statusUrl)) || pick(candidates)
            : statusStopped
              ? candidates.find((c) => c.alive === "1") || null
              : pick(candidates);
    if (!chosen || (watcherPid !== null && chosen.pid !== watcherPid)) return null;
    return { url: chosen.url, password: chosen.password, pid: chosen.pid };
};

// Removes complete `BEGIN...END` registration blocks and any incomplete trailing `BEGIN...` slice
// so service passwords never reach logs or error tails.
runtime.stripServiceRegistration = function stripServiceRegistration(text, marker) {
    if (typeof text !== "string") return "";
    if (text.length === 0 || typeof marker !== "string" || marker.length === 0) return text;
    const begin = `__OC_WSL_REG_BEGIN_${marker}__`;
    const end = `__OC_WSL_REG_END_${marker}__`;
    let out = text;
    while (true) {
        const start = out.indexOf(begin);
        if (start === -1) return out;
        const stop = out.indexOf(end, start + begin.length);
        if (stop === -1) return out.slice(0, start);
        out = out.slice(0, start) + out.slice(stop + end.length);
    }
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
