// Startup arguments are written to the log file, so keep secret values out of them: `service set` values (the password
// or a provider key), and flags that carry credentials such as `auth login --answer`, `mcp add --header` / `--env` and
// `api -H` / `--data`.
const secretFlags = new Set(["--answer", "--header", "-H", "--env", "--data", "-d"])

export function loggedArgs(args: ReadonlyArray<string>) {
  // Flags and their values may come before `service set`, so find the pair anywhere.
  const set = args.findIndex((arg, index) => arg === "service" && args[index + 1] === "set")
  const kept = set === -1 ? args.length : set + (args[set + 2] === "env" ? 4 : 3)
  // Arguments after `--` are positional, even when they look like flags.
  const end = args.indexOf("--")
  return args.map((arg, index) => {
    if (index >= kept) return "<redacted>"
    if (end !== -1 && index > end) return arg
    if (index > 0 && secretFlags.has(args[index - 1])) return "<redacted>"
    const equals = arg.indexOf("=")
    if (equals > 0 && secretFlags.has(arg.slice(0, equals))) return `${arg.slice(0, equals)}=<redacted>`
    return arg
  })
}
