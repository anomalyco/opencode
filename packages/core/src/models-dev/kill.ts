export * as ModelsDevKill from "./kill.js"

import { Cause, Context, Effect, Layer, Option, Ref, Schema } from "effect"
import { ModelsDev } from "@opencode/schema/models-dev"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Bus } from "../bus.js"
import { KV } from "../kv.js"

/**
 * The keys models.dev has killed, from the last successful catalog response. Its own service so reporting flags reads it
 * without booting the catalog and its network refresh.
 */
export interface Interface {
  readonly killed: () => Effect.Effect<ReadonlySet<string>>
  /** Replaces the set, persisting it and telling clients to resync their flags when it changes. */
  readonly set: (next: ReadonlySet<string>) => Effect.Effect<void>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/ModelsDevKill") {}

const Killed = Schema.Array(Schema.String)
const KilledJson = Schema.fromJsonString(Killed)
// One key whatever the catalog source: a host serves one source at a time.
const key = "models-dev:v1:killed"

export const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const kv = yield* KV.Service
    const bus = yield* Bus.Service
    const killed = yield* Ref.make<ReadonlySet<string>>(
      new Set(Option.getOrElse(Schema.decodeUnknownOption(KilledJson)(yield* kv.get(key)), () => [])),
    )
    const persist = (next: ReadonlySet<string>) =>
      kv.set(key, JSON.stringify(Array.from(next))).pipe(
        Effect.catchCauseIf(
          (cause) => !Cause.hasInterruptsOnly(cause),
          (cause) => Effect.logWarning("Failed to cache models.dev kill switch", { cause }),
        ),
      )
    return Service.of({
      killed: () => Ref.get(killed),
      set: (next) =>
        Effect.gen(function* () {
          const current = yield* Ref.get(killed)
          if (current.size === next.size && Array.from(next).every((item) => current.has(item))) return
          yield* Ref.set(killed, next)
          yield* persist(next)
          // Global: every live Location reports the kill flag to its clients, so each one resyncs its flags.
          yield* bus.publish(ModelsDev.Event.Killed, { killed: Array.from(next) }, { global: true })
        }),
    })
  }),
)

export const node = makeGlobalNode({ service: Service, layer, deps: [KV.node, Bus.node] })
