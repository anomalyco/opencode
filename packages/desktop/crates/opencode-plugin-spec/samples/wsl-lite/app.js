// The app half: runs once per process, whatever the number of windows. It lists WSL distros as a
// server source, starts `opencode serve` in a distro on demand, and shares a small API with the
// window halves as a contract.

const plugin = require("@opencode/plugin");

/**
 * @typedef {{ name: string, process?: ProcessHandle, url?: string, state: ServerState }} Distro
 */

const POLL_SECONDS = 30;

module.exports = plugin.defineApp((ctx) => {
    const Process = ctx.GetService("Process");
    const Http = ctx.GetService("Http");
    const Store = ctx.GetService("Store");
    const Contracts = ctx.GetService("Contracts");
    const Console = ctx.GetService("Console");

    const autoStart = Store.Value("auto-start", false);
    /** @type {Record<string, Distro>} */
    const distros = {};
    let listed = false;

    const source = ctx.AddServerSource({
        id: "distros",
        title: "WSL",
        order: 10,
        connect: async (id) => {
            const distro = distros[id];
            if (!distro) return false;
            if (distro.state !== "ready") {
                start(distro);
                while (distro.state === "starting") {
                    await task.wait(0.25);
                }
            }
            return distro.state === "ready";
        },
        remove: (id) => {
            const distro = distros[id];
            if (distro && distro.process) {
                distro.process.Kill();
            }
        },
    });

    function publish() {
        /** @type {ServerEntry[]} */
        const entries = Object.entries(distros).map(([name, distro]) => ({
            id: name,
            name,
            label: "WSL",
            state: distro.state,
            http: distro.url ? { url: distro.url } : undefined,
        }));
        entries.sort((a, b) => a.name.localeCompare(b.name));
        source.SetEntries(entries, listed);
    }

    /** @param {Distro} distro */
    function start(distro) {
        if (distro.process && distro.process.Running()) return;
        distro.state = "starting";
        publish();
        const process = Process.Spawn({
            program: "wsl.exe",
            args: ["-d", distro.name, "--", "opencode", "serve", "--port", "0"],
            encoding: "utf8",
        });
        distro.process = process;
        process.Output.Connect((stream, text) => {
            const match = /listening on (http:\/\/\S+)/.exec(text);
            if (stream === "stdout" && match) {
                distro.url = match[1];
                distro.state = "ready";
                publish();
            }
        });
        process.Exited.Connect((exit) => {
            distro.process = undefined;
            distro.url = undefined;
            distro.state = exit.killed ? "stopped" : "failed";
            Console.Warn(`${distro.name}: opencode exited`, exit.code, exit.error);
            publish();
        });
    }

    async function refresh() {
        const out = await Process.RunAsync({
            program: "wsl.exe",
            args: ["--list", "--quiet"],
            encoding: "utf16le",
            timeout: 10,
        });
        if (!out.ok) {
            Console.Error("wsl.exe --list failed", out.stderr);
            return;
        }
        /** @type {Record<string, boolean>} */
        const seen = {};
        for (const raw of out.stdout.split(/\r?\n/)) {
            const name = raw.trim();
            if (name.length > 0) {
                seen[name] = true;
                distros[name] = distros[name] || { name, state: "stopped" };
            }
        }
        for (const name of Object.keys(distros)) {
            if (!seen[name]) delete distros[name];
        }
        listed = true;
        publish();
        if (autoStart.Get()) {
            for (const distro of Object.values(distros)) start(distro);
        }
    }

    task.spawn(async () => {
        await refresh();
        while (true) {
            await task.wait(POLL_SECONDS);
            for (const distro of Object.values(distros)) {
                if (distro.url) {
                    const res = await Http.FetchAsync({ url: `${distro.url}/global/health`, timeout: 5 });
                    if (!res.ok && distro.state === "ready") {
                        distro.state = "failed";
                        publish();
                    }
                }
            }
        }
    });

    ctx.AddMenubarItem({
        menu: "file",
        id: "refresh",
        label: "Refresh WSL Distros",
        run: () => {
            task.spawn(refresh);
        },
    });

    Contracts.Provide("wsl-lite", {
        refresh: () => {
            task.spawn(refresh);
        },
        /** @param {string} name */
        start: (name) => {
            const distro = distros[name];
            if (distro) start(distro);
        },
    });
});
