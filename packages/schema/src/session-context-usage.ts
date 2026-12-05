export * as SessionContextUsage from "./session-context-usage.js"

import { Schema } from "effect"
import { Model } from "./model.js"
import { NonNegativeInt, optional } from "./schema.js"
import { Session } from "./session.js"
import { SessionMessage } from "./session-message.js"

export const BucketID = Schema.Literals([
  "codemode",
  "files",
  "shell",
  "agents",
  "media",
  "skills",
  "agents_global",
  "agents_local",
  "mcp",
  "cm_catalog",
  "baseline",
  "reasoning",
  "chat",
]).annotate({ identifier: "SessionContextUsage.BucketID" })
export type BucketID = typeof BucketID.Type

export const BucketGroup = Schema.Literals(["session", "setup"]).annotate({
  identifier: "SessionContextUsage.BucketGroup",
})
export type BucketGroup = typeof BucketGroup.Type

export const Measurement = Schema.Literals(["provider", "delta", "estimated"]).annotate({
  identifier: "SessionContextUsage.Measurement",
})
export type Measurement = typeof Measurement.Type

export const Window = Schema.Struct({
  measured: NonNegativeInt,
  limit: NonNegativeInt.pipe(optional),
  compactionTrigger: NonNegativeInt.pipe(optional),
  reserve: NonNegativeInt.pipe(optional),
  lastOutput: NonNegativeInt,
  lastReasoning: NonNegativeInt,
  model: Model.Ref.pipe(optional),
}).annotate({ identifier: "SessionContextUsage.Window" })
export type Window = typeof Window.Type

export const CacheTokens = Schema.Struct({
  input: NonNegativeInt,
  read: NonNegativeInt,
  write: NonNegativeInt,
}).annotate({ identifier: "SessionContextUsage.CacheTokens" })
export type CacheTokens = typeof CacheTokens.Type

export const Cache = Schema.Struct({
  lastPct: Schema.Finite,
  sessionPct: Schema.Finite,
  last: CacheTokens,
  session: CacheTokens,
  misses: NonNegativeInt,
  steps: NonNegativeInt,
}).annotate({ identifier: "SessionContextUsage.Cache" })
export type Cache = typeof Cache.Type

export const Reconcile = Schema.Union([
  Schema.Struct({ kind: Schema.Literal("no_request") }),
  Schema.Struct({ kind: Schema.Literal("under"), unattributed: NonNegativeInt }),
  Schema.Struct({ kind: Schema.Literal("tolerance"), overPct: NonNegativeInt, scale: Schema.Finite }),
  Schema.Struct({ kind: Schema.Literal("drift"), overPct: NonNegativeInt, scale: Schema.Finite }),
  Schema.Struct({ kind: Schema.Literal("mismatch"), overPct: NonNegativeInt }),
]).annotate({ identifier: "SessionContextUsage.Reconcile" })
export type Reconcile = typeof Reconcile.Type

export const MediaDim = Schema.Struct({
  width: NonNegativeInt,
  height: NonNegativeInt,
  mime: Schema.String,
}).annotate({ identifier: "SessionContextUsage.MediaDim" })
export type MediaDim = typeof MediaDim.Type

export const Media = Schema.Struct({
  count: NonNegativeInt,
  bytes: NonNegativeInt,
  measuredTokens: NonNegativeInt,
  measuredCount: NonNegativeInt,
  dims: Schema.Array(MediaDim),
}).annotate({ identifier: "SessionContextUsage.Media" })
export type Media = typeof Media.Type

export const BucketMeta = Schema.Struct({
  inTok: NonNegativeInt.pipe(optional),
  outTok: NonNegativeInt.pipe(optional),
  pureCount: NonNegativeInt.pipe(optional),
  mixedCount: NonNegativeInt.pipe(optional),
  indexCount: NonNegativeInt.pipe(optional),
  loadedCount: NonNegativeInt.pipe(optional),
  updateCount: NonNegativeInt.pipe(optional),
  rendered: Schema.Boolean.pipe(optional),
}).annotate({ identifier: "SessionContextUsage.BucketMeta" })
export type BucketMeta = typeof BucketMeta.Type

export const BucketItem = Schema.Struct({
  id: Schema.String,
  label: Schema.String,
  detail: Schema.String.pipe(optional),
  tokens: NonNegativeInt,
  inTok: NonNegativeInt.pipe(optional),
  outTok: NonNegativeInt.pipe(optional),
  step: NonNegativeInt.pipe(optional),
}).annotate({ identifier: "SessionContextUsage.BucketItem" })
export type BucketItem = typeof BucketItem.Type

export const Bucket = Schema.Struct({
  id: BucketID,
  group: BucketGroup,
  tokens: NonNegativeInt,
  shareUsed: Schema.Finite,
  count: NonNegativeInt,
  measured: Measurement,
  meta: BucketMeta.pipe(optional),
  items: Schema.Array(BucketItem),
}).annotate({ identifier: "SessionContextUsage.Bucket" })
export type Bucket = typeof Bucket.Type

export const Step = Schema.Struct({
  index: NonNegativeInt,
  messageID: SessionMessage.ID,
  prompt: NonNegativeInt,
  delta: Schema.Int,
  cacheRead: NonNegativeInt,
  cachePct: Schema.Finite,
  modelSwitched: Schema.Boolean,
  afterCompaction: Schema.Boolean,
  primaryCat: BucketID,
  label: Schema.String,
}).annotate({ identifier: "SessionContextUsage.Step" })
export type Step = typeof Step.Type

export const Info = Schema.Struct({
  sessionID: Session.ID,
  throughSeq: NonNegativeInt,
  compacted: Schema.Boolean,
  compactionCount: NonNegativeInt,
  window: Window,
  cache: Cache,
  reconcile: Reconcile,
  reasoningNativeBytes: NonNegativeInt,
  reasoningDroppedOnTurn: Schema.Boolean,
  media: Media,
  buckets: Schema.Array(Bucket),
  steps: Schema.Array(Step),
}).annotate({ identifier: "SessionContextUsage.Info" })
export type Info = typeof Info.Type
