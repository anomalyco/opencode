// `ssh` itself (Desktop's `command.ts`, `remote-cli.ts`, `bootstrap.ts`): the target a user
// types, the options every connection takes, the tunnel's, and the scripts run on the host to
// find, install and start its OpenCode service and read its registration.

const decode = require("./decode");

const command = {};

command.failure = function failure(code, detail) {
    return { code, detail: detail || "" };
};

command.quote = function quote(value) {
    return "'" + value.replace(/'/g, "'\\''") + "'";
};

const OPTIONS = Object.freeze({
    hostname: true,
    user: true,
    port: true,
    identityfile: true,
    identityagent: true,
    identitiesonly: true,
    proxyjump: true,
    proxycommand: true,
    connecttimeout: true,
    addressfamily: true,
});

function hasOwn(obj, key) {
    return Object.prototype.hasOwnProperty.call(obj, key);
}

function isSpace(c) {
    return /^\s$/.test(c);
}

function validPort(value) {
    if (!/^\d+$/.test(value)) {
        return false;
    }
    const n = Number(value);
    return Number.isFinite(n) && n >= 1 && n <= 65535;
}

// Parses `host`, `user@host`, `user@host:2222`, `[ipv6]:2222`, or `ssh://user@host:2222`.
function parseDestination(raw) {
    let text = raw;
    let isUri = false;
    if (/^ssh:\/\//i.test(text)) {
        isUri = true;
        text = text.slice(6).replace(/\/+$/, "");
        if (!text || text.includes("/") || text.includes("?") || text.includes("#")) {
            return null;
        }
    }
    if (!text || !/^[A-Za-z0-9_@.:[\]%-]+$/.test(text) || text.startsWith("-")) {
        return null;
    }
    const at = text.lastIndexOf("@");
    let user = "";
    let addr = text;
    if (at !== -1) {
        user = text.slice(0, at);
        addr = text.slice(at + 1);
        if (!user || !addr || user.includes(":") || user.includes("@")) {
            return null;
        }
    }
    let hostPart = addr;
    let port = null;
    if (addr.startsWith("[")) {
        const close = addr.indexOf("]");
        if (close === -1) {
            return null;
        }
        hostPart = addr.slice(1, close);
        const rest = addr.slice(close + 1);
        if (!hostPart) {
            return null;
        }
        if (rest.length > 0) {
            if (!rest.startsWith(":")) {
                return null;
            }
            const p = rest.slice(1);
            if (!validPort(p)) {
                return null;
            }
            port = p;
        }
    } else {
        const firstColon = addr.indexOf(":");
        const lastColon = addr.lastIndexOf(":");
        if (firstColon !== -1 && firstColon === lastColon) {
            // Single colon: `host:port` (bare IPv6 literals contain multiple colons).
            hostPart = addr.slice(0, firstColon);
            const p = addr.slice(firstColon + 1);
            if (!hostPart || !validPort(p)) {
                return null;
            }
            port = p;
        } else if (isUri && firstColon !== -1) {
            return null;
        }
    }
    if (!hostPart || hostPart.startsWith("-")) {
        return null;
    }
    const host = user ? `${user}@${hostPart}` : hostPart;
    return { host, port };
}

// `parseTarget`: `host`, `user@host`, `user@host:port`, `ssh://user@host:port`, or an `ssh`
// command with only connection options (`-p -l -i -F -J`, `-o` for a few, `-4 -6 -C -A -a`)
// and no remote command. Null when it isn't one.
command.parseTarget = function parseTarget(input) {
    const tokens = [];
    let word = "";
    let quote = null;
    let started = false;
    const chars = Array.from(input);
    let i = 0;
    while (i < chars.length) {
        const c = chars[i];
        if (c === "\n" || c === "\r" || c === "\0") {
            return null;
        }
        const nextc = chars[i + 1];
        if (
            c === "\\" &&
            quote !== "'" &&
            nextc !== undefined &&
            (isSpace(nextc) || nextc === "\\" || nextc === '"' || nextc === "'")
        ) {
            word += nextc;
            started = true;
            i += 2;
            continue;
        }
        if (quote !== null) {
            if (c === quote) {
                quote = null;
            } else {
                word += c;
            }
        } else if (c === "'" || c === '"') {
            quote = c;
            started = true;
        } else if (isSpace(c)) {
            if (started) {
                tokens.push(word);
            }
            word = "";
            started = false;
        } else {
            word += c;
            started = true;
        }
        i += 1;
    }
    if (quote !== null) {
        return null;
    }
    if (started) {
        tokens.push(word);
    }
    if (tokens[0] === "ssh") {
        tokens.shift();
    }
    const args = [];
    while (tokens.length > 0 && tokens[0].startsWith("-")) {
        const token = tokens.shift();
        if (token === "-4" || token === "-6" || token === "-C" || token === "-A" || token === "-a") {
            args.push(token);
            continue;
        }
        const flag = token.slice(0, 2);
        if (!(flag === "-p" || flag === "-l" || flag === "-i" || flag === "-F" || flag === "-J" || flag === "-o")) {
            return null;
        }
        const value = token.length > 2 ? token.slice(2) : tokens.shift();
        if (!value || value.length === 0 || value.startsWith("-")) {
            return null;
        }
        if (flag === "-p" && !validPort(value)) {
            return null;
        }
        if (flag === "-o") {
            const match = value.match(/^[^=\s]*/);
            const key = (match ? match[0] : "").toLowerCase();
            if (!hasOwn(OPTIONS, key)) {
                return null;
            }
        }
        args.push(flag, value);
    }
    if (tokens.length !== 1 || !tokens[0]) {
        return null;
    }
    const dest = parseDestination(tokens[0]);
    if (!dest) {
        return null;
    }
    if (dest.port !== null) {
        let hasPort = false;
        for (let k = 0; k < args.length; k += 1) {
            if (args[k] === "-p") {
                hasPort = true;
                break;
            }
        }
        if (!hasPort) {
            args.push("-p", dest.port);
        }
    }
    return { host: dest.host, args };
};

// `sshArgs`: every connection's options, then the target's.
command.sshArgs = function sshArgs(target) {
    return [
        "-T",
        "-o",
        "ConnectTimeout=10",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=3",
        "-o",
        "RemoteCommand=none",
        "-o",
        "RequestTTY=no",
        "-o",
        "PermitLocalCommand=no",
        ...target.args,
    ];
};

// `tunnelArgs`: forwards `127.0.0.1:local` to the remote service and keeps a session open on
// stdin, which the tunnel's process owns.
command.tunnelArgs = function tunnelArgs(target, localPort, remoteHost, remotePort) {
    return [
        "-o",
        "ControlMaster=no",
        "-o",
        "ControlPersist=no",
        ...command.sshArgs(target),
        "-o",
        "ExitOnForwardFailure=yes",
        "-L",
        `127.0.0.1:${localPort}:${remoteHost}:${remotePort}`,
        target.host,
        "sh -c 'exec cat >/dev/null'",
    ];
};

function trim(s) {
    return s.trim();
}

// What a failed command said, without the service's private registration.
command.failureDetail = function failureDetail(code, stdout, stderr) {
    let out = stdout.replace(/OPENCODE_SSH_REGISTRATION_BEGIN[\s\S]*?OPENCODE_SSH_REGISTRATION_END/g, "");
    out = out.replace(/OPENCODE_SSH_REGISTRATION_BEGIN[\s\S]*$/, "");
    const parts = [];
    for (const p of [trim(stderr), trim(out)]) {
        if (p.length > 0) {
            parts.push(p);
        }
    }
    if (parts.length === 0) {
        return '{"exitCode":' + (code !== null && code !== undefined ? String(code) : "null") + "}";
    }
    return parts.join("\n");
};

const REGISTRATION =
    'status=$("$cli" service status) || exit 0\n' +
    'if [ "$status" = stopped ]; then exit 0; fi\n' +
    "printf 'OPENCODE_SSH_STATUS=%s\\n' \"$status\"\n" +
    'for file in "${XDG_STATE_HOME:-$HOME/.local/state}"/opencode/service*.json; do\n' +
    '  if [ ! -f "$file" ]; then continue; fi\n' +
    "  printf 'OPENCODE_SSH_REGISTRATION_BEGIN\\n'\n" +
    '  cat "$file"\n' +
    "  printf '\\nOPENCODE_SSH_REGISTRATION_END\\n'\n" +
    "done\n";

// The CLI on PATH, the managed one, or one this app installed, then its service's registration.
command.discoverScript = function discoverScript() {
    return (
        'set -eu\ncli=$(command -v opencode || true)\nif [ -z "$cli" ] && [ -x "$HOME/.opencode/bin/opencode" ]; then cli="$HOME/.opencode/bin/opencode"; fi\nif [ -z "$cli" ]; then\n  for binary in "$HOME"/\'.opencode/desktop-ssh\'/*/opencode; do\n    if [ -x "$binary" ]; then cli="$binary"; fi\n  done\nfi\nif [ -n "$cli" ]; then printf \'%s\\n\' "$cli"; fi\nif [ -z "$cli" ]; then exit 0; fi\n' +
        REGISTRATION
    );
};

command.validVersion = function validVersion(version) {
    return version === "local" || (/^\d/.test(version) && /^[A-Za-z0-9.+-]+$/.test(version));
};

command.binaryPath = function binaryPath(version) {
    return `$HOME/.opencode/desktop-ssh/${version}/opencode`;
};

command.startScript = function startScript(version) {
    return `set -eu\ncli="${command.binaryPath(version)}"\n"$cli" service start\n` + REGISTRATION;
};

command.versionScript = function versionScript(cmd) {
    return `if [ -x ${cmd} ]; then ${cmd} --version 2>/dev/null || true; fi\n`;
};

command.PROBE_SCRIPT =
    'set -eu\nos=$(uname -s | tr \'[:upper:]\' \'[:lower:]\')\narch=$(uname -m)\ncase "$os" in linux|darwin) ;; *) exit 2 ;; esac\ncase "$arch" in x86_64|amd64) arch=x64 ;; aarch64|arm64) arch=arm64 ;; *) exit 2 ;; esac\ntarget="$os-$arch"\nif [ "$arch" = x64 ]; then target="$target-baseline"; fi\nif [ "$os" = linux ]; then\n  if [ -f /etc/alpine-release ] || (ldd --version 2>&1 | grep -qi musl); then target="$target-musl"; fi\nfi\nprintf \'OPENCODE_REMOTE_TARGET=%s\\n\' "$target"\n';

const ARCHIVES = Object.freeze({
    "linux-x64-baseline": true,
    "linux-arm64": true,
    "darwin-x64-baseline": true,
    "darwin-arm64": true,
    "linux-x64-baseline-musl": true,
    "linux-arm64-musl": true,
});

command.archiveUrl = function archiveUrl(target, version) {
    if (!hasOwn(ARCHIVES, target)) {
        return null;
    }
    return `https://registry.npmjs.org/@opencode/cli-${target}/-/cli-${target}-${version}.tgz`;
};

// Installs the CLI from `url` into this app's own folder on the host, checking that it runs.
command.installScript = function installScript(version, url) {
    const destination = command.quote(`.opencode/desktop-ssh/${version}/opencode`);
    return (
        'set -eu\numask 077\ndestination="$HOME"/' +
        destination +
        '\nmkdir -p "$(dirname "$destination")"\nstage=$(mktemp -d "$(dirname "$destination")/.install-XXXXXX")\ntrap \'rm -rf "$stage"\' EXIT\nurl=' +
        command.quote(url) +
        '\nif command -v curl >/dev/null 2>&1; then\n  curl -fsSL --connect-timeout 15 --max-time 180 "$url" -o "$stage/archive.tgz"\nelse\n  wget -T 180 -O "$stage/archive.tgz" "$url"\nfi\ntar -xzf "$stage/archive.tgz" -C "$stage"\nchmod 755 "$stage/package/bin/opencode"\n"$stage/package/bin/opencode" --version >/dev/null\nmv "$stage/package/bin/opencode" "$destination"\n'
    );
};

command.parseVersion = function parseVersion(output) {
    for (const line of output.split(/[\r\n]+/)) {
        const t = trim(line);
        if (t.length > 0) {
            const at = t.lastIndexOf(" v");
            return at !== -1 ? t.slice(at + 2) : t;
        }
    }
    return null;
};

// The service's registration the scripts print, when its URL is the one its status names.
command.parseRegistration = function parseRegistration(output) {
    let status = null;
    for (const line of output.split(/[\r\n]+/)) {
        const m = line.match(/^OPENCODE_SSH_STATUS=(.*)$/);
        if (m) {
            status = trim(m[1]);
        }
    }
    if (status === null) {
        return null;
    }
    const re = /OPENCODE_SSH_REGISTRATION_BEGIN([\s\S]*?)OPENCODE_SSH_REGISTRATION_END/g;
    let match = re.exec(output);
    while (match !== null) {
        const v = decode(trim(match[1]));
        if (
            v !== null &&
            typeof v === "object" &&
            !Array.isArray(v) &&
            typeof v.url === "string" &&
            typeof v.password === "string" &&
            v.url === status &&
            typeof v.pid === "number" &&
            v.pid > 0
        ) {
            return { url: v.url, password: v.password };
        }
        match = re.exec(output);
    }
    return null;
};

// The service's loopback address on the host, to forward to.
command.remoteAddress = function remoteAddress(url) {
    const restMatch = url.match(/^http:\/\/(.*)$/);
    if (!restMatch) {
        return [null, null];
    }
    const rest = restMatch[1];
    const hpMatch = rest.match(/^[^/]*/);
    const hostport = hpMatch ? hpMatch[0] : "";
    const splitMatch = hostport.match(/^(.*):(\d+)$/);
    let host = splitMatch ? splitMatch[1] : null;
    let port = splitMatch ? splitMatch[2] : null;
    if (host === null || (host.endsWith("]") && !hostport.startsWith("["))) {
        host = hostport;
        port = "80";
    }
    if (!(host === "127.0.0.1" || host === "localhost" || host === "0.0.0.0" || host === "[::]" || host === "[::1]")) {
        return [null, null];
    }
    return [host === "[::1]" ? "[::1]" : "127.0.0.1", Number(port)];
};

// `sshHostname`: the host a target ends with, for display.
command.hostname = function hostname(target) {
    const words = target.match(/\S+/g);
    let last = words ? words[words.length - 1] : "";
    last = last.replace(/["'\\]/g, "").replace(/^ssh:\/\//i, "").replace(/\/+$/, "");
    if (last.endsWith("@")) {
        return "";
    }
    const parts = last.match(/[^@]+/g);
    let host = parts ? parts[parts.length - 1] : last;
    const bracketed = host.match(/^\[([^\]]+)\](?::\d+)?$/);
    if (bracketed) {
        return bracketed[1];
    }
    const firstColon = host.indexOf(":");
    if (firstColon !== -1 && firstColon === host.lastIndexOf(":")) {
        host = host.slice(0, firstColon);
    }
    return host;
};

// `sshName`: the name given, or the host the target ends with.
command.name = function name(config) {
    const n = trim(config.name || "");
    return n.length > 0 ? n : command.hostname(config.target);
};

module.exports = command;
