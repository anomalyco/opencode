// The remote CLI is installed alongside any global CLI, just like SSH bootstrap.
const command = require("./command");

function release(version) {
    if (typeof version !== "string") return null;
    const build = /^0\.0\.0-(dev|beta|next)-(\d+)(?:\.(\d+))?$/.exec(version);
    if (build) return { channel: build[1], parts: [Number(build[2]), Number(build[3] || 0)] };
    if (/^\d+\.\d+\.\d+$/.test(version)) return { channel: "latest", parts: version.split(".").map(Number) };
    return null;
}

function newer(current, target) {
    for (let i = 0; i < current.parts.length; i++) {
        if (current.parts[i] !== target.parts[i]) return current.parts[i] < target.parts[i];
    }
    return false;
}

module.exports = async function update(ctx, server) {
    const Server = ctx.GetService("Server");
    const Http = ctx.GetService("Http");
    const Dialog = ctx.GetService("Dialog");
    const System = ctx.GetService("System");
    const Toast = ctx.GetService("Toast");
    const I18n = ctx.GetService("I18n");
    const options = { server: server.key, timeout: 5 };
    const name = server.name;

    async function info() {
        const res = await Server.RequestAsync("GET", "/api/info", null, options);
        return res.ok ? res.json : null;
    }

    async function shell(script, seconds, error) {
        const body = { command: `sh -c ${command.quote(script)}` };
        const res = await Server.RequestAsync("POST", "/api/shell", body, options);
        if (!res.ok) throw new Error(I18n.T("error.update"));
        if (!seconds) return;

        const path = "/api/shell/" + Server.EncodeUri(res.json.data.id);
        const until = System.Now() + seconds * 1000;
        while (System.Now() < until) {
            const status = await Server.RequestAsync("GET", path, null, options);
            if (!status.ok) break;
            const run = status.json.data;
            if (run.status === "exited" && run.exit === 0) return path;
            if (run.status !== "running") break;
            await task.wait(0.5);
        }
        throw new Error(I18n.T(error));
    }

    function loading(key) {
        return Toast.Show({ title: I18n.T(key, { name }), variant: "loading", persistent: true });
    }

    let progress = loading("check");
    try {
        const current = await info();
        if (!current) throw new Error(I18n.T("error.check"));
        const installed = release(current.version);
        if (!installed || !Number.isSafeInteger(current.pid) || current.pid < 1) throw new Error(I18n.T("error.managed"));
        const feed = await Http.FetchAsync({
            url: `https://opencode.ai/update/api/${installed.channel}/cli/npm?current=${current.version}`,
            timeout: 15,
        });
        const version = feed.ok && feed.json?.version;
        const target = release(version);
        if (!target || target.channel !== installed.channel) throw new Error(I18n.T("error.check"));
        progress.Dismiss();
        progress = null;
        if (!newer(installed, target)) {
            Toast.Show({ title: I18n.T("current", { name, version: current.version }) });
            return;
        }

        const confirmed = await Dialog.ConfirmAsync({
            title: I18n.T("confirm.title", { name }),
            body: I18n.T("confirm.body", { current: current.version, version }),
            confirmLabel: I18n.T("confirm.update"),
        });
        if (!confirmed) return;

        progress = loading("installing");
        // A foreground server can share a home with an unrelated background service.
        const check = `grep -Eq '"pid"[[:space:]]*:[[:space:]]*${current.pid}[[:space:]]*[,}]' "\${XDG_STATE_HOME:-$HOME/.local/state}/opencode/service.json" || exit 1\n`;
        const probe = await shell(check + command.PROBE_SCRIPT, 10, "error.managed");
        const output = await Server.RequestAsync("GET", probe + "/output", null, options);
        const platform = output.ok && /^OPENCODE_REMOTE_TARGET=(.+)$/m.exec(output.json.data.output);
        const url = platform && command.archiveUrl(platform[1], version);
        if (!url) throw new Error(I18n.T("error.platform"));
        await shell(command.installScript(version, url), 210, "error.install");

        progress.Dismiss();
        progress = loading("reconnecting");
        // Drop /api/shell's non-interactive defaults. Restart stops the daemon owning
        // this shell, so let the CLI finish independently and verify via the same server.
        await shell(check + `unset TERM NO_COLOR COLORTERM PAGER GIT_PAGER GH_PAGER GIT_TERMINAL_PROMPT GIT_EDITOR GIT_SEQUENCE_EDITOR
unset DEBIAN_FRONTEND CARGO_TERM_PROGRESS_WHEN PIP_NO_INPUT PIP_PROGRESS_BAR OPENCODE_TERMINAL
nohup "${command.binaryPath(version)}" service restart </dev/null >/dev/null 2>&1 &`);
        const until = System.Now() + 45000;
        while (System.Now() < until) {
            await task.wait(1);
            const next = await info();
            if (next?.version === version) {
                Toast.Show({ title: I18n.T("updated"), description: I18n.T("running", { name, version }), variant: "success" });
                return;
            }
        }
        throw new Error(I18n.T("error.verify", { name, version }));
    } catch (err) {
        Toast.Error(I18n.T("common.requestFailed"), err.message);
    } finally {
        if (progress) progress.Dismiss();
    }
};
