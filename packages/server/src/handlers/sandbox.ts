import { Config } from "@opencode/core/config"
import { Location } from "@opencode/core/location"
import { Sandbox } from "@opencode/core/sandbox"
import { Effect } from "effect"
import { HttpApiBuilder } from "effect/http-api"
import { Api } from "../api"
import { response } from "../location"

export const SandboxHandler = HttpApiBuilder.group(Api, "server.sandbox", (handlers) =>
  handlers.handle(
    "sandbox.get",
    Effect.fn("server.sandbox.get")(function* () {
      const config = yield* Config.Service
      const location = yield* Location.Service
      return yield* response(
        config.entries().pipe(Effect.map((entries) => Sandbox.status(entries, location.directory))),
      )
    }),
  ),
)
