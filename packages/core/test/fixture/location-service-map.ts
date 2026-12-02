import { Duration, Effect, Layer, LayerMap, Option, RcMap } from "effect"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import type { Instance } from "@opencode/core/instance"
import type { Location } from "@opencode/core/location"

/** A map that builds every Location with `lookup`, without host globals or private instances. */
export const makeLocationServiceMap = <R>(
  lookup: (ref: Location.Ref) => Layer.Layer<Instance.Services, Instance.Error, R>,
  options: { readonly idleTimeToLive?: Duration.Input } = {},
) =>
  Effect.suspend(() => {
    const listeners = new Set<(ref: Location.Ref) => void>()
    return Effect.map(
      LayerMap.make((ref: Location.Ref) => {
        for (const listener of listeners) listener(ref)
        return lookup(ref)
      }, options),
      (map): LocationServiceMap.Interface => {
        const keys = Effect.map(RcMap.keys(map.rcMap), Array.from<Location.Ref>)
        return {
          get: (ref) => map.get(LocationServiceMap.canonical(ref)),
          contextEffect: (ref) => map.contextEffect(LocationServiceMap.canonical(ref)),
          contextEffectOption: (ref) => map.contextEffectOption(LocationServiceMap.canonical(ref)),
          cachedContexts: (ref) =>
            map.contextEffectOption(LocationServiceMap.canonical(ref)).pipe(
              Effect.catchCause(() => Effect.succeed(Option.none())),
              Effect.map(Option.toArray),
            ),
          invalidate: (ref) => map.invalidate(LocationServiceMap.canonical(ref)),
          keys,
          has: (ref) => RcMap.has(map.rcMap, LocationServiceMap.canonical(ref)),
          reload: Effect.gen(function* () {
            const refs = yield* keys
            yield* Effect.forEach(refs, map.invalidate, { discard: true, concurrency: "unbounded" })
            yield* LocationServiceMap.settle(refs.map((ref) => map.contextEffect(ref)))
          }),
          onBoot: (listener) => {
            listeners.add(listener)
            return () => {
              listeners.delete(listener)
            }
          },
        }
      },
    )
  })
