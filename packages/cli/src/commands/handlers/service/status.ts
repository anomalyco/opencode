import { EOL } from "os"
import { Effect } from "effect"
import { Service } from "@opencode/client/effect/service"
import { Commands } from "../../commands"
import { Runtime } from "../../../framework/runtime"
import { ServiceConfig } from "../../../services/service-config"

export default Runtime.handler(
  Commands.commands.service.commands.status,
  Effect.fn("cli.service.status")(function* () {
    const status = yield* Service.status({ file: yield* ServiceConfig.registrationFile() })
    const line =
      status.state === "running"
        ? status.endpoint.url
        : status.state === "stopped"
          ? "stopped"
          : `${status.state} (pid ${status.pid})`
    process.stdout.write(line + EOL)
  }),
)
