import { Effect, Option } from "effect"
import { Commands } from "../../commands"
import { Runtime } from "../../../framework/runtime"
import { ServiceConfig } from "../../../services/service-config"

export default Runtime.handler(
  Commands.commands.service.commands.set,
  Effect.fn("cli.service.set")(function* (input) {
    // Ask the running service first, if one is up, so a deny policy refuses before the tunnel is set up.
    if (input.key === "remote" && input.value === "true") yield* ServiceConfig.assertRemoteAllowed()
    yield* ServiceConfig.set(input.key, input.value, Option.getOrUndefined(input.nestedValue))
  }),
)
