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

// User-authored connection options allowlisted for `-o` (matches upstream
// `packages/gui-plugins/src/ssh/command.ts`). `ProxyCommand` (and `-F` below) stay allowlisted
// for legitimate Cloudflare Access, AWS SSM, and bastion targets; execution-hijack options
// (`LocalCommand`, `PermitLocalCommand`, `RemoteCommand`) and trailing remote commands stay blocked.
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
    connectionattempts: true,
    addressfamily: true,
    serveraliveinterval: true,
    serveralivecountmax: true,
    tcpkeepalive: true,
    stricthostkeychecking: true,
    userknownhostsfile: true,
    forwardagent: true,
    compression: true,
    ipqos: true,
    batchmode: true,
    controlmaster: true,
    controlpath: true,
    controlpersist: true,
    pubkeyauthentication: true,
    preferredauthentications: true,
    passwordauthentication: true,
    kbdinteractiveauthentication: true,
    hostkeyalgorithms: true,
    pubkeyacceptedalgorithms: true,
    pubkeyacceptedkeytypes: true,
    bindaddress: true,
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

// SSH options that consume a following argument token, used to pair option tokens
// cleanly when canonicalizing independent option ordering for `targetKey`.
const VALUE_FLAGS = Object.freeze({
    "-b": true,
    "-c": true,
    "-D": true,
    "-E": true,
    "-e": true,
    "-F": true,
    "-I": true,
    "-i": true,
    "-J": true,
    "-L": true,
    "-l": true,
    "-m": true,
    "-O": true,
    "-o": true,
    "-p": true,
    "-Q": true,
    "-R": true,
    "-S": true,
    "-W": true,
    "-w": true,
});

function canonicalizeArgs(args) {
    const groups = new Map();
    let i = 0;
    while (i < args.length) {
        const token = args[i];
        let flag = token;
        let group;
        if (hasOwn(VALUE_FLAGS, token) && i + 1 < args.length) {
            group = [token, args[i + 1]];
            i += 2;
        } else if (token.length > 2 && hasOwn(VALUE_FLAGS, token.slice(0, 2))) {
            flag = token.slice(0, 2);
            group = [flag, token.slice(2)];
            i += 1;
        } else {
            group = [token];
            i += 1;
        }
        let entries = groups.get(flag);
        if (!entries) {
            entries = [];
            groups.set(flag, entries);
        }
        entries.push(group);
    }
    const flags = Array.from(groups.keys()).sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
    const out = [];
    for (const flag of flags) {
        for (const group of groups.get(flag)) {
            for (const item of group) {
                out.push(item);
            }
        }
    }
    return out;
}

// Canonical identity for an SSH target so equivalent forms (`ssh example`, `example`,
// `user@host:2222`, `ssh -p 2222 user@host`, `ssh -C -p 2222 example` vs
// `ssh -p 2222 -C example`) resolve to the same key without parsed/raw collisions.
command.targetKey = function targetKey(input) {
    const trimmed = typeof input === "string" ? input.trim() : "";
    if (trimmed.length === 0) {
        return "";
    }
    const parsed = command.parseTarget(trimmed);
    if (!parsed) {
        return "raw:" + trimmed;
    }
    return "parsed:" + JSON.stringify([parsed.host, canonicalizeArgs(parsed.args)]);
};

command.hasOption = function hasOption(args, name) {
    const wanted = name.toLowerCase();
    for (let i = 0; i < args.length; i += 1) {
        if (args[i] === "-o" && i + 1 < args.length) {
            const match = String(args[i + 1]).match(/^[^=\s]*/);
            if ((match ? match[0] : "").toLowerCase() === wanted) {
                return true;
            }
            i += 1;
        }
    }
    return false;
};

// `sshArgs`: security invariants first (first-wins in OpenSSH), then the target's options,
// then default timeout/keepalive fallbacks so explicit user options still take effect.
command.sshArgs = function sshArgs(target) {
    return [
        "-T",
        "-o",
        "RemoteCommand=none",
        "-o",
        "RequestTTY=no",
        "-o",
        "PermitLocalCommand=no",
        ...target.args,
        "-o",
        "ConnectTimeout=10",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=3",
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

function stripRegistrations(text) {
    return text
        .replace(/OPENCODE_SSH_REGISTRATION_BEGIN[\s\S]*?OPENCODE_SSH_REGISTRATION_END/g, "")
        .replace(/OPENCODE_SSH_REGISTRATION_BEGIN[\s\S]*$/, "");
}

// What a failed command said, without the service's private registration.
command.failureDetail = function failureDetail(code, stdout, stderr) {
    const out = stripRegistrations(stdout);
    const err = stripRegistrations(stderr);
    const parts = [];
    for (const p of [trim(err), trim(out)]) {
        if (p.length > 0) {
            parts.push(p);
        }
    }
    if (parts.length === 0) {
        return '{"exitCode":' + (code !== null && code !== undefined ? String(code) : "null") + "}";
    }
    return parts.join("\n");
};

// Safe error detail for the UI: strips registration blocks and drops bare exit codes.
command.diagnosticDetail = function diagnosticDetail(detail) {
    if (typeof detail !== "string") {
        return null;
    }
    const text = trim(stripRegistrations(detail).replace(/\r\n?/g, "\n"));
    if (text.length === 0 || /^\{"exitCode":(?:-?\d+|null)\}$/.test(text)) {
        return null;
    }
    return text;
};

command.isPortInUse = function isPortInUse(detail) {
    return typeof detail === "string" && /\bEADDRINUSE\b|already in use/i.test(detail);
};

const DUMP_REGISTRATIONS =
    'for file in "${XDG_STATE_HOME:-$HOME/.local/state}"/opencode/service*.json; do\n' +
    '  if [ ! -f "$file" ]; then continue; fi\n' +
    "  alive=unknown\n" +
    '  pid=$(sed -n \'s/.*"pid"[[:space:]]*:[[:space:]]*\\([0-9][0-9]*\\).*/\\1/p\' "$file" 2>/dev/null | head -n 1 || true)\n' +
    '  if [ -n "$pid" ]; then\n' +
    '    if kill -0 "$pid" 2>/dev/null; then alive=1; else alive=0; fi\n' +
    "  fi\n" +
    "  printf 'OPENCODE_SSH_REGISTRATION_BEGIN alive=%s\\n' \"$alive\"\n" +
    '  cat "$file"\n' +
    "  printf '\\nOPENCODE_SSH_REGISTRATION_END\\n'\n" +
    "done\n";

const REGISTRATION =
    'status=""\n' +
    'if [ -n "${cli:-}" ]; then\n' +
    '  status=$("$cli" service status 2>/dev/null || true)\n' +
    "fi\n" +
    'if [ -n "$status" ]; then\n' +
    "  printf 'OPENCODE_SSH_STATUS=%s\\n' \"$status\"\n" +
    "fi\n" +
    DUMP_REGISTRATIONS;

// The CLI on PATH, the managed one, or one this app installed, plus any live service registration
// (even if no CLI was found on PATH or `service status` didn't report a URL).
command.discoverScript = function discoverScript() {
    return (
        'set -eu\n' +
        'cli=$(command -v opencode || true)\n' +
        'if [ -z "$cli" ] && [ -x "$HOME/.opencode/bin/opencode" ]; then cli="$HOME/.opencode/bin/opencode"; fi\n' +
        'if [ -z "$cli" ]; then\n' +
        '  for binary in "$HOME"/\'.opencode/desktop-ssh\'/*/opencode; do\n' +
        '    if [ -x "$binary" ]; then cli="$binary"; fi\n' +
        "  done\n" +
        "fi\n" +
        'if [ -n "$cli" ]; then printf \'OPENCODE_SSH_CLI=%s\\n\' "$cli"; fi\n' +
        REGISTRATION
    );
};

command.parseCli = function parseCli(output) {
    let cli = null;
    for (const line of output.split(/[\r\n]+/)) {
        const m = line.match(/^OPENCODE_SSH_CLI=(.+)$/);
        if (m) {
            const p = trim(m[1]);
            if (p.length > 0 && !/[\r\n\0]/.test(p)) {
                cli = p;
            }
        }
    }
    return cli;
};

command.validVersion = function validVersion(version) {
    return version === "local" || (/^\d/.test(version) && /^[A-Za-z0-9.+-]+$/.test(version));
};

command.binaryPath = function binaryPath(version) {
    return `$HOME/.opencode/desktop-ssh/${version}/opencode`;
};

command.startCliScript = function startCliScript(cliPath) {
    return `set -eu\ncli=${command.quote(cliPath)}\n"$cli" service start\n` + REGISTRATION;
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

command.latestMetadataUrl = function latestMetadataUrl(target) {
    if (!hasOwn(ARCHIVES, target)) {
        return null;
    }
    return `https://registry.npmjs.org/@opencode/cli-${target}/latest`;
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

function sameRemoteUrl(a, b) {
    if (typeof a !== "string" || typeof b !== "string") {
        return false;
    }
    const normA = trim(a).replace(/\/+$/, "").toLowerCase();
    const normB = trim(b).replace(/\/+$/, "").toLowerCase();
    if (normA === normB) {
        return true;
    }
    const [ha, pa] = command.remoteAddress(a);
    const [hb, pb] = command.remoteAddress(b);
    return ha !== null && pa !== null && ha === hb && pa === pb;
}

// The service's registration from `service*.json`: prefers a normalized URL match with
// `OPENCODE_SSH_STATUS`, connects to a valid loopback `OPENCODE_SSH_STATUS` URL directly rather
// than hijacking an unrelated `service*.json`, falls back to a live registration only when no
// loopback status URL was reported, and skips confirmed-dead PIDs.
command.parseRegistration = function parseRegistration(output) {
    let status = null;
    for (const line of output.split(/[\r\n]+/)) {
        const m = line.match(/^OPENCODE_SSH_STATUS=(.*)$/);
        if (m) {
            const s = trim(m[1]);
            if (s.length > 0) {
                status = s;
            }
        }
    }
    const statusStopped = status !== null && status.toLowerCase() === "stopped";
    const statusUrl = status !== null && !statusStopped ? status : null;
    const candidates = [];
    const re = /OPENCODE_SSH_REGISTRATION_BEGIN(?: alive=(1|0|unknown))?[\r\n]+([\s\S]*?)OPENCODE_SSH_REGISTRATION_END/g;
    let match = re.exec(output);
    while (match !== null) {
        const alive = match[1] || "unknown";
        const v = decode(trim(match[2]));
        if (
            alive !== "0" &&
            v !== null &&
            typeof v === "object" &&
            !Array.isArray(v) &&
            typeof v.url === "string" &&
            trim(v.url).length > 0 &&
            (v.password === undefined || v.password === null || typeof v.password === "string") &&
            typeof v.pid === "number" &&
            Number.isFinite(v.pid) &&
            v.pid > 0 &&
            command.remoteAddress(v.url)[0] !== null
        ) {
            candidates.push({
                url: trim(v.url),
                password: typeof v.password === "string" ? v.password : "",
                alive,
            });
        }
        match = re.exec(output);
    }
    const pick = (list) => list.find((c) => c.alive === "1") || list[0] || null;
    if (statusUrl !== null) {
        const matched = pick(candidates.filter((c) => sameRemoteUrl(c.url, statusUrl)));
        if (matched) {
            return { url: matched.url, password: matched.password };
        }
        if (command.remoteAddress(statusUrl)[0] !== null) {
            return { url: statusUrl, password: "" };
        }
        const fallback = pick(candidates);
        return fallback ? { url: fallback.url, password: fallback.password } : null;
    }
    if (statusStopped) {
        const live = candidates.find((c) => c.alive === "1");
        return live ? { url: live.url, password: live.password } : null;
    }
    const fallback = pick(candidates);
    return fallback ? { url: fallback.url, password: fallback.password } : null;
};

// The service's loopback address on the host, to forward to.
command.remoteAddress = function remoteAddress(url) {
    if (typeof url !== "string") {
        return [null, null];
    }
    const restMatch = trim(url).match(/^http:\/\/(.*)$/i);
    if (!restMatch) {
        return [null, null];
    }
    const rest = restMatch[1];
    const hpMatch = rest.match(/^[^/?#]*/);
    const hostport = hpMatch ? hpMatch[0] : "";
    const splitMatch = hostport.match(/^(.*):(\d+)$/);
    let host = splitMatch ? splitMatch[1] : null;
    let port = splitMatch ? splitMatch[2] : null;
    if (host === null || (host.endsWith("]") && !hostport.startsWith("["))) {
        host = hostport;
        port = "80";
    }
    if (!validPort(port)) {
        return [null, null];
    }
    const lower = host.toLowerCase();
    if (!(lower === "127.0.0.1" || lower === "localhost" || lower === "0.0.0.0" || lower === "[::]" || lower === "[::1]")) {
        return [null, null];
    }
    return [lower === "[::1]" || lower === "[::]" ? "[::1]" : "127.0.0.1", Number(port)];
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
