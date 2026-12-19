export * as Goal from "./goal.js"

import { Schema } from "effect"
import { Model } from "./model.js"
import { Rpc } from "./rpc.js"
import { optional } from "./schema.js"

/** The longest `/goal` objective, counted in UTF-16 code units like JavaScript's string length. */
export const MAX_OBJECTIVE = 4_000

export const Status = Schema.Literals(["active", "paused", "complete"])
export type Status = typeof Status.Type

export interface State extends Schema.Schema.Type<typeof State> {}
export const State = Schema.Struct({
  id: Schema.String,
  objective: Schema.String,
  status: Status,
  /** Why the goal last changed: the reviewer's reason, or what paused it. */
  reason: optional(Schema.String),
  /** Continuations sent since the goal was set or last resumed. */
  rounds: Schema.Number,
  /** A backstop for loops that stall detection misses. */
  maxRounds: Schema.Number,
  /** Rounds in a row without progress: no tool calls, or the same reason as the round before. */
  stalls: optional(Schema.Number),
  /** The server process that armed the goal. */
  boot: Schema.String,
  updatedAt: Schema.Number,
}).annotate({ identifier: "Goal.State" })

/** The failure data of `rewrite`: the model-facing reason, also carried as the RPC failure message. */
export interface RewriteFailure extends Schema.Schema.Type<typeof RewriteFailure> {}
export const RewriteFailure = Schema.Struct({ message: Schema.String }).annotate({ identifier: "Goal.RewriteFailure" })

/**
 * The `/goal` plugin's RPC. Clients read a Session's goal with `get` and keep it current from `changed`, which the
 * plugin publishes in the Session's Location on every write. A Session's goal is its own: children and forks start
 * without one. `rewrite` shortens an over-limit objective with the selected model until it fits `MAX_OBJECTIVE`.
 * The schemas are Standard Schemas too, so Promise clients can call it.
 */
export const Definition = Rpc.define({
  id: "opencode.goal",
  methods: {
    get: {
      input: Schema.toStandardSchemaV1(Schema.Struct({ sessionID: Schema.String })),
      output: Schema.toStandardSchemaV1(Schema.NullOr(State)),
    },
    rewrite: {
      input: Schema.toStandardSchemaV1(Schema.Struct({ objective: Schema.String, model: optional(Model.Ref) })),
      output: Schema.toStandardSchemaV1(Schema.Struct({ objective: Schema.String })),
      errors: {
        rewrite_failed: Schema.toStandardSchemaV1(RewriteFailure),
      },
    },
  },
  events: {
    changed: {
      schema: Schema.toStandardSchemaV1(Schema.Struct({ sessionID: Schema.String, goal: Schema.NullOr(State) })),
    },
  },
})
