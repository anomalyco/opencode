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
