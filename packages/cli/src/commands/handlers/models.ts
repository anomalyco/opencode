import { OpenCode } from "@opencode/client"
import { Service } from "@opencode/client/effect/service"
import { Effect } from "effect"
import { EOL } from "node:os"
import { Commands } from "../commands"
import { Runtime } from "../../framework/runtime"
import { ServerConnection } from "../../services/server-connection"
import { reportPluginsNotLoaded, waitForPlugins } from "../../services/plugin-startup"

export default Runtime.handler(
  Commands.commands.models,
  Effect.fn("cli.models")(
    function* () {
      const server = yield* ServerConnection.resolve()
      const client = OpenCode.make({
        baseUrl: server.endpoint.url,
        headers: Service.headers(server.endpoint),
      })
      const location = { directory: process.cwd() }
      yield* waitForPlugins(client, location.directory)
      const read = Effect.promise((signal) => client.model.list({ location }, { signal }))
      let response = yield* read
      // A plugin can be active before its first discovery finishes. Keep the latest snapshot on timeout.
      if (response.discovering) {
        yield* Effect.gen(function* () {
          while (response.discovering) {
            yield* Effect.sleep("50 millis")
            response = yield* read
          }
        }).pipe(Effect.timeoutOption("2 seconds"))
      }
      const models = response.data
        .map((model) => `${model.providerID}/${model.id}`)
        .toSorted((a, b) => a.localeCompare(b))
      if (models.length > 0) process.stdout.write(models.join(EOL) + EOL)
    },
    Effect.catchTag("PluginsNotLoadedError", reportPluginsNotLoaded),
  ),
)
