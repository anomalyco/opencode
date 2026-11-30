import { OpenCode } from "@opencode/client"
import { Service } from "@opencode/client/effect/service"
import { Effect } from "effect"
import { EOL } from "node:os"
import { Commands } from "../../commands"
import { Runtime } from "../../../framework/runtime"
import { ServerConnection } from "../../../services/server-connection"
import { errorMessage } from "../../../util/error"

const handler = Effect.fn("cli.session.delete")(function* (
  input: Runtime.Input<typeof Commands.commands.session.commands.delete>,
) {
  const server = yield* ServerConnection.resolve()
  const client = OpenCode.make({ baseUrl: server.endpoint.url, headers: Service.headers(server.endpoint) })
  // Delete every session even when one fails
  for (const sessionID of input.sessionID) {
    yield* Effect.tryPromise({
      try: (signal) => client.session.remove({ sessionID }, { signal }),
      catch: (cause) => cause,
    }).pipe(
      Effect.tap(() => Effect.sync(() => process.stdout.write(`Session ${sessionID} deleted${EOL}`))),
      Effect.catch((cause) =>
        Effect.sync(() => {
          process.stderr.write(errorMessage(cause) + EOL)
          process.exitCode = 1
        }),
      ),
    )
  }
})

export default Runtime.handler(Commands.commands.session.commands.delete, (input) =>
  handler(input).pipe(
    Effect.catch((error) =>
      Effect.sync(() => {
        process.stderr.write(errorMessage(error) + EOL)
        process.exitCode = 1
      }),
    ),
  ),
)
