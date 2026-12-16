// WSL's commands and what they print (Desktop's `runtime.ts`, `remote-cli.ts`): `wsl.exe`'s
// arguments, the scripts run inside a distro, and the parsers for `--list --verbose`,
// `--list --online` and `opencode --version`.

const decode = require("./decode");

const runtime = {};

// How long a `wsl.exe` command may take: long enough for a cold start, short enough to fail
// fast on a wedged distro.
runtime.TIMEOUT = 20;
// Installs (WSL, a distro, OpenCode).
runtime.INSTALL_TIMEOUT = 15 * 60;
// How long a started server has to answer `/api/info`.
runtime.HEALTH_TIMEOUT = 30;
// How long to probe a shared WSL service over Windows loopback before falling back to a sidecar.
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

// The managed CLI's path, when installed.
runtime.DISCOVER_SCRIPT =
    'cli=""\nif [ -z "$cli" ] && [ -x "$HOME/.opencode/bin/opencode" ]; then cli="$HOME/.opencode/bin/opencode"; fi\nif [ -n "$cli" ]; then printf \'%s\\n\' "$cli"; fi\n';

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

// Strip Windows `/mnt/*` entries from PATH using POSIX sh so WSL commands don't resolve Windows shims.
const STRIP_MNT_PATH =
    'new_path=""\n' +
    'old_ifs="$IFS"\n' +
    "set -f\n" +
    "IFS=:\n" +
    'for dir in $PATH; do\n' +
    '  case "$dir" in /mnt/[a-zA-Z] | /mnt/[a-zA-Z]/*) continue ;; esac\n' +
    '  if [ -n "$dir" ]; then new_path="${new_path:+$new_path:}$dir"; fi\n' +
    "done\n" +
    'IFS="$old_ifs"\n' +
    "set +f\n" +
    'PATH="$new_path"\n' +
    "export PATH\n";

// Dump live managed service registrations (mirrors `packages/desktop/plugins/ssh/command.js`).
const DUMP_REGISTRATIONS =
    'status=""\n' +
    'if [ -n "${cli:-}" ]; then\n' +
    '  status=$("$cli" service status 2>/dev/null || true)\n' +
    "fi\n" +
    'if [ -n "$status" ]; then\n' +
    "  printf 'OPENCODE_WSL_STATUS=%s\\n' \"$status\"\n" +
    "fi\n" +
    'for file in "${XDG_STATE_HOME:-$HOME/.local/state}"/opencode/service*.json; do\n' +
    '  if [ ! -f "$file" ]; then continue; fi\n' +
    "  alive=unknown\n" +
    '  pid=$(sed -n \'s/.*"pid"[[:space:]]*:[[:space:]]*\\([0-9][0-9]*\\).*/\\1/p\' "$file" 2>/dev/null | head -n 1 || true)\n' +
    '  if [ -n "$pid" ]; then\n' +
    '    if kill -0 "$pid" 2>/dev/null; then alive=1; else alive=0; fi\n' +
    "  fi\n" +
    "  printf 'OPENCODE_WSL_REGISTRATION_BEGIN alive=%s\\n' \"$alive\"\n" +
    '  cat "$file"\n' +
    "  printf '\\nOPENCODE_WSL_REGISTRATION_END\\n'\n" +
    "done\n";

// Discovers the managed CLI, service config (`disabled`), and any live shared service registration.
runtime.discoverServiceScript = function discoverServiceScript() {
    return (
        "set -eu\n" +
        STRIP_MNT_PATH +
        'export XDG_STATE_HOME="${XDG_STATE_HOME:-$HOME/.local/state}"\n' +
        'cli=""\n' +
        'if [ -x "$HOME/.opencode/bin/opencode" ]; then cli="$HOME/.opencode/bin/opencode"; fi\n' +
        'if [ -z "$cli" ]; then cli=$(command -v opencode 2>/dev/null || true); fi\n' +
        'if [ -n "$cli" ]; then printf \'OPENCODE_WSL_CLI=%s\\n\' "$cli"; fi\n' +
        'cfg="${OPENCODE_CONFIG_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/opencode}/service.json"\n' +
        'if [ -f "$cfg" ]; then\n' +
        "  printf 'OPENCODE_WSL_SERVICE_CONFIG_BEGIN\\n'\n" +
        '  cat "$cfg"\n' +
        "  printf '\\nOPENCODE_WSL_SERVICE_CONFIG_END\\n'\n" +
        "fi\n" +
        DUMP_REGISTRATIONS
    );
};

// Starts the distro's shared background service with clean WSL env, then dumps its registration.
runtime.startServiceScript = function startServiceScript(opencode) {
    return (
        "set -eu\n" +
        'cd "$HOME" || cd /\n' +
        STRIP_MNT_PATH +
        "export WSLENV=\n" +
        "export OPENCODE_EXPERIMENTAL_DISABLE_FILEWATCHER=true\n" +
        'export XDG_STATE_HOME="${XDG_STATE_HOME:-$HOME/.local/state}"\n' +
        `cli=${runtime.quote(opencode)}\n` +
        '"$cli" service start >/dev/null\n' +
        DUMP_REGISTRATIONS
    );
};

// Stops the distro's shared background service cleanly (used before updating the CLI binary).
runtime.stopServiceScript = function stopServiceScript(opencode) {
    return (
        "set -eu\n" +
        'export XDG_STATE_HOME="${XDG_STATE_HOME:-$HOME/.local/state}"\n' +
        `${runtime.quote(opencode)} service stop >/dev/null 2>&1 || true\n`
    );
};

// Zero-CPU PID watcher: keeps the WSL2 VM alive while Desktop is attached and exits as soon as
// the shared service process exits, without killing the service when Desktop closes the watcher.
runtime.watchPidScript = function watchPidScript(pid) {
    const n = Number(pid);
    if (!Number.isInteger(n) || n <= 0) {
        return null;
    }
    return `tail --pid=${n} -f /dev/null 2>/dev/null || while kill -0 ${n} 2>/dev/null; do sleep 1; done`;
};

function validPort(value) {
    if (!/^\d+$/.test(value)) {
        return false;
    }
    const n = Number(value);
    return Number.isFinite(n) && n >= 1 && n <= 65535;
}

// Normalizes a loopback/wildcard HTTP registration URL for Windows localhost forwarding.
runtime.loopbackUrl = function loopbackUrl(url) {
    if (typeof url !== "string") {
        return null;
    }
    const restMatch = trim(url).match(/^http:\/\/(.*)$/i);
    if (!restMatch) {
        return null;
    }
    const hpMatch = restMatch[1].match(/^[^/?#]*/);
    const hostport = hpMatch ? hpMatch[0] : "";
    const splitMatch = hostport.match(/^(.*):(\d+)$/);
    if (!splitMatch) {
        return null;
    }
    const host = splitMatch[1].toLowerCase();
    const port = splitMatch[2];
    if (!validPort(port)) {
        return null;
    }
    if (host === "127.0.0.1" || host === "localhost" || host === "0.0.0.0" || host === "[::]") {
        return `http://127.0.0.1:${Number(port)}`;
    }
    if (host === "[::1]") {
        return `http://[::1]:${Number(port)}`;
    }
    return null;
};

// Parses `discoverServiceScript` / `startServiceScript` output into `{ cli, disabled, registration }`.
runtime.parseServiceDiscovery = function parseServiceDiscovery(output) {
    let cli = null;
    let status = null;
    for (const line of output.split(/[\r\n]+/)) {
        const cliMatch = line.match(/^OPENCODE_WSL_CLI=(.+)$/);
        if (cliMatch) {
            const p = trim(cliMatch[1]);
            if (p.length > 0 && !/[\r\n\0]/.test(p)) {
                cli = p;
            }
        }
        const statusMatch = line.match(/^OPENCODE_WSL_STATUS=(.*)$/);
        if (statusMatch) {
            const s = trim(statusMatch[1]);
            if (s.length > 0) {
                status = s;
            }
        }
    }
    let disabled = false;
    const cfgMatch = /OPENCODE_WSL_SERVICE_CONFIG_BEGIN[\r\n]+([\s\S]*?)OPENCODE_WSL_SERVICE_CONFIG_END/.exec(output);
    if (cfgMatch) {
        const cfg = decode(trim(cfgMatch[1]));
        if (cfg !== null && typeof cfg === "object" && !Array.isArray(cfg) && cfg.disabled === true) {
            disabled = true;
        }
    }
    const statusStopped = status !== null && status.toLowerCase() === "stopped";
    const statusUrl = status !== null && !statusStopped ? runtime.loopbackUrl(status) : null;
    const candidates = [];
    const re =
        /OPENCODE_WSL_REGISTRATION_BEGIN(?: alive=(1|0|unknown))?[\r\n]+([\s\S]*?)OPENCODE_WSL_REGISTRATION_END/g;
    let match = re.exec(output);
    while (match !== null) {
        const alive = match[1] || "unknown";
        const v = decode(trim(match[2]));
        const url = v && typeof v === "object" && !Array.isArray(v) ? runtime.loopbackUrl(v.url) : null;
        if (
            alive !== "0" &&
            url !== null &&
            (v.password === undefined || v.password === null || typeof v.password === "string") &&
            typeof v.pid === "number" &&
            Number.isInteger(v.pid) &&
            v.pid > 0
        ) {
            candidates.push({
                url,
                password: typeof v.password === "string" ? v.password : "",
                pid: v.pid,
                alive,
            });
        }
        match = re.exec(output);
    }
    const pick = (list) => list.find((c) => c.alive === "1") || list[0] || null;
    let registration = null;
    if (statusUrl !== null) {
        registration = pick(candidates.filter((c) => c.url === statusUrl)) || pick(candidates);
    } else if (statusStopped) {
        registration = candidates.find((c) => c.alive === "1") || null;
    } else {
        registration = pick(candidates);
    }
    return { cli, disabled, registration };
};

// The server's script: off the Windows PATH, a password, no file watcher, `serve` on `port`.
runtime.sidecarScript = function sidecarScript(opencode, password, port, packaged) {
    return [
        "set -euo pipefail",
        'cd "$HOME" || cd /',
        'PATH=$(awk -v RS=: -v ORS=: \'$0 !~ /^\\/mnt\\//\' <<<"$PATH" | sed "s/:$//")',
        "export PATH",
        "export WSLENV=",
        "export OPENCODE_EXPERIMENTAL_DISABLE_FILEWATCHER=true",
        "export OPENCODE_CLIENT=desktop",
        `export OPENCODE_SERVER_PASSWORD=${runtime.quote(password)}`,
        'export XDG_STATE_HOME="$HOME/.local/state"',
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
