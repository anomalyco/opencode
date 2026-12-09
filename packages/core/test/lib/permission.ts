import { Permission } from "@opencode/core/permission"
import { Effect, Layer } from "effect"

export const permissionLayer = (overrides: Partial<Permission.Interface> = {}) =>
  Layer.mock(Permission.Service, {
    close: Effect.void,
    nested: () => Effect.void,
    // Nothing is allowed up front: a write asks, as it does without a saved rule.
    allows: () => Effect.succeed(false),
    ...overrides,
  })

export const permissionService = (overrides: Partial<Permission.Interface> = {}) =>
  Effect.runSync(
    Effect.gen(function* () {
      return yield* Permission.Service
    }).pipe(Effect.provide(permissionLayer(overrides))),
  )
