export * as SessionContextUsage from "./session-context-usage.js"

import { Schema } from "effect"
import { Model } from "./model.js"
import { NonNegativeInt, optional } from "./schema.js"
import { Session } from "./session.js"
import { SessionMessage } from "./session-message.js"

const named = (name: string) => ({ identifier: `SessionContextUsage.${name}` })

/** Context occupancy bucket identifier (`"compaction"` is Checkpoint; `"notices"` holds runtime session notices). */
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

export const BucketGroup = Schema.Literals(["session", "setup"]).annotate(named("BucketGroup"))
export type BucketGroup = typeof BucketGroup.Type

export const Measurement = Schema.Literals(["provider", "delta", "estimated"]).annotate(named("Measurement"))
export type Measurement = typeof Measurement.Type

export const Window = Schema.Struct({
  measured: NonNegativeInt,
  limit: NonNegativeInt.pipe(optional),
  compactionTrigger: NonNegativeInt.pipe(optional),
  reserve: NonNegativeInt.pipe(optional),
  lastOutput: NonNegativeInt,
  lastReasoning: NonNegativeInt,
  model: Model.Ref.pipe(optional),
}).annotate(named("Window"))
export type Window = typeof Window.Type

export const CacheTokens = Schema.Struct({
  input: NonNegativeInt,
  read: NonNegativeInt,
  write: NonNegativeInt,
}).annotate(named("CacheTokens"))
export type CacheTokens = typeof CacheTokens.Type

export const Cache = Schema.Struct({
  lastPct: Schema.Finite,
  sessionPct: Schema.Finite,
  last: CacheTokens,
  session: CacheTokens,
  misses: NonNegativeInt,
  steps: NonNegativeInt,
}).annotate(named("Cache"))
export type Cache = typeof Cache.Type

export const Reconcile = Schema.Union([
  Schema.Struct({ kind: Schema.Literal("no_request") }),
  Schema.Struct({ kind: Schema.Literal("under"), unattributed: NonNegativeInt }),
  Schema.Struct({ kind: Schema.Literal("tolerance"), overPct: NonNegativeInt, scale: Schema.Finite }),
  Schema.Struct({ kind: Schema.Literal("drift"), overPct: NonNegativeInt, scale: Schema.Finite }),
  Schema.Struct({ kind: Schema.Literal("mismatch"), overPct: NonNegativeInt }),
]).pipe(Schema.toTaggedUnion("kind"), Schema.annotate(named("Reconcile")))
export type Reconcile = typeof Reconcile.Type

export const MediaDim = Schema.Struct({
  width: NonNegativeInt,
  height: NonNegativeInt,
  mime: Schema.String,
}).annotate(named("MediaDim"))
export type MediaDim = typeof MediaDim.Type

export const Media = Schema.Struct({
  count: NonNegativeInt,
  bytes: NonNegativeInt,
  measuredTokens: NonNegativeInt,
  measuredCount: NonNegativeInt,
  dims: Schema.Array(MediaDim),
}).annotate(named("Media"))
export type Media = typeof Media.Type

/** Query-time prompt provenance: `live` when the session's location is mounted, `estimated` from persisted SQLite state. */
export const PromptSource = Schema.Literals(["live", "estimated"]).annotate({
  ...named("PromptSource"),
  description:
    'Query-time prompt provenance: live when the session\'s location is mounted, or estimated from persisted instruction state (GoalPlugin, third-party session.hook("context") mutations, and cold unmounted tool definitions reconcile into unattributed).',
})
export type PromptSource = typeof PromptSource.Type

export const PromptPart = Schema.Struct({
  label: Schema.String,
  source: Schema.String,
  chars: NonNegativeInt,
  tokens: NonNegativeInt,
  text: Schema.String.pipe(optional),
}).annotate(named("PromptPart"))
export type PromptPart = typeof PromptPart.Type

/** Query-time reconstructed system prompt parts and direct tool definitions (no live runner request capture). */
export const Prompt = Schema.Struct({
  available: Schema.Boolean,
  source: PromptSource,
  systemChars: NonNegativeInt,
  systemTokens: NonNegativeInt,
  toolChars: NonNegativeInt,
  toolTokens: NonNegativeInt,
  toolCount: NonNegativeInt,
  system: Schema.Array(PromptPart),
  tools: Schema.Array(PromptPart),
}).annotate({
  ...named("Prompt"),
  description:
    'Query-time reconstructed system prompt parts and direct tool definitions (live when mounted, estimated when cold). Dynamic session.hook("context") mutations (e.g. GoalPlugin, third-party plugins) and cold unmounted tools.definitions[] are omitted and reconcile into unattributed. Verbatim text/JSON is populated when includeText=true.',
})
export type Prompt = typeof Prompt.Type

export const BucketMeta = Schema.Struct({
  inTok: NonNegativeInt.pipe(optional),
  outTok: NonNegativeInt.pipe(optional),
  pureCount: NonNegativeInt.pipe(optional),
  mixedCount: NonNegativeInt.pipe(optional),
  indexCount: NonNegativeInt.pipe(optional),
  loadedCount: NonNegativeInt.pipe(optional),
  updateCount: NonNegativeInt.pipe(optional),
  rendered: Schema.Boolean.pipe(optional),
}).annotate(named("BucketMeta"))
export type BucketMeta = typeof BucketMeta.Type

export const ItemRef = Schema.Struct({
  kind: Schema.Literals([
    "system_base",
    "tools",
    "instruction",
    "instruction_agent",
    "instruction_mcp",
    "instruction_skill",
    "instruction_codemode",
    "instruction_reference",
    "message",
    "user_skill",
    "assistant_text",
    "reasoning",
    "tool",
    "compaction_summary",
    "compaction_kept",
    "compaction_recent",
    "compaction_native",
  ]),
  messageID: SessionMessage.ID.pipe(optional),
  partID: Schema.String.pipe(optional),
  toolName: Schema.String.pipe(optional),
  source: Schema.String.pipe(optional),
  index: NonNegativeInt.pipe(optional),
  name: Schema.String.pipe(optional),
}).annotate(named("ItemRef"))
export type ItemRef = typeof ItemRef.Type

export const BucketItem = Schema.Struct({
  id: Schema.String,
  label: Schema.String,
  detail: Schema.String.pipe(optional),
  tokens: NonNegativeInt,
  inTok: NonNegativeInt.pipe(optional),
  outTok: NonNegativeInt.pipe(optional),
  step: NonNegativeInt.pipe(optional),
  ref: ItemRef.pipe(optional),
}).annotate(named("BucketItem"))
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
}).annotate(named("Bucket"))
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
}).annotate(named("Step"))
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
  source: PromptSource.annotateKey({
    description:
      "Query-time provenance of prompt (system[] and tools[]): live or estimated. messages[] always reflects active stored history through throughSeq.",
  }),
  model: Model.Ref.pipe(optional),
  measuredPrompt: NonNegativeInt,
  messageCount: NonNegativeInt,
  totalChars: NonNegativeInt,
  totalEstimatedTokens: NonNegativeInt,
  parts: Schema.Array(RawPart),
}).annotate({
  ...named("RawInfo"),
  description:
    "Wire-ordered index of system prompt slices, tool definitions, and active stored history. `source` describes query-time prompt provenance (`live` | `estimated`) while `messages[]` reflects active stored history through `throughSeq`.",
})
export type RawInfo = typeof RawInfo.Type
