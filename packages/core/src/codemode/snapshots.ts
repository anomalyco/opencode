export * as CodeModeSnapshots from "./snapshots.js"

import { Context, Duration, Effect, Layer, Option, Schema } from "effect"

/** What a suspended run saves beside its program: its run state format, its run and session, and its call rows. */
export const Header = Schema.Struct({
  /** The run state format, which a resume must match. Builds before it saved their OpenCode version here instead. */
  fingerprint: Schema.String,
  runID: Schema.String,
  sessionID: Schema.String,
  /** Opaque run state: step rows, the call.key -> row map and diff baselines. */
  state: Schema.Json,
  /** Whether `bytes` holds a suspended REPL session snapshot. */
  repl: Schema.optionalKey(Schema.Boolean),
})

export type Header = typeof Header.Type

export type Saved = { readonly header: Header; readonly bytes: Uint8Array }

export interface SweepOptions {
  /** Evaluated once, and only when the sweep has a file it might delete. */
  readonly keep: Effect.Effect<ReadonlySet<string>>
  /** Snapshots last modified longer ago than this are deleted. Defaults to seven days. */
  readonly maxAge?: Duration.Input
}

export class TooLargeError extends Schema.TaggedError<TooLargeError>()("CodeModeSnapshots.TooLargeError", {
  size: Schema.Number,
  max: Schema.Number,
}) {
  override get message() {
    return `Code mode snapshot is ${this.size} bytes, over the ${this.max} byte limit`
  }
}

export class WriteError extends Schema.TaggedError<WriteError>()("CodeModeSnapshots.WriteError", {
  runID: Schema.String,
  cause: Schema.Defect(),
}) {
  override get message() {
    return `Could not save Code Mode snapshot ${JSON.stringify(this.runID)}`
  }
}

export interface Interface {
  /**
   * A failed write leaves no snapshot behind. `CodeModeTool.suspend` writes after the program has suspended, so there a
   * failed write means the run is gone, not still running.
   */
  readonly write: (runID: string, header: Header, bytes: Uint8Array) => Effect.Effect<void, TooLargeError | WriteError>
  /** A missing or unreadable snapshot is none; a damaged one is deleted before returning none. */
  readonly read: (runID: string) => Effect.Effect<Option.Option<Saved>>
  readonly remove: (runID: string) => Effect.Effect<void>
  /** Deletes snapshots `keep` rejects and snapshots older than `maxAge`. */
  readonly sweep: (options: SweepOptions) => Effect.Effect<void>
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
    sweep: (options) =>
      Effect.gen(function* () {
        if (saved.size === 0) return
        const keep = yield* options.keep
        for (const runID of saved.keys()) if (!keep.has(runID)) saved.delete(runID)
      }),
  }
}

export const memoryLayer = Layer.sync(Service, memory)
