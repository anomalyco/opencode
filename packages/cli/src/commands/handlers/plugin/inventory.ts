import { EOL } from "node:os"
import { Cause, Effect, Exit, FileSystem } from "effect"
import { OpenCode } from "@opencode/client"
import { Service } from "@opencode/client/effect/service"
import { Npm } from "@opencode/util/npm"
import { Config } from "../../../config"
import { ServerConnection } from "../../../services/server-connection"
import { waitForPlugins } from "../../../services/plugin-startup"

export interface Item {
  readonly runtime: "Server" | "TUI"
  readonly target: string
  readonly name: string
  readonly version?: string
  readonly outdated: boolean
  readonly error?: string
}

export const inspect = Effect.fn("cli.plugin.inspect")(function* (selected?: string) {
  const { endpoint } = yield* ServerConnection.resolve()
  const client = OpenCode.make({ baseUrl: endpoint.url, headers: Service.headers(endpoint) })
  const location = { directory: process.cwd() }
  // A cold Location lists no plugins yet, which would report a configured package as not configured.
  yield* waitForPlugins(client, location.directory).pipe(Effect.ignore)
  const listed = yield* Effect.promise(() => client.plugin.list({ location }))
  const serverTargets = new Set(
    listed.data.flatMap((plugin) => (plugin.source.type === "package" ? [plugin.source.target] : [])),
  )
  const server =
    selected === undefined || serverTargets.has(selected)
      ? yield* Effect.promise(() => client.plugin.check({ location, ...(selected ? { target: selected } : {}) }))
      : listed
  const serverItems = server.data.flatMap((plugin): Item[] => {
    if (plugin.source.type !== "package") return []
    if (selected !== undefined && plugin.source.target !== selected) return []
    return [
      {
        runtime: "Server",
        target: plugin.source.target,
        name: plugin.id ?? plugin.source.target,
        ...(plugin.source.version ? { version: displayVersion(plugin.source.version) } : {}),
        outdated: plugin.source.outdated === true,
        ...(plugin.state.status === "failed" ? { error: plugin.state.error } : {}),
      },
    ]
  })

  const config = yield* Config.Service
  const info = yield* config.get()
  const configured = [
    ...new Set(
      (info.plugins ?? []).flatMap((entry) => {
        const target = typeof entry === "string" ? entry : entry.package
        if (target.startsWith("-") || target === "*" || target.endsWith(".*") || target.startsWith("opencode.")) return []
        return [target]
      }),
    ),
  ]
  const tuiTargets = yield* Effect.promise(async () => {
    const installable = await Promise.all(configured.map((target) => Npm.isInstallablePackage(target)))
    return configured.filter((target, index) => installable[index] && (selected === undefined || target === selected))
  })
  const fs = yield* FileSystem.FileSystem
  const npm = yield* Npm.Service
  const tuiItems = yield* Effect.forEach(
    tuiTargets,
    (target) =>
      Effect.gen(function* () {
        const installed = yield* npm.resolve(target)
        // An install that never completed (e.g. interrupted at startup) leaves nothing to check, so updating installs it.
        const present = yield* fs.exists(installed.directory).pipe(Effect.orElseSucceed(() => false))
        const outdated = present ? yield* npm.check(target).pipe(Effect.exit) : Exit.succeed(true)
        return {
          runtime: "TUI" as const,
          target,
          name: target,
          ...(installed.version ? { version: displayVersion(installed.version) } : {}),
          outdated: Exit.isSuccess(outdated) && outdated.value,
          ...(Exit.isFailure(outdated) ? { error: Cause.pretty(outdated.cause) } : {}),
        }
      }),
    { concurrency: "unbounded" },
  )
  const items = [...serverItems, ...tuiItems]
  if (selected !== undefined && !items.length) return yield* Effect.fail(new Error(`Plugin is not configured: ${selected}`))
  return { client, location, items }
})

export function displayVersion(version: string) {
  return /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/i.test(version) ? version.slice(0, 7) : version
}

export function format(items: readonly Item[]) {
  return ["Server", "TUI"]
    .flatMap((runtime) => {
      const rows = items.filter((item) => item.runtime === runtime)
      if (!rows.length) return []
      return [
        runtime,
        ...rows.map(
          (item) =>
            `  ${item.name}${item.version ? ` ${item.version}` : ""} (${item.error ? "check failed" : item.outdated ? "update available" : "current"})`,
        ),
      ]
    })
    .join(EOL)
}
