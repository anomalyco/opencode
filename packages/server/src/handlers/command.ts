import { Command } from "@opencode/core/command"
import { Plugin } from "@opencode/core/plugin"
import { Effect } from "effect"
import { HttpApiBuilder } from "effect/http-api"
import { Api } from "../api"
import { response } from "../location"

export const CommandHandler = HttpApiBuilder.group(Api, "server.command", (handlers) =>
  handlers.handle("command.list", () =>
    response(
      Effect.gen(function* () {
        // Commands are registered while a Location's plugins activate, so the first read must wait for them.
        yield* Plugin.awaitActivation
        const command = yield* Command.Service
        return yield* command.list()
      }),
    ),
  ),
)
