import { EOL } from "os"
import { Effect } from "effect"
import { Service } from "@opencode/client/effect/service"
import { Commands } from "../../commands"
import { Runtime } from "../../../framework/runtime"
import { ServiceConfig } from "../../../services/service-config"

export default Runtime.handler(
  Commands.commands.service.commands.restart,
  Effect.fn("cli.service.restart")(function* (input) {
    const options = yield* ServiceConfig.options()
    // Hand off persistent terminals and running Code Mode work by default; --no-handoff drops the daemon with its processes.
    yield* Service.stop({ ...options, pty: input.handoff ? "handoff" : "clear" })
    const transport = yield* Service.ensure(options)
    process.stdout.write(transport.url + EOL)
  }),
)
