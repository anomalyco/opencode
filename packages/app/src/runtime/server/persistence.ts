import { Effect, Option, Predicate, Schema, SchemaGetter } from "effect"
import { Persistence } from "@/runtime/persistence/schema"

export const ServerKey = Schema.String.pipe(Schema.brand("ServerConnection.Key"))

export const ServerHttpBase = Persistence.struct({
  url: Schema.String,
  password: Schema.optional(Schema.String),
  headers: Persistence.optional(Persistence.array(Persistence.struct({ name: Schema.String, value: Schema.String }))),
})

export const ServerHttp = Persistence.struct({
  type: Schema.Literal("http"),
  http: ServerHttpBase,
  authToken: Schema.optional(Schema.Boolean),
  displayName: Schema.optional(Schema.String),
  label: Schema.optional(Schema.String),
})

const StoredServerInput = Schema.Union([ServerHttp, ServerHttpBase, Schema.String])

const StoredServer = StoredServerInput.pipe(
  Schema.decodeTo(ServerHttp, {
    // Stored values predate headers, so the encoded array shape differs from the decoded one; this is the same
    // untyped storage boundary `withInitial` handles, and the loaded value is decoded with `ServerHttp` after it.
    decode: SchemaGetter.transform((value): typeof ServerHttp.Type => {
      if (Predicate.isString(value)) return { type: "http", http: { url: value } }

      if ("http" in value) {
        // SAFETY: the `http` branch carries the stored server shape, which `withInitial` decodes with ServerHttp.
        return value as typeof ServerHttp.Type
      }

      // SAFETY: the flat branch is the stored form of `ServerHttp["http"]`, decoded through this same schema.
      return { type: "http", http: value as (typeof ServerHttp.Type)["http"] }
    }),
    encode: SchemaGetter.transform(
      (value: typeof StoredServerInput.Encoded): typeof StoredServerInput.Type =>
        // SAFETY: the stored and current shapes differ only in array variance, so encoding passes the value through.
        value as typeof StoredServerInput.Type,
    ),
  }),
)

// Project data comes from the server; per server scope, the client keeps only which projects it has used or closed.
// `projects` is the directory list older builds kept: each scope's entry is migrated to project IDs once the
// server's list loads, then deleted. Stored `recentlyClosed` and directory-keyed `lastProject` fields are not part
// of this schema, so decoding drops them.
export const ServerState = Persistence.struct({
  list: Persistence.array(StoredServer),
  hidden: Schema.Record(
    Schema.String,
    Schema.mutableKey(Schema.Boolean.pipe(Schema.catchDecoding(() => Effect.succeed(Option.none())))),
  ),
  lastProjectID: Schema.Record(
    Schema.String,
    Schema.mutableKey(Schema.String.pipe(Schema.catchDecoding(() => Effect.succeed(Option.none())))),
  ),
  usedProjectIDs: Persistence.record(Persistence.array(Schema.String)),
  // Projects closed from this client, until they are used again.
  closedProjectIDs: Persistence.record(Persistence.array(Schema.String)),
  // The last hostname each server reported, so its name shows before the first health check answers.
  hostnames: Schema.Record(
    Schema.String,
    Schema.mutableKey(Schema.String.pipe(Schema.catchDecoding(() => Effect.succeed(Option.none())))),
  ),
  projects: Persistence.record(Persistence.array(Persistence.struct({ worktree: Schema.String }))),
})

export const ModelState = Persistence.struct({
  user: Persistence.array(
    Persistence.struct({
      providerID: Schema.String,
      modelID: Schema.String,
      visibility: Schema.Literals(["show", "hide"]),
      favorite: Schema.optional(Schema.Boolean),
    }),
  ),
  recent: Persistence.array(Persistence.struct({ providerID: Schema.String, modelID: Schema.String })),
  favorite: Persistence.array(Persistence.struct({ providerID: Schema.String, modelID: Schema.String })),
  variant: Schema.Record(
    Schema.String,
    Schema.mutableKey(
      Schema.UndefinedOr(Schema.String).pipe(Schema.catchDecoding(() => Effect.succeed(Option.none()))),
    ),
  ),
  /** The speed last chosen for each model; a model without an entry runs at its standard speed. */
  speed: Persistence.optional(
    Schema.Record(
      Schema.String,
      Schema.mutableKey(
        Schema.UndefinedOr(Schema.String).pipe(Schema.catchDecoding(() => Effect.succeed(Option.none()))),
      ),
    ),
  ),
})

export const VcsState = Persistence.struct({
  value: Schema.optional(
    Persistence.struct({
      branch: Schema.optional(Schema.String),
      default_branch: Schema.optional(Schema.String),
    }),
  ),
})

const ProjectMeta = Persistence.struct({
  name: Schema.optional(Schema.String),
  icon: Schema.optional(
    Persistence.struct({
      override: Schema.optional(Schema.String),
      color: Schema.optional(Schema.String),
    }),
  ),
  commands: Schema.optional(Persistence.struct({ start: Schema.optional(Schema.String) })),
})

export const ProjectState = Persistence.struct({
  value: Schema.optional(ProjectMeta),
})
