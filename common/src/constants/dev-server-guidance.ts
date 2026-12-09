/** Framework-neutral startup checks shared by Sites and hosted workspace previews. */
export const DEV_SERVER_STARTUP_GUIDANCE = `Starting a dev server: read package.json (scripts, packageManager), the lockfile and any wrapper script first, and install the way the project does. Keep the real exit status of the install.

Check the CLI's --help for host and port flags (Vite uses --host, Vinext uses --hostname). Do not change the execution profile only to change the host.

Reuse a server that already works. Otherwise start it in the background with its output in a log, and keep its PID. Then request it over HTTP and read the log: an open port does not prove it is ready. To stop it, kill its PID (or pkill -P <pid>). Never kill by name (pkill -f, pgrep -f | xargs kill, killall): it can kill your own process.`
