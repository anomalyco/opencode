import { Effect, Option } from "effect"
import { Commands } from "../../commands"
import { Runtime } from "../../../framework/runtime"
import { ServiceConfig } from "../../../services/service-config"

export default Runtime.handler(
  Commands.commands.service.commands.set,
  Effect.fn("cli.service.set")(function* (input) {
    // Ask the running service first, so a policy that turns off remote access refuses before the tunnel is set up.
    if (input.key === "remote" && input.value === "true" && (yield* ServiceConfig.read()).disabled !== true)
      yield* ServiceConfig.pair()
    yield* ServiceConfig.set(input.key, input.value, Option.getOrUndefined(input.nestedValue))
  }),
)
