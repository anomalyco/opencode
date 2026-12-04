import { Config } from "@opencode/core/config"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { ShellSelect } from "@opencode/core/shell/select"
import { Effect } from "effect"
import { HttpApiBuilder } from "effect/http-api"
import { Api } from "../api"

export const ConfigHandler = HttpApiBuilder.group(Api, "server.config", (handlers) =>
  Effect.gen(function* () {
    const locations = yield* LocationServiceMap.Service
    return handlers
      .handle("config.get", () => Config.Service.use((config) => config.entries()))
      .handle(
        "config.update",
        Effect.fn(function* (ctx) {
          const config = yield* Config.Service
          if (!config.update) return yield* Effect.die(new Error("Config updates are unavailable"))
          const result = yield* config.update(ctx.payload).pipe(Effect.orDie)
          if (ctx.payload.experimental !== undefined) {
            yield* LocationServiceMap.reload().pipe(
              Effect.provideService(LocationServiceMap.Service, locations),
              Effect.catch((cause) => Effect.logWarning("location reload after config update failed", { cause })),
            )
          }
          return result
        }),
      )
      .handle(
        "config.shells",
        Effect.fn(function* () {
          const shell = yield* ShellSelect.Service
          if (!shell.list) return yield* Effect.die(new Error("Shell discovery is unavailable"))
          return yield* shell.list()
        }),
      )
  }),
)
