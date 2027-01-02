import { Flag } from "@opencode/core/flag"
import { Plugin } from "@opencode/core/plugin"
import { packGuiBundle } from "@opencode/core/plugin/gui"
import { PluginUpdate } from "@opencode/core/plugin/update"
import { InvalidRequestError, PluginNotFoundError, ServiceUnavailableError } from "@opencode/protocol/errors"
import { Cause, Effect, Exit } from "effect"
import { HttpServerResponse } from "effect/http"
import { HttpApiBuilder } from "effect/http-api"
import { Api } from "../api"
import { ContentHeaders } from "../content-headers"
import { response } from "../location"
import { matchesIfNoneMatch } from "../middleware/etag"

const requireGui = (id: Plugin.ID) =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const bundle = yield* plugins.gui(id)
    if (!bundle)
      return yield* new PluginNotFoundError({
        pluginID: id,
        message: `No active plugin with a ./gui-experimental manifest: ${id}`,
      })
    return bundle
  })

export const PluginHandler = HttpApiBuilder.group(Api, "server.plugin", (handlers) =>
  handlers
    .handle("plugin.list", () =>
      Effect.gen(function* () {
        return yield* response(Plugin.Service.use((plugin) => plugin.list()))
      }),
    )
    .handle("plugin.gui", (ctx) => response(requireGui(ctx.query.id)))
    .handleRaw("plugin.gui.bundle", (ctx) =>
      Effect.gen(function* () {
        if (!(yield* Flag.enabled("remote_gui_plugins")))
          return yield* new PluginNotFoundError({
            pluginID: ctx.params.pluginID,
            message: `Remote GUI plugin bundle serving is disabled: ${ctx.params.pluginID}`,
          })
        const bundle = yield* requireGui(ctx.params.pluginID)
        const ifNoneMatch = ctx.request.headers["if-none-match"]
        const packed = yield* Effect.promise(() =>
          packGuiBundle(
            bundle.directory,
            ifNoneMatch === undefined ? undefined : (etag) => matchesIfNoneMatch(ifNoneMatch, etag),
          ),
        )
        if (!packed)
          return yield* new PluginNotFoundError({
            pluginID: ctx.params.pluginID,
            message: `No active plugin with a ./gui-experimental manifest: ${ctx.params.pluginID}`,
          })
        if ("error" in packed) return yield* new InvalidRequestError({ message: packed.error })
        const headers = {
          ...ContentHeaders.download({ path: "gui-bundle.tar", mime: "application/x-tar" }),
          "cache-control": "private, no-cache",
          etag: packed.etag,
          vary: "Accept-Encoding, Authorization, X-OpenCode-Directory",
        }
        if (!("tar" in packed) || matchesIfNoneMatch(ifNoneMatch, packed.etag))
          return HttpServerResponse.empty({ status: 304, headers })
        return HttpServerResponse.uint8Array(packed.tar, { status: 200, headers })
      }),
    )
    .handle("plugin.check", (ctx) =>
      Effect.gen(function* () {
        const plugins = yield* Plugin.Service
        const inventory = yield* plugins.list()
        const targets = [
          ...new Set(inventory.flatMap((plugin) => (plugin.source.type === "package" ? [plugin.source.target] : []))),
        ].filter((target) => ctx.payload.target === undefined || target === ctx.payload.target)
        if (ctx.payload.target !== undefined && !targets.length)
          return yield* new InvalidRequestError({
            message: `Plugin package is not in the current server inventory: ${ctx.payload.target}`,
            field: "target",
          })
        const updates = yield* PluginUpdate.Service
        const checks = new Map(
          yield* Effect.forEach(
            targets,
            (target) => updates.check(target, { refresh: true }).pipe(Effect.map((value) => [target, value] as const)),
            { concurrency: "unbounded" },
          ),
        )
        return yield* response(
          Effect.succeed(
            inventory.map((plugin) => {
              if (plugin.source.type !== "package" || !checks.has(plugin.source.target)) return plugin
              const outdated = checks.get(plugin.source.target)
              if (outdated === undefined)
                return {
                  ...plugin,
                  source: { ...plugin.source, checkError: "Could not check the package source for updates" },
                }
              return {
                ...plugin,
                source: {
                  type: "package" as const,
                  target: plugin.source.target,
                  ...(plugin.source.version ? { version: plugin.source.version } : {}),
                  ...(outdated ? { outdated: true as const } : {}),
                  ...(plugin.source.updating ? { updating: true as const } : {}),
                },
              }
            }),
          ),
        )
      }),
    )
    .handle("plugin.update", (ctx) =>
      Effect.gen(function* () {
        const plugins = yield* Plugin.Service
        const inventory = new Set(
          (yield* plugins.list()).flatMap((plugin) => (plugin.source.type === "package" ? [plugin.source.target] : [])),
        )
        const unknown = ctx.payload.targets.filter((target) => !inventory.has(target))
        if (unknown.length)
          return yield* new InvalidRequestError({
            message: `Plugin packages are not in the current server inventory: ${unknown.join(", ")}`,
            field: "targets",
          })
        const updates = yield* PluginUpdate.Service
        // Let every update run to completion instead of interrupting the rest on the first failure.
        const failures = yield* Effect.forEach(
          ctx.payload.targets,
          (target) =>
            updates.update(target).pipe(
              Effect.exit,
              Effect.map((exit) => (Exit.isFailure(exit) ? [`${target}: ${Cause.pretty(exit.cause)}`] : [])),
            ),
          { concurrency: "unbounded" },
        ).pipe(Effect.map((results) => results.flat()))
        if (failures.length)
          return yield* new ServiceUnavailableError({
            message: `Failed to update plugin packages: ${failures.join("; ")}`,
            service: "plugin",
          })
      }),
    ),
)
