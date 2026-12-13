import { Flag } from "@opencode/core/flag"
import { ModelsDevKill } from "@opencode/core/models-dev/kill"
import { ConfigFlag } from "@opencode/schema/config/flag"
import { Effect } from "effect"
import { HttpApiBuilder } from "effect/http-api"
import { Api } from "../api"
import { response } from "../location"

/** The catalog's key for the desktop Go onboarding A/B; models.dev can kill it without a release. */
const GO_ONBOARDING_KILL = "desktop-go-onboarding"

export const FlagHandler = HttpApiBuilder.group(Api, "server.flag", (handlers) =>
  Effect.gen(function* () {
    const kill = yield* ModelsDevKill.Service
    return handlers.handle(
      "experimental.flag.get",
      Effect.fn("server.flag.get")(function* () {
        const flags = yield* Flag.Service
        const killed = yield* kill.killed()
        return yield* response(
          flags.all.pipe(
            Effect.map((all) =>
              Object.fromEntries(
                ConfigFlag.ui.map((key) => [
                  key,
                  key === "desktop_go_onboarding_kill"
                    ? all[key].enabled || killed.has(GO_ONBOARDING_KILL)
                    : all[key].enabled,
                ]),
              ),
            ),
          ),
        )
      }),
    )
  }),
)
