import { define } from "@opencode/plugin/effect/plugin"
import { Context, Effect, Layer, Option } from "effect"
import { Environment } from "../../../environment/index.js"
import { Flag } from "../../../flag.js"
import { HiveHarness } from "../../../hive/harness.js"
import type { PluginInternal } from "../../internal.js"
import { AcpAISDK } from "./aisdk.js"
import { AcpProvider } from "./provider.js"
import { AcpSessionHooks } from "./session.js"
import { AcpSessions } from "./sessions.js"
import { AcpSubagent } from "./subagent.js"

export const ID = "opencode.provider.acp"

// Tests pass their own registry. It lives outside setup's scope, so a reload can adopt its processes.
export const make = (registry = AcpSessions.make()) =>
  define({
    id: ID,
    effect: Effect.fn("Acp.Plugin")(function* (ctx) {
      const flags = yield* Flag.Service
      if (!(yield* flags.enabled("hive"))) return
      // Harnesses are local programs, so skip them where opencode cannot start local processes.
      const environment = yield* Effect.serviceOption(Environment.Service)
      if (Option.isSome(environment) && !environment.value.local) return

      // The Hive service shares one registry once its node is in the graph; until then the plugin keeps its own.
      const shared = yield* Effect.serviceOption(HiveHarness.Service)
      const harnesses = Option.isSome(shared)
        ? shared.value
        : Context.get(yield* Layer.build(HiveHarness.layer), HiveHarness.Service)
      const subagent = yield* AcpSubagent.make()
      yield* Effect.addFinalizer(() => Effect.sync(registry.dispose))
      yield* AcpProvider.register(ctx, harnesses)
      yield* AcpAISDK.register(ctx, harnesses, registry, subagent)
      yield* AcpSessionHooks.register(ctx, registry)
    }),
  } satisfies PluginInternal.InternalPlugin)

export const AcpPlugin = make()
