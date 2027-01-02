import { EOL } from "node:os"
import { Effect } from "effect"
import { OpenCode } from "@opencode/client"
import { Commands } from "../../commands"
import { Runtime } from "../../../framework/runtime"
import { Service } from "@opencode/client/effect/service"
import { ServerConnection } from "../../../services/server-connection"
import { reportPluginsNotLoaded } from "../../../services/plugin-startup"
import { resolveIntegration } from "./resolve"

const location = { directory: process.cwd() }

export default Runtime.handler(
  Commands.commands.mcp.commands.logout,
  Effect.fn("cli.mcp.logout")(
    function* (input) {
      const { endpoint } = yield* ServerConnection.resolve()
      const client = OpenCode.make({ baseUrl: endpoint.url, headers: Service.headers(endpoint) })

      const integration = yield* resolveIntegration(client, input.name, location)
      if (!integration) {
        process.stdout.write(`No stored credentials for ${input.name}` + EOL)
        return
      }

      const credentials = integration.connections.filter((connection) => connection.type === "credential")
      if (credentials.length === 0) {
        process.stdout.write(`No stored credentials for ${input.name}` + EOL)
        return
      }

      yield* Effect.forEach(
        credentials,
        (connection) => Effect.promise(() => client.credential.remove({ credentialID: connection.id })),
        { discard: true },
      )
      process.stdout.write(`Removed OAuth credentials for ${input.name}` + EOL)
    },
    Effect.catchTag("PluginsNotLoadedError", reportPluginsNotLoaded),
  ),
)
