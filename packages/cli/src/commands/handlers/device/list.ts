import { Effect } from "effect"
import { EOL } from "node:os"
import { Commands } from "../../commands"
import { Runtime } from "../../../framework/runtime"
import { ensureDeviceClient, formatDeviceList, reportDeviceError } from "./common"

const handler = Effect.fn("cli.device.list")(function* () {
  const client = yield* ensureDeviceClient()
  const devices = yield* Effect.tryPromise({
    try: (signal) => client.list({ signal }),
    catch: (cause) => cause,
  })
  process.stdout.write(formatDeviceList(devices) + EOL)
})

export default Runtime.handler(Commands.commands.device.commands.list, () =>
  handler().pipe(Effect.catch((error) => reportDeviceError(error))),
)
