export * as CodeModeSnapshots from "./snapshots.js"

import { Context, Effect, Layer, Option, Schema } from "effect"

/** What a suspended run saves beside its program: the build it ran on, its run and session, and its call rows. */
export type Header = {
  readonly fingerprint: string
  readonly runID: string
  readonly sessionID: string
  readonly state: Schema.Json
}

export type Saved = { readonly header: Header; readonly bytes: Uint8Array }

export interface Interface {
  readonly write: (runID: string, header: Header, bytes: Uint8Array) => Effect.Effect<void>
  readonly read: (runID: string) => Effect.Effect<Option.Option<Saved>>
  readonly remove: (runID: string) => Effect.Effect<void>
}

/** Where suspended Code Mode runs are kept until a wait resumes them. */
export class Service extends Context.Service<Service, Interface>()("@opencode/CodeModeSnapshots") {}

/** A store that lives as long as this process, for tests. */
export const memory = (): Interface => {
  const saved = new Map<string, Saved>()
  return {
    write: (runID, header, bytes) => Effect.sync(() => void saved.set(runID, { header, bytes })),
    read: (runID) => Effect.sync(() => Option.fromNullishOr(saved.get(runID))),
    remove: (runID) => Effect.sync(() => void saved.delete(runID)),
  }
}

export const memoryLayer = Layer.sync(Service, memory)
