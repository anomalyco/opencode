import type { OpenCodeClient } from "@opencode/client"
import type { Readiness } from "@opencode/protocol/groups/location"
import { Effect, Schedule } from "effect"

export const waitForReadiness = (
  client: OpenCodeClient,
  requirement: Readiness,
  directory?: string,
  fallback = Effect.void,
) =>
  Effect.tryPromise((signal) =>
    client.experimental.plugin.readiness(directory ? { location: { directory } } : {}, { signal }),
  ).pipe(
    Effect.repeat({ until: (result) => result.data[requirement], schedule: Schedule.spaced("50 millis") }),
    Effect.catch(() => fallback),
    Effect.timeout("5 seconds"),
    Effect.ignore,
  )

// Catalog reads return whatever is loaded, and a cold Location lists no plugins until its first activation.
// One-shot commands read once and exit, so they give that activation a moment before reading.
export const waitForPlugins = (client: OpenCodeClient, directory: string) =>
  Effect.tryPromise((signal) => client.plugin.list({ location: { directory } }, { signal })).pipe(
    Effect.repeat({
      until: (plugins) => plugins.data.length > 0,
      schedule: Schedule.spaced("25 millis").pipe(Schedule.upTo({ duration: "5 seconds" })),
    }),
    Effect.ignore,
  )
