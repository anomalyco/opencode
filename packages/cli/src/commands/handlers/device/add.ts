import { Effect } from "effect"
import { EOL } from "node:os"
import { Commands } from "../../commands"
import { Runtime } from "../../../framework/runtime"
import { ensureDeviceClient, reportDeviceError } from "./common"

const handler = Effect.fn("cli.device.add")(function* (
  input: Runtime.Input<typeof Commands.commands.device.commands.add>,
) {
  const client = yield* ensureDeviceClient()
  const invited = yield* Effect.tryPromise({
    try: (signal) => client.add({ name: input.name }, { signal }),
    catch: (cause) => cause,
  })
  // Print only the pairing code (no QR, no /auth/connect link), suitable for pasting into `opencode-worker join`.
  process.stdout.write(invited.code + EOL)
})

export default Runtime.handler(Commands.commands.device.commands.add, (input) =>
  handler(input).pipe(Effect.catch((error) => reportDeviceError(error, input.name))),
)
