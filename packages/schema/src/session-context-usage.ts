export * as SessionContextUsage from "./session-context-usage.js"

import { Schema } from "effect"
import { Model } from "./model.js"
import { NonNegativeInt, optional } from "./schema.js"
import { Session } from "./session.js"
import { SessionMessage } from "./session-message.js"
import { TokenUsage } from "./token-usage.js"

/** Latest completed assistant usage in the active compaction epoch, without transcript content. */
export interface Latest extends Schema.Schema.Type<typeof Latest> {}
export const Latest = Schema.Struct({
  messageID: SessionMessage.ID,
  model: Model.Ref,
  tokens: TokenUsage.Info,
}).annotate({ identifier: "SessionContextUsage.Latest" })

const named = (name: string) => ({ identifier: `SessionContextUsage.${name}` })

export const BucketID = Schema.Literals([
  "codemode",
  "files",
  "shell",
  "agents",
  "media",
  "compaction",
  "notices",
  "skills",
  "agents_global",
  "agents_local",
  "mcp",
  "cm_catalog",
  "baseline",
  "reasoning",
  "chat",
]).annotate(named("BucketID"))
export type BucketID = typeof BucketID.Type

export const Window = Schema.Struct({
  measured: NonNegativeInt,
  limit: NonNegativeInt,
  compactionTrigger: NonNegativeInt.pipe(optional),
  reserve: NonNegativeInt.pipe(optional),
  lastOutput: NonNegativeInt,
  lastReasoning: NonNegativeInt,
  model: Model.Ref.pipe(optional),
}).annotate(named("Window"))
export type Window = typeof Window.Type

export const CacheTokens = Schema.Struct({
  input: NonNegativeInt,
  cacheRead: NonNegativeInt,
  cacheWrite: NonNegativeInt,
}).annotate(named("CacheTokens"))
export type CacheTokens = typeof CacheTokens.Type

export const Cache = Schema.Struct({
  last: CacheTokens,
  session: CacheTokens,
  misses: NonNegativeInt,
}).annotate(named("Cache"))
export type Cache = typeof Cache.Type

export const MediaDim = Schema.Struct({
  width: NonNegativeInt,
  height: NonNegativeInt,
  mime: Schema.String,
}).annotate(named("MediaDim"))
export type MediaDim = typeof MediaDim.Type

export const Media = Schema.Struct({
  count: NonNegativeInt,
  bytes: NonNegativeInt,
  dims: Schema.Array(MediaDim).pipe(optional),
}).annotate(named("Media"))
export type Media = typeof Media.Type

export const PromptSource = Schema.Literals(["live", "estimated"]).annotate(named("PromptSource"))
export type PromptSource = typeof PromptSource.Type

export const PromptPart = Schema.Struct({
  label: Schema.String,
  source: Schema.String,
  chars: NonNegativeInt,
  tokens: NonNegativeInt,
  text: Schema.String.pipe(optional),
}).annotate(named("PromptPart"))
export type PromptPart = typeof PromptPart.Type

export const Prompt = Schema.Struct({
  source: PromptSource,
  system: Schema.Array(PromptPart),
  tools: Schema.Array(PromptPart),
}).annotate(named("Prompt"))
export type Prompt = typeof Prompt.Type

export const ItemRefKind = Schema.Literals([
  "system",
  "tools",
  "instruction",
  "message",
  "part",
  "compaction",
]).annotate(named("ItemRefKind"))
export type ItemRefKind = typeof ItemRefKind.Type

export const ItemRef = Schema.Struct({
  kind: ItemRefKind,
  source: Schema.String.pipe(optional),
  messageID: SessionMessage.ID.pipe(optional),
  partID: Schema.String.pipe(optional),
  index: NonNegativeInt.pipe(optional),
  name: Schema.String.pipe(optional),
  toolName: Schema.String.pipe(optional),
}).annotate(named("ItemRef"))
export type ItemRef = typeof ItemRef.Type

export const BucketItem = Schema.Struct({
  id: Schema.String,
  label: Schema.String,
  tokens: NonNegativeInt,
  chars: NonNegativeInt,
  ref: ItemRef.pipe(optional),
  inTok: NonNegativeInt.pipe(optional),
  outTok: NonNegativeInt.pipe(optional),
}).annotate(named("BucketItem"))
export type BucketItem = typeof BucketItem.Type

export const Bucket = Schema.Struct({
  id: BucketID,
  tokens: NonNegativeInt,
  count: NonNegativeInt,
  items: Schema.Array(BucketItem),
  inTok: NonNegativeInt.pipe(optional),
  outTok: NonNegativeInt.pipe(optional),
}).annotate(named("Bucket"))
export type Bucket = typeof Bucket.Type

export const Step = Schema.Struct({
  seq: NonNegativeInt,
  messageID: SessionMessage.ID,
  prompt: NonNegativeInt,
  input: NonNegativeInt,
  output: NonNegativeInt,
  reasoning: NonNegativeInt,
  cacheRead: NonNegativeInt,
  cacheWrite: NonNegativeInt,
  delta: Schema.Int,
  primary: BucketID.pipe(optional),
  label: Schema.String,
}).annotate(named("Step"))
export type Step = typeof Step.Type

export const Info = Schema.Struct({
  sessionID: Session.ID,
  throughSeq: NonNegativeInt,
  compacted: Schema.Boolean,
  compactionCount: NonNegativeInt,
  estimatedTotal: NonNegativeInt,
  window: Window,
  cache: Cache,
  media: Media,
  prompt: Prompt,
  buckets: Schema.Array(Bucket),
  steps: Schema.Array(Step),
}).annotate(named("Info"))
export type Info = typeof Info.Type

export const RawSlot = Schema.Literals(["system", "tools", "messages"]).annotate(named("RawSlot"))
export type RawSlot = typeof RawSlot.Type

export const RawRole = Schema.Literals(["system", "tools", "user", "assistant", "tool"]).annotate(named("RawRole"))
export type RawRole = typeof RawRole.Type

export const RawPart = Schema.Struct({
  index: NonNegativeInt,
  slot: RawSlot,
  wire: Schema.String,
  role: RawRole,
  category: BucketID,
  title: Schema.String,
  chars: NonNegativeInt,
  tokens: NonNegativeInt,
  offsetTokens: NonNegativeInt,
  meta: Schema.String.pipe(optional),
  ref: ItemRef.pipe(optional),
  text: Schema.String.pipe(optional),
}).annotate(named("RawPart"))
export type RawPart = typeof RawPart.Type

export const RawInfo = Schema.Struct({
  sessionID: Session.ID,
  throughSeq: NonNegativeInt,
  source: PromptSource,
  model: Model.Ref.pipe(optional),
  measuredPrompt: NonNegativeInt,
  parts: Schema.Array(RawPart),
}).annotate(named("RawInfo"))
export type RawInfo = typeof RawInfo.Type
